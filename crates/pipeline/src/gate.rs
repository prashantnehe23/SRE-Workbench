//! The approval gate (S2.2): the one place a person approves or rejects a stage's output.
//!
//! The same [`Gate`] serves every stage. A decision
//! - moves the stage (`awaiting_approval` to `approved`, or back to `pending`),
//! - records who decided, in what role, when and why (`approvals`),
//! - writes an audit entry with the stage's status before and after (`audit_log`),
//!
//! and the three commit together or not at all. Approving marks the stage's facts `approved`;
//! rejecting marks them `rejected`. Later stages read facts only through [`readable_facts`]
//! (R4), so nothing a person has not approved reaches them.

use std::fmt;
use std::sync::{Arc, Mutex};

use graph::{GraphError, GraphStore, StoredFact};
use rusqlite::{Transaction, params};
use sre_core::{Stage, Status};

use crate::stage::{
    CrashPoint, Event, StageEngine, StageError, StageState, next_status, stage_str,
};

/// The role a person decides in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Sre,
    Development,
    Business,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sre => "sre",
            Self::Development => "development",
            Self::Business => "business",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Self::Sre, Self::Development, Self::Business]
            .into_iter()
            .find(|r| r.as_str() == s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Approve,
    Reject,
}

/// A person's decision about a stage's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub verdict: Verdict,
    pub approver_name: String,
    pub approver_role: Role,
    pub comment: Option<String>,
}

impl Decision {
    pub fn approve(name: &str, role: Role, comment: Option<String>) -> Self {
        Self {
            verdict: Verdict::Approve,
            approver_name: name.to_owned(),
            approver_role: role,
            comment,
        }
    }

    pub fn reject(name: &str, role: Role, comment: Option<String>) -> Self {
        Self {
            verdict: Verdict::Reject,
            approver_name: name.to_owned(),
            approver_role: role,
            comment,
        }
    }
}

#[derive(Debug)]
pub enum GateError {
    /// The stage engine refused or failed.
    Stage(StageError),
    /// The decision itself is not acceptable (for example, no named person).
    InvalidDecision { reason: String },
    /// A fact in the stage is no longer `proposed` or `verified`, so the stage cannot be approved
    /// as it stands (a reject that stopped half way, say). Reject it again, then re-run it.
    NotApprovable {
        fact: String,
        status: Option<Status>,
    },
}

impl fmt::Display for GateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stage(e) => write!(f, "{e}"),
            Self::InvalidDecision { reason } => write!(f, "invalid decision: {reason}"),
            Self::NotApprovable { fact, status } => match status {
                Some(s) => write!(
                    f,
                    "cannot approve: {fact} is {s:?}, not proposed or verified"
                ),
                None => write!(f, "cannot approve: {fact} no longer exists"),
            },
        }
    }
}

impl std::error::Error for GateError {}

impl From<StageError> for GateError {
    fn from(e: StageError) -> Self {
        Self::Stage(e)
    }
}

/// What later stages are allowed to read (R4): facts a person has approved, or the validator has
/// verified. Anything `proposed` or `rejected` is left out. The context builder (S2.8) must build
/// a stage's input from this and from nothing else.
pub fn readable_facts(graph: &dyn GraphStore) -> Result<Vec<StoredFact>, GraphError> {
    let mut facts = graph.list_by_status(Status::Verified)?;
    facts.extend(graph.list_by_status(Status::Approved)?);
    Ok(facts)
}

/// Approves and rejects stages, for every stage.
pub struct Gate {
    engine: Arc<StageEngine>,
    /// Decisions on this gate run one at a time, so an approve and a reject on the same stage
    /// cannot interleave (one would otherwise reject the facts the other just approved).
    decisions: Mutex<()>,
}

impl Gate {
    pub fn new(engine: Arc<StageEngine>) -> Self {
        Self {
            engine,
            decisions: Mutex::new(()),
        }
    }

    pub fn engine(&self) -> &StageEngine {
        &self.engine
    }

    /// The shared engine, for what must keep it (a metered provider records calls through it).
    pub fn engine_arc(&self) -> &Arc<StageEngine> {
        &self.engine
    }

