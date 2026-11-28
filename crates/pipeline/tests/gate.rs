//! S2.2: the approval gate. A person approves or rejects a stage's output; only then can later
//! stages read it (R4); every decision is recorded and audited. Runs on both graph backends.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::Arc;

use graph::conformance::{edge, svc};
use graph::{Batch, EdgeKind, FactKey, GraphStore, StoredFact};
use pipeline::gate::{Decision, Gate, GateError, Role, readable_facts};
use pipeline::stage::{CrashPoint, StageEngine, StageError, StageStatus};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use rusqlite::Connection;
use sre_core::{Id, Stage, Status};
use tempfile::TempDir;

type MakeGraph = fn(&Path) -> Arc<dyn GraphStore>;

fn sqlite(p: &Path) -> Arc<dyn GraphStore> {
    Arc::new(graph::sqlite::SqliteGraph::open(p).unwrap())
}
fn relate(p: &Path) -> Arc<dyn GraphStore> {
    Arc::new(graph::relate_store::RelateGraph::open(p).unwrap())
}

const BACKENDS: [(&str, &str, MakeGraph); 2] = [
    ("sqlite", "graph.sqlite", sqlite),
    ("relate", "graph.rl", relate),
];
const RUN: &str = "run1";
const STAGE: Stage = Stage::Topology;

struct World {
    dir: TempDir,
    graph_file: &'static str,
    make: MakeGraph,
}

impl World {
    fn open(&self, crash: Option<CrashPoint>) -> (Gate, Arc<dyn GraphStore>) {
        let db = self.dir.path().join("workbench.db");
        let backup = self.dir.path().join("backups");
        let conn = open_with(
            &StoreFiles {
                db: &db,
                graph: None,
                backup_dir: &backup,
            },
            MIGRATIONS,
            "x",
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO projects (id, name, created_at) VALUES ('p1', 'demo', 1)",
            [],
        )
        .unwrap();
        let graph = (self.make)(&self.dir.path().join(self.graph_file));
        let mut engine = StageEngine::new(conn, graph.clone());
        if let Some(point) = crash {
            engine = engine.with_crash_hook(Arc::new(move |p| p == point));
        }
        (Gate::new(Arc::new(engine)), graph)
    }

    /// A separate look at the operational database, as a person running SQL would see it.
    fn sql(&self) -> Connection {
        Connection::open(self.dir.path().join("workbench.db")).unwrap()
    }
}

fn each_backend(test: impl Fn(&str, &World)) {
    for (name, file, make) in BACKENDS {
        test(
            name,
            &World {
                dir: tempfile::tempdir().unwrap(),
                graph_file: file,
                make,
            },
        );
    }
}

fn output() -> Batch {
    let (a, b) = (svc("a"), svc("b"));
    let e = edge(EdgeKind::Calls, &a, &b);
    Batch {
        nodes: vec![a, b],
        edges: vec![e],
    }
}

/// A run whose topology stage has finished and is waiting for a person.
fn awaiting(gate: &Gate) {
    let engine = gate.engine();
    engine.create_run(RUN, "p1", "journey:checkout", 1).unwrap();
    engine.start(RUN, STAGE, 2).unwrap();
    engine.complete(RUN, STAGE, &output(), 3).unwrap();
}

fn count(g: &Arc<dyn GraphStore>, s: Status) -> usize {
    g.list_by_status(s).unwrap().len()
}

fn alex() -> Decision {
    Decision::approve("Alex Rivera", Role::Sre, None)
}

// ---- R4: what later stages may read

#[test]
fn later_stages_read_only_verified_or_approved_facts() {
    each_backend(|name, w| {
        let (_gate, graph) = w.open(None);
        let facts: Vec<_> = ["proposed", "rejected", "verified", "approved"]
            .iter()
            .map(|s| svc(s))
            .collect();
        graph
            .upsert_batch(&Batch {
                nodes: facts.clone(),
                edges: vec![],
            })
            .unwrap();
        for (node, status) in facts.iter().zip([
            Status::Proposed,
            Status::Rejected,
            Status::Verified,
            Status::Approved,
        ]) {
            graph
                .set_status(&FactKey::Node(node.id.clone()), status)
                .unwrap();
        }
        let readable: Vec<String> = readable_facts(graph.as_ref())
            .unwrap()
            .into_iter()
            .map(|f| match f {
                StoredFact::Node(n) => n.id.as_str().to_owned(),
                StoredFact::Edge(e) => e.key().to_string(),
            })
            .collect();
        assert_eq!(readable.len(), 2, "{name}: {readable:?}");
        assert!(
            readable.contains(&"service:verified".to_owned())
                && readable.contains(&"service:approved".to_owned()),
            "{name}"
        );
        assert!(
            !readable
                .iter()
                .any(|r| r.contains("proposed") || r.contains("rejected")),
            "{name}: a proposed or rejected fact reached the next stage's input"
        );
    });
}

