//! The context builder (S2.8): assembles a stage's prompt from the graph.
//!
//! * **Only readable facts (R4).** Everything in a prompt comes from [`readable_facts`] (verified or
//!   approved), never from a raw graph read. The journey's subgraph is used only to say which of
//!   those facts belong to the journey (R10); a `proposed` or `rejected` fact is absent even if it
//!   sits in that subgraph.
//! * **Budget (R10).** The prompt is held to a token budget (default 12,000). Over budget, whole
//!   services, components and external dependencies are dropped, lowest criticality first, with
//!   what hangs off them, and the drops are returned. The journey, its steps and everything else
//!   are never dropped; if they alone do not fit, building fails.
//! * **Untrusted data (R11).** Records go inside a `<data>` block with a notice that they are not
//!   instructions; angle brackets in them are escaped.
//! * **Redaction (R12).** The finished system and user prompts are each redacted once, with the
//!   redactor the caller passes (build it from `ProviderKeys::redactor()`).
//! * **One skill (R10).** The system prompt is the preamble plus the stage's one skill file.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use graph::{EdgeKey, EdgeRecord, GraphError, GraphStore, NodeKind, NodeRecord, StoredFact};
use serde_json::{Map, Value, json};
use sre_core::redact::{RedactedText, Redactor};
use sre_core::{Id, Stage};

use crate::gate::readable_facts;
use crate::skills::{self, SkillError};
use crate::stage::{StageEngine, StageError, db, stage_str};

/// The default input budget in tokens (R10). Configurable per call.
pub const DEFAULT_BUDGET_TOKENS: usize = 12_000;

/// A cheap, deterministic token estimate: one token per four characters, rounded up.
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

#[derive(Debug)]
pub enum ContextError {
    Graph(GraphError),
    Skill(SkillError),
    /// What cannot be dropped does not fit the budget.
    OverBudget {
        needed: usize,
        budget: usize,
    },
    /// The journey node is missing or is not `verified` or `approved`: nothing to build from.
    JourneyNotReadable(String),
}

impl fmt::Display for ContextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Graph(e) => write!(f, "context: {e}"),
            Self::Skill(e) => write!(f, "context: {e}"),
            Self::JourneyNotReadable(id) => write!(
                f,
                "context: journey {id} is missing or is not verified or approved, so no prompt can be built"
            ),
            Self::OverBudget { needed, budget } => write!(
                f,
                "context: the skill, the journey and its steps need about {needed} tokens but the budget is {budget}"
            ),
        }
    }
}

impl std::error::Error for ContextError {}

impl From<GraphError> for ContextError {
    fn from(e: GraphError) -> Self {
        Self::Graph(e)
    }
}

impl From<SkillError> for ContextError {
    fn from(e: SkillError) -> Self {
        Self::Skill(e)
    }
}

/// A fact left out to fit the budget.
#[derive(Debug, Clone, PartialEq)]
pub struct Dropped {
    pub id: String,
    pub kind: String,
    /// The criticality that ranked it (0 if the fact carries none).
    pub criticality: f64,
    /// `token_budget` for the node that was ranked, `depends_on_dropped` for what hung off it.
    pub reason: &'static str,
}

/// What to build.
pub struct ContextRequest<'a> {
    pub graph: &'a dyn GraphStore,
    pub journey: &'a Id,
    pub stage: Stage,
    /// Plain instructions for the task, written by us (not data).
    pub preamble: &'a str,
    /// Extra untrusted inputs, such as the user's journey description: `(label, text)`.
    pub inputs: &'a [(&'a str, &'a str)],
    pub budget_tokens: usize,
    pub redactor: &'a Redactor,
}

/// The assembled prompt and what was kept and left out.
#[derive(Debug, Clone)]
pub struct Context {
    pub system: RedactedText,
    pub user: RedactedText,
    /// Estimated tokens of both prompts together.
    pub tokens: usize,
    pub kept: Vec<String>,
    pub dropped: Vec<Dropped>,
}

/// A node or edge as a compact record, with its rendered text.
struct Item {
    kind: NodeKind,
    /// Its own score, if it carries one.
    own_criticality: Option<f64>,
    /// Ids this fact hangs off (`service_id`, `component_id`).
    parents: Vec<String>,
    text: String,
}

fn compact(body: &Value, skip: &[&str]) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(map) = body.as_object() else {
        return out;
    };
    for (k, v) in map {
        if k == "envelope" || skip.contains(&k.as_str()) {
            continue;
        }
        out.insert(k.clone(), v.clone());
    }
    if let Some(env) = map.get("envelope") {
        for (from, to) in [
            ("source", "source"),
            ("confidence", "confidence"),
            ("evidence_ref", "evidence"),
        ] {
            if let Some(v) = env.get(from) {
                out.insert(to.into(), v.clone());
            }
        }
    }
    out
}

