//! The service view stage (S5.3): the criticality ranking of the services a journey uses, and a
//! person's override of a label.
//!
//! * **A query, not a copy.** [`rank`] computes the view from the graph and the spans each time
//!   (`projection` and `criticality`); nothing about the ranking is stored.
//! * **What the stage stores.** Only people's decisions: an [`Override`](sre_core::Override) per
//!   service, `source = human`, with its reason and who decided, plus a `Doc` evidence node and a
//!   `HAS` edge from the service. The score an override disagrees with is never changed, and both
//!   the score's label and the person's are returned.
//! * **R4.** [`run_stage`] opens the stage once the code stage is approved; it then awaits approval.
//!   Overrides are written `proposed` and become `approved` with the stage. A later stage reads only
//!   `verified` or `approved` facts, so an override takes effect downstream only once approved.
//! * **Deciding again** while the stage awaits approval adds the decision to the stage's output
//!   (`StageEngine::extend_output`: listed first, written second, so a crash never loses an earlier
//!   decision) and replaces that service's previous one; once approved, nothing can change.

use std::fmt;

use graph::{Batch, EdgeKind, EdgeRecord, NodeKind, NodeRecord};
use rusqlite::{Connection, params};
use serde_json::Value;
use sre_core::redact::Redactor;
use sre_core::{
    Confidence, CriticalityLabel, Evidence, EvidenceLocator, EvidenceRef, FactEnvelope, Has, Id,
    Override, Source, Stage, Status, Timestamp,
};

use crate::criticality::{CriticalityConfig, ScoredService, score};
use crate::projection::{ProjectionConfig, ServiceView, project};
use crate::stage::{StageEngine, StageError, StageStatus, db};

/// Longest reason and actor kept, in characters.
pub const MAX_REASON: usize = 500;
pub const MAX_ACTOR: usize = 100;

#[derive(Debug)]
pub enum ServiceViewError {
    /// The reason or the actor is missing or too long.
    Invalid(String),
    /// The stage is not awaiting approval, so labels cannot be changed.
    NotEditable(StageStatus),
    /// The service is not on the journey.
    NotFound(String),
    Stage(StageError),
    Graph(String),
    Query(String),
}

