//! The agreement record (S9.3, R4, R7, R8): an SLO, and who agreed it.
//!
//! An SLO is created only from an APPROVED SLI and needs at least one named approver, in a role of
//! SRE, development or business. It is a fact a person made: `source = human`, confidence 1.0,
//! status `approved`, with a TARGETS edge to its SLI. The people, the time and the error budget
//! policy are kept in the operational store (R17). The window is not a choice: it is 30 days
//! rolling (R7).

use std::fmt;

use graph::{EdgeKind, EdgeRecord, NodeKind, NodeRecord};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sre_core::redact::Redactor;
use sre_core::{
    Confidence, EvidenceRef, FactEnvelope, Id, Sli, Slo, Source, Stage, Status, Target, Targets,
    Timestamp,
};

use crate::gate::Role;
use crate::stage::StageEngine;

/// The longest approver name kept, in characters.
const MAX_NAME: usize = 100;
/// The longest error budget policy kept, in characters.
const MAX_POLICY: usize = 4_000;

/// What backs the agreement (R8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Synthetic,
    Observed,
    Mixed,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Synthetic => "synthetic",
            Origin::Observed => "observed",
            Origin::Mixed => "mixed",
        }
    }

    fn parse(s: &str) -> Origin {
        match s {
            "observed" => Origin::Observed,
            "mixed" => Origin::Mixed,
            _ => Origin::Synthetic,
        }
    }
}

#[derive(Debug)]
pub enum SloError {
    NoSuchSli(String),
    /// The SLI exists but is not `approved` (R4).
    SliNotApproved,
    /// No approver, or one without a name.
    ApproverRequired,
    /// The SLI already has an agreement.
    AlreadyAgreed(String),
    Store(String),
}

impl fmt::Display for SloError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchSli(id) => write!(f, "no SLI `{id}`"),
            Self::SliNotApproved => write!(
                f,
                "the SLI is not approved yet; approve the SLI stage before agreeing an SLO"
            ),
            Self::ApproverRequired => write!(
                f,
                "an SLO needs at least one named approver, each with a name and a role of sre, development or business"
            ),
            Self::AlreadyAgreed(id) => write!(f, "`{id}` already has an agreed SLO"),
            Self::Store(m) => write!(f, "the agreement could not be stored: {m}"),
        }
    }
}

impl std::error::Error for SloError {}

fn store(e: impl fmt::Display) -> SloError {
    SloError::Store(e.to_string())
}

/// One person's approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approver {
    pub name: String,
    pub role: Role,
}

/// One approval as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    pub name: String,
    pub role: String,
    pub at: i64,
}

/// An agreed SLO as it is read back.
#[derive(Debug, Clone, PartialEq)]
pub struct SloRecord {
    /// The `Slo` fact (id, name, target, envelope).
    pub slo: Value,
    pub sli_id: String,
    pub approvals: Vec<Approval>,
    pub error_budget_policy: Option<String>,
    pub origin: Origin,
    pub created_at: i64,
}

impl SloRecord {
    /// As the API's `SloView`. The window is always 30 days (R7).
    pub fn json(&self) -> Value {
        json!({
            "slo": self.slo,
            "sli_id": self.sli_id,
            "window_days": 30,
            "approvals": self.approvals.iter().map(|a| json!({"name": a.name, "role": a.role, "at": a.at})).collect::<Vec<_>>(),
            "error_budget_policy": self.error_budget_policy,
            "origin": self.origin.as_str(),
            "created_at": self.created_at,
        })
    }
}

/// What to record.
pub struct NewSlo<'a> {
    pub project_id: &'a str,
    pub sli_id: &'a Id,
    pub target: Target,
    pub approvers: Vec<Approver>,
    pub error_budget_policy: Option<String>,
    pub origin: Origin,
    pub now: i64,
}

fn clean(r: &Redactor, text: &str, max: usize) -> String {
    r.redact(text.trim()).trim().chars().take(max).collect()
}

/// Whether a (cleaned) name names anyone: it must hold something a person could be called once the
/// redaction markers and every blank or invisible character are taken out. A name that was only a
/// secret, only spaces, or only zero-width characters is no name.
fn is_named(name: &str) -> bool {
    let mut rest = name;
    let mut kept = String::new();
    while let Some(start) = rest.find("[REDACTED") {
        kept.push_str(&rest[..start]);
        rest = match rest[start..].find(']') {
            Some(end) => &rest[start + end + 1..],
            None => "",
        };
    }
    kept.push_str(rest);
    kept.chars().any(|c| {
        !(c.is_whitespace()
            || c.is_control()
            || matches!(c, '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}'))
    })
}