fn node_item(n: &NodeRecord) -> Item {
    let mut rec = compact(&n.body, &[]);
    rec.insert("kind".into(), json!(n.kind.as_str()));
    let own_criticality = n.body.get("criticality").and_then(Value::as_f64);
    let parents = ["service_id", "component_id", "journey_id"]
        .iter()
        .filter_map(|k| n.body.get(*k).and_then(Value::as_str).map(str::to_owned))
        .collect();
    Item {
        kind: n.kind,
        own_criticality,
        parents,
        text: escape_line(&Value::Object(rec).to_string()),
    }
}

fn edge_text(e: &EdgeRecord) -> String {
    let mut rec = compact(&e.body, &["from", "to"]);
    rec.insert("kind".into(), json!(e.kind.as_str()));
    rec.insert("from".into(), json!(e.from.as_str()));
    rec.insert("to".into(), json!(e.to.as_str()));
    escape_line(&Value::Object(rec).to_string())
}

fn escape_line(s: &str) -> String {
    llm::data::escape(s)
}

fn droppable(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Service | NodeKind::Component | NodeKind::ExternalDependency
    )
}

/// The journey's readable facts: those a later stage may read (verified or approved, R4) that are
/// in the journey's subgraph (R10). A `proposed` or `rejected` fact is not here even if it sits in
/// that subgraph. Everything that builds a prompt from the graph starts here.
pub fn journey_facts(graph: &dyn GraphStore, journey: &Id) -> Result<Vec<StoredFact>, GraphError> {
    let readable = readable_facts(graph)?;
    let scope = graph.subgraph(journey)?;
    let scope_nodes: BTreeSet<&Id> = scope.nodes.iter().map(|n| &n.id).collect();
    let scope_edges: BTreeSet<EdgeKey> = scope.edges.iter().map(EdgeRecord::key).collect();
    Ok(readable
        .into_iter()
        .filter(|f| match f {
            StoredFact::Node(n) => scope_nodes.contains(&n.id),
            StoredFact::Edge(e) => scope_edges.contains(&e.key()),
        })
        .collect())
}

