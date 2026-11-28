//! Reconciliation of the declared and the observed architecture (S3.5, R5).
//!
//! The manifest says what should talk to what ([`ingest::manifest::Declared`]); the traces say what
//! does ([`telemetry::topology::Derived`]). Source precedence is trace over manifest, and neither
//! fact is silently dropped:
//!
//! * **Agreement or trace only:** one `CALLS` edge, the trace fact.
//! * **Disagreement** (the manifest declares a known protocol that differs from the traces', or a
//!   different sync/async mode): the trace fact is the active edge. The graph keys an edge by kind,
//!   source and target, so the manifest's own edge cannot sit beside it; what is kept is the
//!   manifest's *evidence node* (the file and key that made the claim), and a row in `conflicts`
//!   names the trace edge as the winner, that evidence node as the loser, and says in words what
//!   the manifest claimed and what the traces showed.
//! * **Declared, not observed:** a manifest edge no trace shows is kept as the manifest edge, with
//!   `call_count = 0` ("observed zero times", where `None` means traces were never consulted) and
//!   listed in [`Reconciled::declared_not_observed`]. It is not deleted and it is not a conflict.
//!   Nothing is flagged when there are no traces at all, because nothing was looked for.
//!
//! A conflict's facts are written as `edge:KIND|from|to` and `node:<id>`: the two kinds of fact
//! reference in the API contract.
//!
//! Services are merged by id, the trace fact winning; a manifest-only service is kept.

use std::collections::BTreeMap;

use graph::{Batch, EdgeKey, EdgeKind, EdgeRecord, NodeKind, NodeRecord};
use ingest::manifest::{Declared, DeclaredCall};
use rusqlite::params;
use sre_core::{CallMode, Calls, Evidence, EvidenceLocator, Id, Service, Stage, Timestamp};
use telemetry::topology::{Derived, DerivedCall};

use crate::stage::{StageEngine, StageError, db};

/// A disagreement between sources, ready for the `conflicts` table.
#[derive(Debug, Clone, PartialEq)]
pub struct Conflict {
    /// Stable for the pair, so recording it again does not duplicate it (R18).
    pub id: String,
    /// `edge:KIND|from|to` or `node:<id>`.
    pub winning_fact: String,
    pub losing_fact: String,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct Reconciled {
    /// The topology stage's output: nodes (services, evidence) and `CALLS` edges.
    pub batch: Batch,
    pub conflicts: Vec<Conflict>,
    /// Manifest edges that no trace shows, though traces exist.
    pub declared_not_observed: Vec<EdgeKey>,
}

fn mode_word(m: CallMode) -> &'static str {
    match m {
        CallMode::Sync => "sync",
        CallMode::Async => "async",
    }
}

fn plural(n: u64) -> String {
    if n == 1 {
        "1 call".to_owned()
    } else {
        format!("{n} calls")
    }
}

fn manifest_claim(m: &DeclaredCall) -> String {
    match &m.evidence.locator {
        EvidenceLocator::Manifest { file, key } => format!("{file}: {key}"),
        _ => m.evidence.id.as_str().to_owned(),
    }
}