impl fmt::Display for ServiceViewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(m) | Self::Graph(m) | Self::Query(m) => write!(f, "{m}"),
            Self::NotEditable(s) => write!(
                f,
                "the service view stage is {}, not awaiting approval, so labels cannot be changed: run the stage first, and nothing can change once it is approved",
                s.as_str()
            ),
            Self::NotFound(s) => write!(f, "service `{s}` is not on this journey"),
            Self::Stage(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ServiceViewError {}

impl From<StageError> for ServiceViewError {
    fn from(e: StageError) -> Self {
        Self::Stage(e)
    }
}

fn graph_err(e: impl fmt::Display) -> ServiceViewError {
    ServiceViewError::Graph(e.to_string())
}

/// One service of the view, scored, with what a person decided about it.
#[derive(Debug, Clone, PartialEq)]
pub struct RankedService {
    pub scored: ScoredService,
    /// Journey traces through the service.
    pub traces: u64,
    /// The graph's own service node.
    pub node: NodeRecord,
    /// What the score says.
    pub computed_label: CriticalityLabel,
    /// What applies: the person's if there is an override, else `computed_label`.
    pub label: CriticalityLabel,
    /// The override fact, if a person decided (not rejected).
    pub override_fact: Option<NodeRecord>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ranked {
    pub view: ServiceView,
    /// Highest score first.
    pub services: Vec<RankedService>,
}

fn label_of(critical: bool) -> CriticalityLabel {
    if critical {
        CriticalityLabel::Critical
    } else {
        CriticalityLabel::NotCritical
    }
}

/// Every override that is not rejected, by service id.
fn live_overrides(
    graph: &dyn graph::GraphStore,
) -> Result<Vec<(NodeRecord, Override)>, ServiceViewError> {
    let mut out = Vec::new();
    for status in [Status::Proposed, Status::Verified, Status::Approved] {
        for f in graph.list_by_status(status).map_err(graph_err)? {
            if let graph::StoredFact::Node(n) = f
                && n.kind == NodeKind::Override
                && let Ok(o) = serde_json::from_value::<Override>(n.body.clone())
            {
                out.push((n, o));
            }
        }
    }
    Ok(out)
}

/// The ranked service view of the journey that starts at `entry_point`, with overrides applied.
pub fn rank(
    graph: &dyn graph::GraphStore,
    spans: &Connection,
    entry_point: &str,
    projection: &ProjectionConfig,
    criticality: &CriticalityConfig,
) -> Result<Ranked, ServiceViewError> {
    let view = project(graph, spans, entry_point, projection)
        .map_err(|e| ServiceViewError::Query(e.to_string()))?;
    let scores =
        score(graph, &view, criticality).map_err(|e| ServiceViewError::Query(e.to_string()))?;
    let overrides = live_overrides(graph)?;
    let services = scores
        .into_iter()
        .filter_map(|scored| {
            let vs = view.services.iter().find(|s| s.name == scored.name)?;
            let id = format!("service:{}", scored.name);
            let over = overrides.iter().find(|(_, o)| o.service_id.as_str() == id);
            let computed_label = label_of(scored.critical);
            Some(RankedService {
                traces: vs.traces,
                node: vs.node.clone(),
                label: over.map_or(computed_label, |(_, o)| o.label),
                override_fact: over.map(|(n, _)| n.clone()),
                computed_label,
                scored,
            })
        })
        .collect();
    Ok(Ranked { view, services })
}

/// Run the stage: it may start once the code stage is approved (R4), and it then awaits approval.
pub fn run_stage(engine: &StageEngine, run_id: &str, now: i64) -> Result<(), ServiceViewError> {
    engine.ensure_can_start(run_id, Stage::ServiceView)?;
    engine.start(run_id, Stage::ServiceView, now)?;
    engine.complete(run_id, Stage::ServiceView, &Batch::default(), now)?;
    Ok(())
}

/// A person's decision about one service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverrideRequest {
    pub service: Id,
    pub label: CriticalityLabel,
    pub reason: String,
    pub actor: String,
}

fn clean(redactor: &Redactor, text: &str, max: usize) -> String {
    redactor
        .redact(text.trim())
        .trim()
        .chars()
        .take(max)
        .collect()
}

fn envelope(evidence: &Id, now: i64) -> Result<FactEnvelope, ServiceViewError> {
    Ok(FactEnvelope::new(
        Source::Human,
        Confidence::new(1.0).map_err(graph_err)?,
        EvidenceRef::new(evidence.as_str()).map_err(graph_err)?,
        Stage::ServiceView,
        Timestamp(now),
    ))
}

fn facts_for(o: &Override, now: i64) -> Result<(Vec<NodeRecord>, EdgeRecord), ServiceViewError> {
    let ev_id = Id::new(format!("evidence:{}", o.id.as_str())).map_err(graph_err)?;
    let ev = Evidence {
        id: ev_id.clone(),
        locator: EvidenceLocator::Doc {
            reference: format!("a decision by {}", o.actor),
        },
        envelope: envelope(&ev_id, now)?,
    };
    let mut own = o.clone();
    own.envelope = envelope(&ev_id, now)?;
    let has = Has {
        from: o.service_id.clone(),
        to: o.id.clone(),
        envelope: envelope(&ev_id, now)?,
    };
    Ok((
        vec![
            NodeRecord::new(NodeKind::Evidence, &ev_id, &ev).map_err(graph_err)?,
            NodeRecord::new(NodeKind::Override, &own.id, &own).map_err(graph_err)?,
        ],
        EdgeRecord::new(EdgeKind::Has, &o.service_id, &o.id, &has).map_err(graph_err)?,
    ))
}

/// Record a person's label for a service. Only while the stage awaits approval; audited before the
/// change; the decision is added to the stage's output and every earlier one is left as it is.
pub fn set_override(
    engine: &StageEngine,
    run_id: &str,
    req: &OverrideRequest,
    redactor: &Redactor,
    entry_point: &str,
    now: i64,
) -> Result<NodeRecord, ServiceViewError> {
    let reason = clean(redactor, &req.reason, MAX_REASON);
    let actor = clean(redactor, &req.actor, MAX_ACTOR);
    if reason.is_empty() {
        return Err(ServiceViewError::Invalid(
            "an override needs a reason".into(),
        ));
    }
    if actor.is_empty() {
        return Err(ServiceViewError::Invalid(format!(
            "the person deciding must be named, in at most {MAX_ACTOR} characters"
        )));
    }
    let _guard = engine.change_guard()?;
    let status = engine.status(run_id, Stage::ServiceView)?.status;
    if status != StageStatus::AwaitingApproval {
        return Err(ServiceViewError::NotEditable(status));
    }
    // The service must be one the journey uses; what its score says now is kept with the decision.
    let seen = {
        let conn = engine.conn()?;
        rank(
            engine.graph().as_ref(),
            &conn,
            entry_point,
            &ProjectionConfig::default(),
            &CriticalityConfig::default(),
        )?
        .services
        .into_iter()
        .find(|s| s.node.id == req.service)
    }
    .ok_or_else(|| ServiceViewError::NotFound(req.service.as_str().to_owned()))?;

    let oid = Id::new(format!("override:{}", req.service.as_str())).map_err(graph_err)?;
    let envelope_id = Id::new(format!("evidence:{}", oid.as_str())).map_err(graph_err)?;
    let new = Override {
        id: oid.clone(),
        service_id: req.service.clone(),
        label: req.label,
        reason,
        computed_label: seen.computed_label,
        score_at_decision: seen.scored.score,
        actor: actor.clone(),
        envelope: envelope(&envelope_id, now)?,
    };
    // What stands now (kept), and what this replaces (audited).
    let mut before = Value::Null;
    for (node, o) in live_overrides(engine.graph().as_ref())? {
        if o.id == oid {
            before = node.body;
        }
    }
    {
        let conn = engine.conn()?;
        conn.execute(
            "INSERT INTO audit_log (actor, action, object, before_json, after_json, at) VALUES (?1, 'override_label', ?2, ?3, ?4, ?5)",
            params![
                actor,
                req.service.as_str(),
                before.to_string(),
                serde_json::to_value(&new).map_err(graph_err)?.to_string(),
                now
            ],
        )
        .map_err(db("audit override"))
        .map_err(ServiceViewError::Stage)?;
    }
    // Only this service's facts are written; the stage's other output is not touched, so a failure
    // here never loses an earlier decision.
    let (nodes, edge) = facts_for(&new, now)?;
    engine.extend_output(
        run_id,
        Stage::ServiceView,
        &Batch {
            nodes,
            edges: vec![edge],
        },
    )?;
    engine
        .graph()
        .get_node(&oid)
        .map_err(graph_err)?
        .ok_or_else(|| ServiceViewError::Graph("the override was not stored".into()))
}