#[test]
fn a_stages_output_becomes_readable_only_when_a_person_approves_it() {
    each_backend(|name, w| {
        let (gate, graph) = w.open(None);
        awaiting(&gate);
        assert!(
            readable_facts(graph.as_ref()).unwrap().is_empty(),
            "{name}: awaiting approval, so nothing is readable yet"
        );
        gate.decide(RUN, STAGE, &alex(), 4).unwrap();
        assert_eq!(
            readable_facts(graph.as_ref()).unwrap().len(),
            3,
            "{name}: approved, so all three facts are readable"
        );
        assert_eq!(count(&graph, Status::Approved), 3, "{name}");
        assert_eq!(count(&graph, Status::Proposed), 0, "{name}");
    });
}

#[test]
fn a_rejected_stage_leaves_nothing_readable() {
    each_backend(|name, w| {
        let (gate, graph) = w.open(None);
        awaiting(&gate);
        gate.decide(
            RUN,
            STAGE,
            &Decision::reject("Alex Rivera", Role::Sre, Some("steps are missing".into())),
            4,
        )
        .unwrap();
        assert!(readable_facts(graph.as_ref()).unwrap().is_empty(), "{name}");
        assert_eq!(
            gate.engine().status(RUN, STAGE).unwrap().status,
            StageStatus::Pending,
            "{name}"
        );
        assert_eq!(count(&graph, Status::Rejected), 3, "{name}");
    });
}

// ---- recording and auditing every decision

#[test]
fn an_approval_is_recorded_with_who_when_and_why_and_audited() {
    each_backend(|name, w| {
        let (gate, _g) = w.open(None);
        awaiting(&gate);
        let state = gate
            .decide(
                RUN,
                STAGE,
                &Decision::approve(
                    "Alex Rivera",
                    Role::Business,
                    Some("matches the architecture".into()),
                ),
                1234,
            )
            .unwrap();
        assert_eq!(state.status, StageStatus::Approved, "{name}");
        let sql = w.sql();
        let (decision, name_, role, comment, at, stage_run): (String, String, String, Option<String>, i64, String) = sql
            .query_row("SELECT decision, approver_name, approver_role, comment, decided_at, stage_run_id FROM approvals", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
            })
            .unwrap();
        assert_eq!(
            (decision.as_str(), name_.as_str(), role.as_str()),
            ("approved", "Alex Rivera", "business"),
            "{name}"
        );
        assert_eq!(
            (comment.as_deref(), at, stage_run.as_str()),
            (Some("matches the architecture"), 1234, "run1:topology"),
            "{name}"
        );
        let (actor, action, object, before, after, audited_at): (
            String,
            String,
            String,
            String,
            String,
            i64,
        ) = sql
            .query_row(
                "SELECT actor, action, object, before_json, after_json, at FROM audit_log",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            (actor.as_str(), action.as_str(), object.as_str(), audited_at),
            ("Alex Rivera", "stage.approve", "run1:topology", 1234),
            "{name}"
        );
        let (before, after): (serde_json::Value, serde_json::Value) = (
            serde_json::from_str(&before).unwrap(),
            serde_json::from_str(&after).unwrap(),
        );
        assert_eq!(before["status"], "awaiting_approval", "{name}");
        assert_eq!(after["status"], "approved", "{name}");
        assert_eq!(after["comment"], "matches the architecture", "{name}");
    });
}

#[test]
fn a_rejection_is_recorded_and_audited_too() {
    each_backend(|name, w| {
        let (gate, _g) = w.open(None);
        awaiting(&gate);
        gate.decide(
            RUN,
            STAGE,
            &Decision::reject(
                "Sam Lee",
                Role::Development,
                Some("missing the confirmation page".into()),
            ),
            77,
        )
        .unwrap();
        let sql = w.sql();
        let (decision, role, comment): (String, String, Option<String>) = sql
            .query_row(
                "SELECT decision, approver_role, comment FROM approvals",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (decision.as_str(), role.as_str(), comment.as_deref()),
            (
                "rejected",
                "development",
                Some("missing the confirmation page")
            ),
            "{name}"
        );
        let (actor, action, after): (String, String, String) = sql
            .query_row("SELECT actor, action, after_json FROM audit_log", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(
            (actor.as_str(), action.as_str()),
            ("Sam Lee", "stage.reject"),
            "{name}"
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&after).unwrap()["status"],
            "pending",
            "{name}"
        );
    });
}