/// Reconcile the declared and observed architecture as the topology stage's output.
pub fn reconcile(declared: &Declared, derived: &Derived, _now: Timestamp) -> Reconciled {
    let traces_exist = !derived.services.is_empty();
    let mut nodes: BTreeMap<Id, NodeRecord> = BTreeMap::new();
    let mut evidence: BTreeMap<Id, Evidence> = BTreeMap::new();
    let mut services: BTreeMap<Id, Service> = BTreeMap::new();

    // Manifest first, then the trace fact replaces it: trace outranks manifest (R5).
    for s in &declared.services {
        evidence.insert(s.evidence.id.clone(), s.evidence.clone());
        services.insert(s.service.id.clone(), s.service.clone());
    }
    for s in &derived.services {
        evidence.insert(s.evidence.id.clone(), s.evidence.clone());
        services.insert(s.service.id.clone(), s.service.clone());
    }
    for (id, s) in &services {
        if let Ok(n) = NodeRecord::new(NodeKind::Service, id, s) {
            nodes.insert(id.clone(), n);
        }
    }

    let manifest: BTreeMap<(Id, Id), &DeclaredCall> = declared
        .calls
        .iter()
        .map(|c| ((c.calls.from.clone(), c.calls.to.clone()), c))
        .collect();
    let trace: BTreeMap<(Id, Id), &DerivedCall> = derived
        .calls
        .iter()
        .map(|c| ((c.calls.from.clone(), c.calls.to.clone()), c))
        .collect();
    let mut pairs: Vec<&(Id, Id)> = manifest.keys().chain(trace.keys()).collect();
    pairs.sort();
    pairs.dedup();

    let mut edges = Vec::new();
    let mut conflicts = Vec::new();
    let mut declared_not_observed = Vec::new();
    for pair in pairs {
        let (from, to) = pair;
        let key = EdgeKey::new(EdgeKind::Calls, from.clone(), to.clone());
        let active: Calls = match (trace.get(pair), manifest.get(pair)) {
            (Some(t), m) => {
                evidence.insert(t.evidence.id.clone(), t.evidence.clone());
                if let Some(m) = m {
                    evidence.insert(m.evidence.id.clone(), m.evidence.clone());
                    // `unknown` on either side is "no protocol recognised", not a claim: a manifest
                    // that cannot tell the protocol, or a trace with no protocol attribute, does
                    // not contradict the other.
                    let protocol_differs = m.calls.protocol != "unknown"
                        && t.calls.protocol != "unknown"
                        && m.calls.protocol != t.calls.protocol;
                    if protocol_differs || m.calls.mode != t.calls.mode {
                        conflicts.push(Conflict {
                            id: format!("conflict:{key}"),
                            winning_fact: format!("edge:CALLS|{}|{}", from.as_str(), to.as_str()),
                            losing_fact: format!("node:{}", m.evidence.id.as_str()),
                            reason: format!(
                                "the manifest declares {} ({}) at {}; the traces show {} ({}) over {}, so the trace fact is active",
                                m.calls.protocol,
                                mode_word(m.calls.mode),
                                manifest_claim(m),
                                t.calls.protocol,
                                mode_word(t.calls.mode),
                                plural(t.calls.call_count.unwrap_or(0)),
                            ),
                        });
                    }
                }
                t.calls.clone()
            }
            (None, Some(m)) => {
                evidence.insert(m.evidence.id.clone(), m.evidence.clone());
                let mut calls = m.calls.clone();
                if traces_exist {
                    calls.call_count = Some(0);
                    declared_not_observed.push(key.clone());
                }
                calls
            }
            (None, None) => continue,
        };
        if let Ok(e) = EdgeRecord::new(EdgeKind::Calls, from, to, &active) {
            edges.push(e);
        }
    }

    for (id, ev) in &evidence {
        if let Ok(n) = NodeRecord::new(NodeKind::Evidence, id, ev) {
            nodes.insert(id.clone(), n);
        }
    }
    Reconciled {
        batch: Batch {
            nodes: nodes.into_values().collect(),
            edges,
        },
        conflicts,
        declared_not_observed,
    }
}

impl StageEngine {
    /// Write conflicts to the `conflicts` table. Recording one that is already there refreshes its
    /// text unless a person has resolved it; it never adds a second row.
    pub fn record_conflicts(
        &self,
        project_id: &str,
        conflicts: &[Conflict],
        now: i64,
    ) -> Result<(), StageError> {
        let mut conn = self.conn()?;
        let tx = conn.transaction().map_err(db("begin conflicts"))?;
        for c in conflicts {
            tx.execute(
                "INSERT INTO conflicts (id, project_id, winning_fact, losing_fact, reason, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT (id) DO UPDATE SET winning_fact = excluded.winning_fact, \
                    losing_fact = excluded.losing_fact, reason = excluded.reason \
                 WHERE conflicts.resolved_at IS NULL",
                params![c.id, project_id, c.winning_fact, c.losing_fact, c.reason, now],
            )
            .map_err(db("record conflict"))?;
        }
        tx.commit().map_err(db("commit conflicts"))
    }
}

/// Run the topology stage: start it, reconcile, write the output in one batch, record the
/// conflicts. The stage ends `awaiting_approval` (a person approves it, R4).
pub fn run_topology_stage(
    engine: &StageEngine,
    run_id: &str,
    project_id: &str,
    declared: &Declared,
    derived: &Derived,
    now: i64,
) -> Result<Reconciled, StageError> {
    engine.start(run_id, Stage::Topology, now)?;
    let reconciled = reconcile(declared, derived, Timestamp(now));
    engine.complete(run_id, Stage::Topology, &reconciled.batch, now)?;
    engine.record_conflicts(project_id, &reconciled.conflicts, now)?;
    Ok(reconciled)
}