/// Build the prompt for `req.stage` from the journey's readable facts.
pub fn build(req: &ContextRequest<'_>) -> Result<Context, ContextError> {
    // 1. Readable facts only (R4), narrowed to the journey (R10).
    let mut nodes: BTreeMap<String, Item> = BTreeMap::new();
    let mut edges: Vec<(EdgeKey, String)> = vec![];
    let mut edge_records: Vec<EdgeRecord> = vec![];
    for fact in journey_facts(req.graph, req.journey)? {
        match fact {
            StoredFact::Node(n) => {
                nodes.insert(n.id.as_str().to_owned(), node_item(&n));
            }
            StoredFact::Edge(e) => edge_records.push(e),
        }
    }
    if !nodes.contains_key(req.journey.as_str()) {
        return Err(ContextError::JourneyNotReadable(
            req.journey.as_str().to_owned(),
        ));
    }
    // A fact that points at a parent which is not readable (a component under a proposed service)
    // would carry that parent's id into the prompt, so it is left out too, however deep.
    loop {
        let orphans: Vec<String> = nodes
            .iter()
            .filter(|(_, i)| i.parents.iter().any(|p| !nodes.contains_key(p)))
            .map(|(id, _)| id.clone())
            .collect();
        if orphans.is_empty() {
            break;
        }
        for id in orphans {
            nodes.remove(&id);
        }
    }
    // An edge needs both ends to be readable too.
    for e in edge_records {
        if nodes.contains_key(e.from.as_str()) && nodes.contains_key(e.to.as_str()) {
            edges.push((e.key(), edge_text(&e)));
        }
    }

    // A fact with no score of its own ranks with the thing it hangs off, so a component is never
    // dropped before its own service.
    let mut crit: BTreeMap<String, f64> = BTreeMap::new();
    let mut depth: BTreeMap<String, usize> = BTreeMap::new();
    loop {
        let mut changed = false;
        for (id, item) in &nodes {
            let value = item
                .own_criticality
                .or_else(|| item.parents.iter().find_map(|p| crit.get(p).copied()))
                .unwrap_or(0.0);
            let d = item
                .parents
                .iter()
                .filter_map(|p| depth.get(p))
                .max()
                .map_or(0, |m| m + 1);
            changed |= crit.insert(id.clone(), value) != Some(value);
            changed |= depth.insert(id.clone(), d) != Some(d);
        }
        if !changed {
            break;
        }
    }
    let criticality_of = |id: &str| crit.get(id).copied().unwrap_or(0.0);

    // 2. The system prompt: our preamble plus exactly one skill.
    let system_text = skills::attach(
        req.stage,
        &format!("{}\n\n{}", req.preamble, llm::data::NOTICE),
    )?;
    // Sizes are measured on the redacted text, which is what is sent.
    let measure = |text: &str| estimate_tokens(&req.redactor.redact(text));
    let system_tokens = measure(&system_text);

    // 3. Fit the budget by dropping the least critical components first.
    let mut dropped: Vec<Dropped> = vec![];
    let mut gone: BTreeSet<String> = BTreeSet::new();
    let mut order: Vec<(&String, &Item)> =
        nodes.iter().filter(|(_, i)| droppable(i.kind)).collect();
    order.sort_by(|a, b| {
        criticality_of(a.0)
            .total_cmp(&criticality_of(b.0))
            // On a tie, parents before what hangs off them: dropping the parent takes its children.
            .then_with(|| depth[a.0].cmp(&depth[b.0]))
            .then_with(|| a.0.cmp(b.0))
    });
    let order: Vec<String> = order.into_iter().map(|(id, _)| id.clone()).collect();

    let render = |gone: &BTreeSet<String>| -> String {
        let mut lines: Vec<&str> = vec![];
        for (id, item) in &nodes {
            if !gone.contains(id) {
                lines.push(&item.text);
            }
        }
        for (key, text) in &edges {
            if !gone.contains(key.from.as_str()) && !gone.contains(key.to.as_str()) {
                lines.push(text);
            }
        }
        let mut blocks = vec![llm::data::wrap("graph_records", &lines.join("\n"))];
        for (label, text) in req.inputs {
            blocks.push(llm::data::wrap(label, text));
        }
        let mut user = blocks.join("\n");
        if !gone.is_empty() {
            user.push_str(
                "\nNote: some lower-criticality components were left out to fit the token budget.",
            );
        }
        user
    };

    let mut user_text = render(&gone);
    let mut next = 0;
    while system_tokens + measure(&user_text) > req.budget_tokens {
        let Some(victim) = order[next..].iter().find(|id| !gone.contains(*id)).cloned() else {
            return Err(ContextError::OverBudget {
                needed: system_tokens + measure(&user_text),
                budget: req.budget_tokens,
            });
        };
        next += 1;
        let criticality = criticality_of(&victim);
        let kind = nodes.get(&victim).map_or("", |i| i.kind.as_str());
        dropped.push(Dropped {
            id: victim.clone(),
            kind: kind.to_owned(),
            criticality,
            reason: "token_budget",
        });
        gone.insert(victim);
        // What hangs off a dropped node goes with it, however deep.
        loop {
            let more: Vec<String> = nodes
                .iter()
                .filter(|(id, i)| !gone.contains(*id) && i.parents.iter().any(|p| gone.contains(p)))
                .map(|(id, _)| id.clone())
                .collect();
            if more.is_empty() {
                break;
            }
            for id in more {
                let item = &nodes[&id];
                dropped.push(Dropped {
                    id: id.clone(),
                    kind: item.kind.as_str().to_owned(),
                    criticality: criticality_of(&id),
                    reason: "depends_on_dropped",
                });
                gone.insert(id);
            }
        }
        user_text = render(&gone);
    }

    // 4. Redact the finished prompts once (R12).
    let kept = nodes
        .keys()
        .filter(|id| !gone.contains(*id))
        .cloned()
        .collect();
    let system = req.redactor.redact_text(&system_text);
    let user = req.redactor.redact_text(&user_text);
    let tokens = estimate_tokens(system.as_str()) + estimate_tokens(user.as_str());
    Ok(Context {
        system,
        user,
        tokens,
        kept,
        dropped,
    })
}

impl StageEngine {
    /// Record in the audit log what the context builder left out of a stage's prompt.
    pub fn record_context_drops(
        &self,
        run_id: &str,
        stage: Stage,
        dropped: &[Dropped],
        now: i64,
    ) -> Result<(), StageError> {
        if dropped.is_empty() {
            return Ok(());
        }
        let list: Vec<Value> = dropped
            .iter()
            .map(|d| json!({"id": d.id, "kind": d.kind, "criticality": d.criticality, "reason": d.reason}))
            .collect();
        let conn = self.conn()?;
        conn.execute(
            "INSERT INTO audit_log (actor, action, object, before_json, after_json, at) VALUES ('system', 'context_dropped', ?1, NULL, ?2, ?3)",
            rusqlite::params![
                format!("run {run_id} stage {}", stage_str(stage)),
                Value::Array(list).to_string(),
                now
            ],
        )
        .map_err(db("record context drops"))?;
        Ok(())
    }
}
