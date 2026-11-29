//! The criticality score (S5.2, R3, R20): how much a service's failure hurts a journey.
//!
//! It is arithmetic over the service view ([`crate::projection`]) and the code facts in the graph.
//! No model is called, and it is a weighted sum of four inputs a person can read, not a trained
//! model. Each service is returned with its score, whether it is `critical`, and the four inputs,
//! each with the basis and evidence it rests on.
//!
//! | input | value |
//! |---|---|
//! | `share` | journey traces through the service ÷ journey traces |
//! | `synchronous` | 1 if the journey reaches it by a call that waits for the answer (or it is the entry point), else 0 |
//! | `failure_propagates` | 1 if an error from it reaches the caller's caller, 0.5 if no code fact says, 0 if the code absorbs it |
//! | `no_alternative_path` | 1 unless the journey can reach it by two routes that share no call, then 0 |
//!
//! `failure_propagates` reads the `error_handling` and `fallback` rules of the components that call
//! the service (R4: verified or approved rules only). For one call site it is *absorbed* if any
//! step logs the error, ignores it or carries on with a default, and *propagated* if every step
//! returns it. Across call sites and callers the worst case counts: any propagating site makes it
//! 1; otherwise any call with no usable rule makes it 0.5; otherwise 0. A retry alone is not a
//! fallback. The statement of a rule is read for the action it ends with (the wording the extractor
//! writes); a statement a person has rewritten that does not end with one reads as no fact.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use analysis::Action;
use graph::{EdgeKind, GraphError, GraphStore, NodeKind, StoredFact};
use serde::Deserialize;
use sre_core::CallMode;

use crate::gate::readable_facts;
use crate::projection::ServiceView;

const BUNDLED: &str = include_str!("../../../config/criticality.json");

#[derive(Debug)]
pub enum CriticalityError {
    Graph(GraphError),
    Config(String),
}

impl fmt::Display for CriticalityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Graph(e) => write!(f, "criticality: {e}"),
            Self::Config(m) => write!(f, "criticality config: {m}"),
        }
    }
}

impl std::error::Error for CriticalityError {}

impl From<GraphError> for CriticalityError {
    fn from(e: GraphError) -> Self {
        Self::Graph(e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Weights {
    pub share: f64,
    pub synchronous: f64,
    pub failure_propagates: f64,
    pub no_alternative_path: f64,
}

/// The weights and the threshold. Configuration (`config/criticality.json`), not code.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CriticalityConfig {
    pub weights: Weights,
    /// A service scoring this or more is labelled critical.
    pub critical_at: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    #[allow(dead_code)]
    note: Option<String>,
    weights: Weights,
    critical_at: f64,
}

impl Default for CriticalityConfig {
    /// The shipped defaults; a test checks they equal `config/criticality.json`.
    fn default() -> Self {
        Self {
            weights: Weights {
                share: 0.4,
                synchronous: 0.3,
                failure_propagates: 0.2,
                no_alternative_path: 0.1,
            },
            critical_at: 0.7,
        }
    }
}

impl CriticalityConfig {
    pub fn from_json(text: &str) -> Result<Self, CriticalityError> {
        let raw: RawConfig =
            serde_json::from_str(text).map_err(|e| CriticalityError::Config(e.to_string()))?;
        let w = raw.weights;
        let all = [
            w.share,
            w.synchronous,
            w.failure_propagates,
            w.no_alternative_path,
        ];
        if all.iter().any(|x| !x.is_finite() || *x < 0.0) {
            return Err(CriticalityError::Config(
                "weights must be zero or more".into(),
            ));
        }
        let sum: f64 = all.iter().sum();
        if (sum - 1.0).abs() > 1e-9 {
            return Err(CriticalityError::Config(format!(
                "weights must add up to 1, they add up to {sum}"
            )));
        }
        if !(0.0..=1.0).contains(&raw.critical_at) {
            return Err(CriticalityError::Config(
                "critical_at must be between 0 and 1".into(),
            ));
        }
        Ok(Self {
            weights: w,
            critical_at: raw.critical_at,
        })
    }

    /// The configuration shipped in `config/criticality.json`.
    pub fn bundled() -> Result<Self, CriticalityError> {
        Self::from_json(BUNDLED)
    }

    pub fn load(path: &std::path::Path) -> Result<Self, CriticalityError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| CriticalityError::Config(format!("{}: {e}", path.display())))?;
        Self::from_json(&text)
    }
}