/// The SLO id for an SLI: `sli:a.b` is agreed as `slo:a.b`, so the same SLI always maps to the
/// same SLO (R18).
pub fn slo_id_for(sli: &Id) -> Result<Id, SloError> {
    let rest = sli.as_str().strip_prefix("sli:").unwrap_or(sli.as_str());
    Id::new(format!("slo:{rest}")).map_err(store)
}

/// What data backs an SLI: a finished baseline (synthetic) and/or imported spans (observed). With
/// neither, nothing real backs it, so it is labelled synthetic (R8).
pub fn origin_for(conn: &Connection, project_id: &str, sli: &Sli) -> Origin {
    let simulated: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM simulations WHERE project_id = ?1 AND sli_id = ?2 AND status = 'done'",
            params![project_id, sli.id.as_str()],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let observed: i64 = if sli.valid.source == sre_core::EventSource::Span {
        conn.query_row(
            "SELECT COUNT(*) FROM spans WHERE service = ?1 AND name = ?2",
            params![sli.valid.service, sli.valid.name],
            |r| r.get(0),
        )
        .unwrap_or(0)
    } else {
        0
    };
    match (simulated > 0, observed > 0) {
        (true, true) => Origin::Mixed,
        (false, true) => Origin::Observed,
        _ => Origin::Synthetic,
    }
}

/// Record the agreement. Nothing is recorded unless every rule holds.
pub fn agree(
    engine: &StageEngine,
    new: NewSlo<'_>,
    redactor: &Redactor,
) -> Result<SloRecord, SloError> {
    let _guard = engine.change_guard().map_err(store)?;
    let graph = engine.graph();

    // Who agreed it: named, trimmed, redacted and capped; the same person in the same role once.
    let mut approvers: Vec<Approver> = Vec::new();
    for a in &new.approvers {
        let name = clean(redactor, &a.name, MAX_NAME);
        if !is_named(&name) {
            return Err(SloError::ApproverRequired);
        }
        let one = Approver { name, role: a.role };
        if !approvers.contains(&one) {
            approvers.push(one);
        }
    }
    if approvers.is_empty() {
        return Err(SloError::ApproverRequired);
    }

    // From an approved SLI only (R4).
    let node = graph
        .get_node(new.sli_id)
        .map_err(store)?
        .filter(|n| n.kind == NodeKind::Sli)
        .ok_or_else(|| SloError::NoSuchSli(new.sli_id.as_str().to_owned()))?;
    if node.status != Status::Approved {
        return Err(SloError::SliNotApproved);
    }
    let sli: Sli = serde_json::from_value(node.body).map_err(store)?;
    let slo_id = slo_id_for(new.sli_id)?;

    let conn = engine.conn().map_err(store)?;
    let exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM slo_records WHERE project_id = ?1 AND (sli_id = ?2 OR slo_id = ?3)",
            params![new.project_id, new.sli_id.as_str(), slo_id.as_str()],
            |r| r.get(0),
        )
        .map_err(store)?;
    if exists > 0 {
        return Err(SloError::AlreadyAgreed(new.sli_id.as_str().to_owned()));
    }

    // The agreement is a fact a person made.
    let mut envelope = FactEnvelope::new(
        Source::Human,
        Confidence::new(1.0).map_err(store)?,
        EvidenceRef::new(format!("approval:{}", slo_id.as_str())).map_err(store)?,
        Stage::Slo,
        Timestamp(new.now),
    );
    envelope.status = Status::Approved;
    let slo = Slo {
        id: slo_id.clone(),
        name: sli.name.clone(),
        target: new.target,
        envelope: envelope.clone(),
    };
    let policy = new
        .error_budget_policy
        .as_deref()
        .map(|p| clean(redactor, p, MAX_POLICY))
        .filter(|p| !p.is_empty());

    // SQLite first, uncommitted; then the graph; then commit. A failure in the graph leaves nothing.
    let tx = conn.unchecked_transaction().map_err(store)?;
    tx.execute(
        "INSERT INTO slo_records (project_id, slo_id, sli_id, error_budget_policy, origin, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![new.project_id, slo_id.as_str(), new.sli_id.as_str(), policy, new.origin.as_str(), new.now],
    )
    .map_err(store)?;
    for (i, a) in approvers.iter().enumerate() {
        tx.execute(
            "INSERT INTO slo_approvals (project_id, slo_id, position, name, role, approved_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![new.project_id, slo_id.as_str(), i as i64, a.name, a.role.as_str(), new.now],
        )
        .map_err(store)?;
    }
    let names: Vec<String> = approvers
        .iter()
        .map(|a| format!("{} ({})", a.name, a.role.as_str()))
        .collect();
    tx.execute(
        "INSERT INTO audit_log (actor, action, object, before_json, after_json, at) VALUES (?1, 'slo_agreed', ?2, '{}', ?3, ?4)",
        params![
            approvers[0].name,
            slo_id.as_str(),
            json!({"sli": new.sli_id.as_str(), "target": new.target.get(), "approved_by": names}).to_string(),
            new.now
        ],
    )
    .map_err(store)?;
    graph
        .upsert_node(&NodeRecord::new(NodeKind::Slo, &slo_id, &slo).map_err(store)?)
        .map_err(store)?;
    let edge = EdgeRecord::new(
        EdgeKind::Targets,
        &slo_id,
        new.sli_id,
        &Targets {
            from: slo_id.clone(),
            to: new.sli_id.clone(),
            envelope,
        },
    )
    .map_err(store)?;
    let written = graph.upsert_edge(&edge).map_err(store);
    // If the edge or the commit fails, do not leave an approved SLO in the graph that has no
    // approvers in the store: reject what was written (best effort) and report the failure.
    let committed = written.and_then(|()| tx.commit().map_err(store));
    if let Err(e) = committed {
        let _ = graph.set_status(&graph::FactKey::Node(slo_id.clone()), Status::Rejected);
        let _ = graph.set_status(&graph::FactKey::Edge(edge.key()), Status::Rejected);
        return Err(e);
    }
    drop(conn);
    get(engine, new.project_id, &slo_id)?
        .ok_or_else(|| SloError::Store("it was not found after being recorded".into()))
}