#[test]
fn every_decision_adds_a_row_to_both_tables() {
    each_backend(|name, w| {
        let (gate, _g) = w.open(None);
        awaiting(&gate);
        gate.decide(RUN, STAGE, &Decision::reject("A", Role::Sre, None), 4)
            .unwrap();
        gate.engine().start(RUN, STAGE, 5).unwrap();
        gate.engine().complete(RUN, STAGE, &output(), 6).unwrap();
        gate.decide(RUN, STAGE, &alex(), 7).unwrap();
        let sql = w.sql();
        let n = |t: &str| {
            sql.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
        };
        assert_eq!((n("approvals"), n("audit_log")), (2, 2), "{name}");
    });
}

#[test]
fn a_refused_decision_writes_no_record_and_changes_nothing() {
    each_backend(|name, w| {
        let (gate, graph) = w.open(None);
        let engine = gate.engine();
        engine.create_run(RUN, "p1", "journey:checkout", 1).unwrap();
        // Not awaiting approval yet.
        let err = gate.decide(RUN, STAGE, &alex(), 2).unwrap_err();
        assert!(
            matches!(err, GateError::Stage(StageError::IllegalTransition { .. })),
            "{name}: {err}"
        );
        engine.start(RUN, STAGE, 3).unwrap();
        engine.complete(RUN, STAGE, &output(), 4).unwrap();
        // A decision with no named person.
        let err = gate
            .decide(RUN, STAGE, &Decision::approve("   ", Role::Sre, None), 5)
            .unwrap_err();
        assert!(
            matches!(err, GateError::InvalidDecision { .. }),
            "{name}: {err}"
        );
        let sql = w.sql();
        let n = |t: &str| {
            sql.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
        };
        assert_eq!(
            (n("approvals"), n("audit_log")),
            (0, 0),
            "{name}: refusals leave no trace"
        );
        assert_eq!(
            engine.status(RUN, STAGE).unwrap().status,
            StageStatus::AwaitingApproval,
            "{name}"
        );
        assert_eq!(count(&graph, Status::Proposed), 3, "{name}");
    });
}

#[test]
fn a_stage_with_a_rejected_fact_cannot_be_approved() {
    each_backend(|name, w| {
        let (gate, graph) = w.open(None);
        awaiting(&gate);
        // What a reject that stopped half way leaves behind.
        graph
            .set_status(
                &FactKey::Node(Id::new("service:a").unwrap()),
                Status::Rejected,
            )
            .unwrap();
        let err = gate.decide(RUN, STAGE, &alex(), 4).unwrap_err();
        assert!(
            matches!(err, GateError::NotApprovable { .. }),
            "{name}: {err}"
        );
        let sql = w.sql();
        let n = |t: &str| {
            sql.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
        };
        assert_eq!(
            (n("approvals"), n("audit_log")),
            (0, 0),
            "{name}: a refused approval leaves no trace"
        );
        assert_eq!(
            gate.engine().status(RUN, STAGE).unwrap().status,
            StageStatus::AwaitingApproval,
            "{name}"
        );
        assert_eq!(count(&graph, Status::Approved), 0, "{name}");
        // Rejecting it again finishes the job.
        gate.decide(
            RUN,
            STAGE,
            &Decision::reject("Alex Rivera", Role::Sre, None),
            5,
        )
        .unwrap();
        assert_eq!(count(&graph, Status::Rejected), 3, "{name}");
    });
}

#[test]
fn verified_facts_are_approved_with_the_rest_of_the_stage() {
    each_backend(|name, w| {
        let (gate, graph) = w.open(None);
        awaiting(&gate);
        // The validator (S2.9) has already verified one of the facts.
        graph
            .set_status(
                &FactKey::Node(Id::new("service:a").unwrap()),
                Status::Verified,
            )
            .unwrap();
        gate.decide(RUN, STAGE, &alex(), 4).unwrap();
        assert_eq!(count(&graph, Status::Approved), 3, "{name}");
    });
}

// ---- a crash while approving

#[test]
fn a_crash_after_the_stage_is_approved_but_before_its_facts_are_leaves_nothing_readable_and_recovers()
 {
    each_backend(|name, w| {
        {
            let (gate, graph) = w.open(Some(CrashPoint::AfterApprovalFlip));
            awaiting(&gate);
            let err = gate.decide(RUN, STAGE, &alex(), 4).unwrap_err();
            assert!(
                matches!(err, GateError::Stage(StageError::Crashed(_))),
                "{name}: {err}"
            );
            assert_eq!(
                gate.engine().status(RUN, STAGE).unwrap().status,
                StageStatus::Approved,
                "{name}"
            );
            // Safe in between: the facts are not approved yet, so later stages still cannot read them.
            assert!(readable_facts(graph.as_ref()).unwrap().is_empty(), "{name}");
        }
        let (gate, graph) = w.open(None);
        gate.engine().recover(10).unwrap();
        assert_eq!(
            count(&graph, Status::Approved),
            3,
            "{name}: recovery finishes the approval"
        );
        assert_eq!(readable_facts(graph.as_ref()).unwrap().len(), 3, "{name}");
        // Recovering again does nothing more.
        gate.engine().recover(11).unwrap();
        assert_eq!(count(&graph, Status::Approved), 3, "{name}");
    });
}