/// One input: its value, what it rests on in words, and the ids of the evidence behind it.
#[derive(Debug, Clone, PartialEq)]
pub struct Input {
    pub value: f64,
    pub basis: String,
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Inputs {
    pub share: Input,
    pub synchronous: Input,
    pub failure_propagates: Input,
    pub no_alternative_path: Input,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScoredService {
    pub name: String,
    /// The criticality score, 0 to 1.
    pub score: f64,
    /// `score >= critical_at`.
    pub critical: bool,
    pub inputs: Inputs,
}

fn evidence_of(body: &serde_json::Value) -> Option<String> {
    body.pointer("/envelope/evidence_ref")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
}

fn sorted(set: BTreeSet<String>) -> Vec<String> {
    set.into_iter().collect()
}

/// The action a rule statement ends with, in the extractor's own wording.
fn action_of(statement: &str) -> Option<Action> {
    [
        Action::Returned,
        Action::LoggedOnly,
        Action::Ignored,
        Action::Defaulted,
        Action::Panics,
    ]
    .into_iter()
    .find(|a| statement.ends_with(&format!("{a}.")))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Flow {
    Absorbed,
    Unknown,
    Propagates,
}

struct Rule {
    id: String,
    kind: String,
    statement: String,
    evidence: Option<String>,
}

/// Number of routes from `from` to `to` that share no call, at most 2 (unit-capacity max flow).
fn disjoint_routes(nodes: &[&str], calls: &[(&str, &str)], from: &str, to: &str) -> u32 {
    if from == to {
        return 2;
    }
    let idx: BTreeMap<&str, usize> = nodes.iter().enumerate().map(|(i, n)| (*n, i)).collect();
    let (Some(&s), Some(&t)) = (idx.get(from), idx.get(to)) else {
        return 0;
    };
    // Arcs in pairs: arc 2k is the call, 2k+1 its residual.
    let mut head: Vec<usize> = Vec::new();
    let mut cap: Vec<i32> = Vec::new();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (a, b) in calls {
        if let (Some(&a), Some(&b)) = (idx.get(a), idx.get(b)) {
            adj[a].push(head.len());
            head.push(b);
            cap.push(1);
            adj[b].push(head.len());
            head.push(a);
            cap.push(0);
        }
    }
    let mut flow = 0;
    while flow < 2 {
        let mut prev: Vec<Option<usize>> = vec![None; nodes.len()];
        let mut seen = vec![false; nodes.len()];
        seen[s] = true;
        let mut q = VecDeque::from([s]);
        while let Some(u) = q.pop_front() {
            for &arc in &adj[u] {
                let v = head[arc];
                if cap[arc] > 0 && !seen[v] {
                    seen[v] = true;
                    prev[v] = Some(arc);
                    q.push_back(v);
                }
            }
        }
        if !seen[t] {
            break;
        }
        let mut v = t;
        while let Some(arc) = prev[v] {
            cap[arc] -= 1;
            cap[arc ^ 1] += 1;
            v = head[arc ^ 1];
        }
        flow += 1;
    }
    flow
}

/// Score every service of `view`, highest first (ties by name). Reads the graph for code facts
/// (verified or approved only, R4); writes nothing.
pub fn score(
    graph: &dyn GraphStore,
    view: &ServiceView,
    config: &CriticalityConfig,
) -> Result<Vec<ScoredService>, CriticalityError> {
    if view.services.is_empty() {
        return Ok(Vec::new());
    }
    let entry = view
        .entry_point
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned();

    // Code facts: which component belongs to which service, what it calls, its rules.
    let mut component_service: BTreeMap<String, String> = BTreeMap::new();
    let mut rules: BTreeMap<String, Vec<Rule>> = BTreeMap::new();
    let mut component_calls: Vec<(String, String, Option<String>)> = Vec::new();
    for fact in readable_facts(graph)? {
        match fact {
            StoredFact::Node(n) if n.kind == NodeKind::Component => {
                if let Some(s) = n.body.get("service_id").and_then(|v| v.as_str()) {
                    component_service.insert(n.id.as_str().to_owned(), s.to_owned());
                }
            }
            StoredFact::Node(n) if n.kind == NodeKind::Rule => {
                let get = |k: &str| {
                    n.body
                        .get(k)
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                        .unwrap_or_default()
                };
                rules.entry(get("component_id")).or_default().push(Rule {
                    id: n.id.as_str().to_owned(),
                    kind: get("kind"),
                    statement: get("statement"),
                    evidence: evidence_of(&n.body),
                });
            }
            StoredFact::Edge(e)
                if e.kind == EdgeKind::Calls && e.from.as_str().starts_with("component:") =>
            {
                component_calls.push((
                    e.from.as_str().to_owned(),
                    e.to.as_str().to_owned(),
                    evidence_of(&e.body),
                ));
            }
            _ => {}
        }
    }

    let names: Vec<&str> = view.services.iter().map(|s| s.name.as_str()).collect();
    let calls: Vec<(&str, &str)> = view
        .calls
        .iter()
        .map(|c| (c.from.as_str(), c.to.as_str()))
        .collect();
    let in_view = |name: &str| names.contains(&name);

    let mut out = Vec::new();
    for s in &view.services {
        let name = s.name.as_str();
        let own = evidence_of(&s.node.body);

        // 1. Share of journey traces.
        let share = if view.traces == 0 {
            0.0
        } else {
            s.traces as f64 / view.traces as f64
        };
        let share_in = Input {
            value: share,
            basis: format!(
                "{} of {} journey traces pass through it",
                s.traces, view.traces
            ),
            evidence: sorted(own.iter().cloned().collect()),
        };

        // 2. Synchronous: the journey waits on it.
        let incoming: Vec<_> = view.calls.iter().filter(|c| c.to == name).collect();
        let sync_in: Vec<_> = incoming
            .iter()
            .filter(|c| c.edge.body.get("mode").and_then(|m| m.as_str()) == Some("sync"))
            .collect();
        let is_entry = name == entry;
        let sync = if is_entry || !sync_in.is_empty() {
            1.0
        } else {
            0.0
        };
        let sync_in_input = Input {
            value: sync,
            basis: if is_entry {
                "it is the journey's entry point: the user's request waits on it".to_owned()
            } else if sync_in.is_empty() {
                if incoming.is_empty() {
                    "no call to it on the journey".to_owned()
                } else {
                    let m = incoming
                        .iter()
                        .map(|c| {
                            format!(
                                "{} -> {} ({})",
                                c.from,
                                c.to,
                                match serde_json::from_value::<CallMode>(
                                    c.edge.body["mode"].clone()
                                ) {
                                    Ok(CallMode::Async) => "asynchronous",
                                    Ok(CallMode::Sync) => "synchronous",
                                    Err(_) => "unknown mode",
                                }
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("only reached by calls that do not wait: {m}")
                }
            } else {
                format!(
                    "called synchronously by {}",
                    sync_in
                        .iter()
                        .map(|c| c.from.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            },
            evidence: sorted(if is_entry {
                own.iter().cloned().collect()
            } else {
                sync_in
                    .iter()
                    .filter_map(|c| evidence_of(&c.edge.body))
                    .collect()
            }),
        };

        // 3. Failure propagates: read from the code facts of the components that call it.
        let target = format!("service:{name}");
        let mut worst: Option<Flow> = None;
        let mut notes: Vec<String> = Vec::new();
        let mut ev: BTreeSet<String> = BTreeSet::new();
        for (comp, to, edge_ev) in &component_calls {
            if *to != target {
                continue;
            }
            let Some(caller) = component_service
                .get(comp)
                .and_then(|s| s.strip_prefix("service:"))
                .filter(|c| in_view(c))
            else {
                continue;
            };
            ev.extend(edge_ev.iter().cloned());
            let comp_rules = rules.get(comp).map(Vec::as_slice).unwrap_or_default();
            let mut flow = Flow::Unknown;
            let mut why = format!("{caller}: no error-handling rule found for the call");
            if let Some(f) = comp_rules.iter().find(|r| r.kind == "fallback") {
                flow = Flow::Absorbed;
                why = format!("{caller}: a fallback exists ({})", f.statement);
                ev.extend(f.evidence.iter().cloned());
            } else {
                // One chain of steps per call site, in the order the extractor wrote them.
                let mut sites: BTreeMap<&str, Vec<(u32, &Rule)>> = BTreeMap::new();
                for r in comp_rules.iter().filter(|r| r.kind == "error_handling") {
                    if let Some((site, rest)) = r.id.split_once(".error.") {
                        let i = rest
                            .split('.')
                            .next()
                            .and_then(|n| n.parse().ok())
                            .unwrap_or(u32::MAX);
                        sites.entry(site).or_default().push((i, r));
                    }
                }
                let mut site_flows: Vec<(Flow, String)> = Vec::new();
                for steps in sites.values_mut() {
                    steps.sort_by_key(|(i, _)| *i);
                    let actions: Vec<Option<Action>> =
                        steps.iter().map(|(_, r)| action_of(&r.statement)).collect();
                    for (_, r) in steps.iter() {
                        ev.extend(r.evidence.iter().cloned());
                    }
                    let absorbed = actions.iter().flatten().find(|a| {
                        matches!(a, Action::LoggedOnly | Action::Ignored | Action::Defaulted)
                    });
                    let f = if let Some(a) = absorbed {
                        (Flow::Absorbed, format!("{caller}: the error is {a}"))
                    } else if !actions.is_empty() && actions.iter().all(Option::is_some) {
                        (
                            Flow::Propagates,
                            format!("{caller}: the error is returned or fatal at every step"),
                        )
                    } else {
                        (Flow::Unknown, format!("{caller}: a rule could not be read"))
                    };
                    site_flows.push(f);
                }
                if let Some(best) = site_flows.iter().max_by_key(|(f, _)| *f) {
                    flow = best.0;
                    why.clone_from(&best.1);
                }
            }
            notes.push(why);
            worst = Some(worst.map_or(flow, |w| w.max(flow)));
        }
        let (prop_value, prop_basis) = match worst {
            Some(Flow::Propagates) => (1.0, notes.join("; ")),
            Some(Flow::Unknown) => (0.5, notes.join("; ")),
            Some(Flow::Absorbed) => (0.0, notes.join("; ")),
            None => (
                0.5,
                if is_entry {
                    "no code fact: the entry point has no caller on the journey".to_owned()
                } else {
                    "no code fact about a call to it from a service on the journey".to_owned()
                },
            ),
        };
        let prop_in = Input {
            value: prop_value,
            basis: prop_basis,
            evidence: sorted(ev),
        };

        // 4. No alternative path: fewer than two routes that share no call.
        let routes = if is_entry {
            1
        } else {
            disjoint_routes(&names, &calls, &entry, name)
        };
        let alt_in = Input {
            value: if routes >= 2 { 0.0 } else { 1.0 },
            basis: if is_entry {
                "it is the entry point: there is one way in".to_owned()
            } else if routes >= 2 {
                format!("2 or more routes reach it that share no call (checked up to 2): {routes}")
            } else {
                format!(
                    "{routes} route reaches it from {entry}; no second route that shares no call"
                )
            },
            evidence: sorted(
                incoming
                    .iter()
                    .filter_map(|c| evidence_of(&c.edge.body))
                    .chain(own.iter().cloned())
                    .collect(),
            ),
        };

        let w = &config.weights;
        let total = w.share * share_in.value
            + w.synchronous * sync_in_input.value
            + w.failure_propagates * prop_in.value
            + w.no_alternative_path * alt_in.value;
        out.push(ScoredService {
            name: s.name.clone(),
            score: total,
            critical: total >= config.critical_at,
            inputs: Inputs {
                share: share_in,
                synchronous: sync_in_input,
                failure_propagates: prop_in,
                no_alternative_path: alt_in,
            },
        });
    }
    out.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(out)
}