    /// Record a person's decision about a stage that is `awaiting_approval`.
    ///
    /// Refused, with nothing recorded, if the person is not named, the stage is in another state,
    /// or (for an approval) any of its facts is no longer `proposed` or `verified`.
    pub fn decide(
        &self,
        run_id: &str,
        stage: Stage,
        decision: &Decision,
        now: i64,
    ) -> Result<StageState, GateError> {
        let _one_at_a_time = self.decisions.lock().map_err(|_| StageError::Db {
            context: "lock the gate".into(),
            message: "mutex poisoned".into(),
        })?;
        let _no_change_in_flight = self.engine.change_guard()?;
        let name = decision.approver_name.trim();
        if name.is_empty() {
            return Err(GateError::InvalidDecision {
                reason: "the approver must be named".into(),
            });
        }
        let comment = decision
            .comment
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty());
        match decision.verdict {
            Verdict::Approve => {
                // The stage's state first: a stage that is not awaiting approval is an illegal
                // transition whatever state its facts are in.
                let current = self.engine.status(run_id, stage)?;
                next_status(current.status, Event::Approve).map_err(|e| e.at(stage))?;
                let keys = self.engine.intent_keys(run_id, stage)?;
                for key in &keys {
                    match self.engine.fact_status(key)? {
                        Some(Status::Proposed | Status::Verified) => {}
                        other => {
                            return Err(GateError::NotApprovable {
                                fact: key.to_string(),
                                status: other,
                            });
                        }
                    }
                }
                let record = |tx: &Transaction<'_>| {
                    record(
                        tx,
                        run_id,
                        stage,
                        decision,
                        name,
                        comment,
                        "approved",
                        "approved",
                        "stage.approve",
                        now,
                    )
                };
                self.engine.approve_with(run_id, stage, now, &record)?;
                // The stage is approved but its facts are not yet readable. A crash here is safe
                // (nothing is exposed early) and `recover` finishes the job.
                if self.engine.crash_point(CrashPoint::AfterApprovalFlip) {
                    return Err(StageError::Crashed(CrashPoint::AfterApprovalFlip).into());
                }
                self.engine.approve_facts(&keys)?;
            }
            Verdict::Reject => {
                let record = |tx: &Transaction<'_>| {
                    record(
                        tx,
                        run_id,
                        stage,
                        decision,
                        name,
                        comment,
                        "rejected",
                        "pending",
                        "stage.reject",
                        now,
                    )
                };
                self.engine.reject_with(run_id, stage, now, &record)?;
            }
        }
        Ok(self.engine.status(run_id, stage)?)
    }
}

/// The approval record and the audit entry, written in the transaction that moves the stage.
#[allow(clippy::too_many_arguments)]
fn record(
    tx: &Transaction<'_>,
    run_id: &str,
    stage: Stage,
    decision: &Decision,
    name: &str,
    comment: Option<&str>,
    decision_text: &str,
    after_status: &str,
    action: &str,
    now: i64,
) -> Result<(), StageError> {
    let db = |context: &'static str| {
        move |e: rusqlite::Error| StageError::Db {
            context: context.into(),
            message: e.to_string(),
        }
    };
    let stage_run_id = format!("{run_id}:{}", stage_str(stage));
    let earlier: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM approvals WHERE stage_run_id = ?1",
            params![stage_run_id],
            |r| r.get(0),
        )
        .map_err(db("count approvals"))?;
    tx.execute(
        "INSERT INTO approvals (id, stage_run_id, decision, approver_name, approver_role, comment, decided_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![format!("{stage_run_id}:{}", earlier + 1), stage_run_id, decision_text, name, decision.approver_role.as_str(), comment, now],
    )
    .map_err(db("record approval"))?;
    let before = serde_json::json!({ "status": "awaiting_approval" }).to_string();
    let after = serde_json::json!({ "status": after_status, "role": decision.approver_role.as_str(), "comment": comment }).to_string();
    tx.execute(
        "INSERT INTO audit_log (actor, action, object, before_json, after_json, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![name, action, stage_run_id, before, after, now],
    )
    .map_err(db("write audit entry"))?;
    Ok(())
}