// ---- the decision is atomic

/// An approvals row that makes the next decision's record collide on its primary key.
fn poison(w: &World) {
    w.sql()
        .execute(
            "INSERT INTO approvals (id, stage_run_id, decision, approver_name, approver_role, decided_at)
             VALUES ('run1:topology:1', 'run1:code', 'approved', 'someone', 'sre', 1)",
            [],
        )
        .unwrap();
}

#[test]
fn if_the_decision_cannot_be_recorded_the_stage_does_not_move() {
    each_backend(|name, w| {
        let (gate, graph) = w.open(None);
        awaiting(&gate);
        poison(w);
        let err = gate.decide(RUN, STAGE, &alex(), 4).unwrap_err();
        assert!(
            matches!(err, GateError::Stage(StageError::Db { .. })),
            "{name}: {err}"
        );
        // The state change and the audit entry are one unit: neither happened.
        assert_eq!(
            gate.engine().status(RUN, STAGE).unwrap().status,
            StageStatus::AwaitingApproval,
            "{name}"
        );
        let n = |t: &str| {
            w.sql()
                .query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
        };
        assert_eq!(
            (n("approvals"), n("audit_log")),
            (1, 0),
            "{name}: only the poison row, and no audit entry"
        );
        assert_eq!(
            (
                count(&graph, Status::Proposed),
                count(&graph, Status::Approved)
            ),
            (3, 0),
            "{name}: no fact was approved"
        );
        assert!(readable_facts(graph.as_ref()).unwrap().is_empty(), "{name}");
    });
}

#[test]
fn a_reject_that_cannot_be_recorded_can_simply_be_repeated() {
    each_backend(|name, w| {
        let (gate, graph) = w.open(None);
        awaiting(&gate);
        poison(w);
        let reject = Decision::reject("Alex Rivera", Role::Sre, None);
        assert!(gate.decide(RUN, STAGE, &reject, 4).is_err(), "{name}");
        assert_eq!(
            gate.engine().status(RUN, STAGE).unwrap().status,
            StageStatus::AwaitingApproval,
            "{name}: the stage did not move"
        );
        assert_eq!(
            count(&graph, Status::Rejected),
            3,
            "{name}: its facts were already withdrawn (the safe side)"
        );
        assert!(readable_facts(graph.as_ref()).unwrap().is_empty(), "{name}");
        w.sql().execute("DELETE FROM approvals", []).unwrap();
        gate.decide(RUN, STAGE, &reject, 5).unwrap();
        assert_eq!(
            gate.engine().status(RUN, STAGE).unwrap().status,
            StageStatus::Pending,
            "{name}"
        );
        let n = |t: &str| {
            w.sql()
                .query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap()
        };
        assert_eq!((n("approvals"), n("audit_log")), (1, 1), "{name}");
    });
}

#[test]
fn an_approve_and_a_reject_at_the_same_moment_never_leave_an_approved_stage_with_rejected_facts() {
    for round in 0..25 {
        let w = World {
            dir: tempfile::tempdir().unwrap(),
            graph_file: "graph.sqlite",
            make: sqlite,
        };
        let (gate, graph) = w.open(None);
        let gate = Arc::new(gate);
        awaiting(&gate);
        let (g1, g2) = (gate.clone(), gate.clone());
        let approve = std::thread::spawn(move || g1.decide(RUN, STAGE, &alex(), 4).is_ok());
        let reject = std::thread::spawn(move || {
            g2.decide(RUN, STAGE, &Decision::reject("Sam Lee", Role::Sre, None), 4)
                .is_ok()
        });
        let (approved_ok, rejected_ok) = (approve.join().unwrap(), reject.join().unwrap());
        assert!(
            approved_ok ^ rejected_ok,
            "round {round}: exactly one decision wins"
        );
        let status = gate.engine().status(RUN, STAGE).unwrap().status;
        match status {
            StageStatus::Approved => assert_eq!(
                (
                    count(&graph, Status::Approved),
                    count(&graph, Status::Rejected)
                ),
                (3, 0),
                "round {round}"
            ),
            StageStatus::Pending => assert_eq!(
                (
                    count(&graph, Status::Rejected),
                    count(&graph, Status::Approved)
                ),
                (3, 0),
                "round {round}"
            ),
            other => panic!("round {round}: stage ended {other:?}"),
        }
        let n: i64 = w
            .sql()
            .query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "round {round}: one decision, one audit entry");
    }
}