/// One `slo_records` row.
struct StoredRow {
    slo_id: String,
    sli_id: String,
    policy: Option<String>,
    origin: String,
    created_at: i64,
}

fn row_to_record(
    engine: &StageEngine,
    conn: &Connection,
    project_id: &str,
    row: StoredRow,
) -> Result<Option<SloRecord>, SloError> {
    let Ok(id) = Id::new(&row.slo_id) else {
        return Ok(None);
    };
    let Some(node) = engine.graph().get_node(&id).map_err(store)? else {
        return Ok(None);
    };
    let mut stmt = conn
        .prepare("SELECT name, role, approved_at FROM slo_approvals WHERE project_id = ?1 AND slo_id = ?2 ORDER BY position")
        .map_err(store)?;
    let approvals = stmt
        .query_map(params![project_id, row.slo_id], |r| {
            Ok(Approval {
                name: r.get(0)?,
                role: r.get(1)?,
                at: r.get(2)?,
            })
        })
        .map_err(store)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(store)?;
    Ok(Some(SloRecord {
        slo: node.body,
        sli_id: row.sli_id,
        approvals,
        error_budget_policy: row.policy,
        origin: Origin::parse(&row.origin),
        created_at: row.created_at,
    }))
}

fn rows(
    conn: &Connection,
    project_id: &str,
    only: Option<&str>,
) -> Result<Vec<StoredRow>, SloError> {
    let mut stmt = conn
        .prepare(
            "SELECT slo_id, sli_id, error_budget_policy, origin, created_at FROM slo_records \
             WHERE project_id = ?1 AND (?2 IS NULL OR slo_id = ?2) ORDER BY created_at, slo_id",
        )
        .map_err(store)?;
    stmt.query_map(params![project_id, only], |r| {
        Ok(StoredRow {
            slo_id: r.get(0)?,
            sli_id: r.get(1)?,
            policy: r.get(2)?,
            origin: r.get(3)?,
            created_at: r.get(4)?,
        })
    })
    .map_err(store)?
    .collect::<Result<Vec<_>, _>>()
    .map_err(store)
}

/// Every agreed SLO of the project, oldest first.
pub fn list(engine: &StageEngine, project_id: &str) -> Result<Vec<SloRecord>, SloError> {
    let conn = engine.conn().map_err(store)?;
    let mut out = Vec::new();
    for row in rows(&conn, project_id, None)? {
        if let Some(r) = row_to_record(engine, &conn, project_id, row)? {
            out.push(r);
        }
    }
    Ok(out)
}

/// One agreed SLO of the project.
pub fn get(
    engine: &StageEngine,
    project_id: &str,
    slo_id: &Id,
) -> Result<Option<SloRecord>, SloError> {
    let conn = engine.conn().map_err(store)?;
    match rows(&conn, project_id, Some(slo_id.as_str()))?
        .into_iter()
        .next()
    {
        Some(row) => row_to_record(engine, &conn, project_id, row),
        None => Ok(None),
    }
}
