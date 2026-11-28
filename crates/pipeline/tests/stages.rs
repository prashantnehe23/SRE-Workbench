//! S2.1: the stage state machine. Stages can stop and resume, and a failure or a crash never
//! leaves partial output. Every case runs against both graph backends.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::Arc;

use graph::conformance::{edge, svc};
use graph::{Batch, EdgeKind, FactKey, GraphError, GraphStore, NodeRecord, StoredFact};
use pipeline::stage::{CrashPoint, Event, StageEngine, StageError, StageStatus, next_status};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use sre_core::{Stage, Status};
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

/// Files for one test, reopenable to simulate a restart after a crash.
struct World {
    dir: TempDir,
    graph_file: &'static str,
    make: MakeGraph,
}

impl World {
    fn open(
        &self,
        hook: Option<Arc<dyn Fn(CrashPoint) -> bool + Send + Sync>>,
    ) -> (StageEngine, Arc<dyn GraphStore>) {
        let db = self.dir.path().join("workbench.db");
        let backup = self.dir.path().join("backups");
        let files = StoreFiles {
            db: &db,
            graph: None,
            backup_dir: &backup,
        };
        let conn = open_with(&files, MIGRATIONS, "20261128T000000Z").unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO projects (id, name, created_at) VALUES ('p1', 'demo', 1)",
            [],
        )
        .unwrap();
        let graph = (self.make)(&self.dir.path().join(self.graph_file));
        let engine = StageEngine::new(conn, graph.clone());
        let engine = match hook {
            Some(h) => engine.with_crash_hook(h),
            None => engine,
        };
        (engine, graph)
    }
}

fn each_backend(test: impl Fn(&str, &World)) {
    for (name, file, make) in BACKENDS {
        let world = World {
            dir: tempfile::tempdir().unwrap(),
            graph_file: file,
            make,
        };
        test(name, &world);
    }
}

/// Two services and a call between them, all `proposed` and from the topology stage.
fn output() -> Batch {
    let (a, b) = (svc("a"), svc("b"));
    let e = edge(EdgeKind::Calls, &a, &b);
    Batch {
        nodes: vec![a, b],
        edges: vec![e],
    }
}

fn count(graph: &Arc<dyn GraphStore>, status: Status) -> usize {
    graph.list_by_status(status).unwrap().len()
}

fn new_run(engine: &StageEngine) {
    engine.create_run(RUN, "p1", "journey:checkout", 1).unwrap();
}

// ---- the transition table

#[test]
fn only_the_six_documented_transitions_are_legal() {
    use Event::*;
    use StageStatus::*;
    let legal = [
        (Pending, Start, Running),
        (Running, Complete, AwaitingApproval),
        (Running, Fail, Failed),
        (AwaitingApproval, Approve, Approved),
        (AwaitingApproval, Reject, Pending),
        (Failed, Start, Running),
    ];
    let states = [Pending, Running, AwaitingApproval, Approved, Failed];
    let events = [Start, Complete, Fail, Approve, Reject];
    let mut seen = 0;
    for from in states {
        for event in events {
            match legal.iter().find(|(f, e, _)| *f == from && *e == event) {
                Some((_, _, to)) => {
                    assert_eq!(
                        next_status(from, event).unwrap(),
                        *to,
                        "{from:?} + {event:?}"
                    );
                    seen += 1;
                }
                None => assert!(
                    matches!(
                        next_status(from, event),
                        Err(StageError::IllegalTransition { .. })
                    ),
                    "{from:?} + {event:?} should be illegal"
                ),
            }
        }
    }
    assert_eq!(seen, 6);
}

// ---- the engine

#[test]
fn a_new_run_has_the_nine_stages_pending_in_order() {
    each_backend(|name, w| {
        let (engine, _g) = w.open(None);
        new_run(&engine);
        let all = engine.stages(RUN).unwrap();
        let order: Vec<Stage> = all.iter().map(|s| s.stage).collect();
        assert_eq!(
            order,
            [
                Stage::Journey,
                Stage::Topology,
                Stage::Code,
                Stage::ServiceView,
                Stage::Fmea,
                Stage::Sli,
                Stage::Baseline,
                Stage::Slo,
                Stage::Dashboard
            ],
            "{name}"
        );
        assert!(
            all.iter()
                .all(|s| s.status == StageStatus::Pending && s.failure_reason.is_none()),
            "{name}"
        );
    });
}

#[test]
fn a_stage_goes_through_start_complete_approve_and_writes_its_facts_as_proposed() {
    each_backend(|name, w| {
        let (engine, graph) = w.open(None);
        new_run(&engine);
        engine.start(RUN, STAGE, 2).unwrap();
        assert_eq!(
            engine.status(RUN, STAGE).unwrap().status,
            StageStatus::Running,
            "{name}"
        );
        assert_eq!(
            count(&graph, Status::Proposed),
            0,
            "{name}: nothing is written before the stage completes"
        );
        engine.complete(RUN, STAGE, &output(), 3).unwrap();
        assert_eq!(
            engine.status(RUN, STAGE).unwrap().status,
            StageStatus::AwaitingApproval,
            "{name}"
        );
        assert_eq!(
            count(&graph, Status::Proposed),
            3,
            "{name}: two nodes and an edge, all proposed (R2)"
        );
        engine.approve(RUN, STAGE, 4).unwrap();
        assert_eq!(
            engine.status(RUN, STAGE).unwrap().status,
            StageStatus::Approved,
            "{name}"
        );
    });
}

#[test]
fn illegal_transitions_are_rejected_and_change_nothing() {
    each_backend(|name, w| {
        let (engine, graph) = w.open(None);
        new_run(&engine);
        let illegal =
            |r: Result<(), StageError>| matches!(r, Err(StageError::IllegalTransition { .. }));
        assert!(
            illegal(engine.complete(RUN, STAGE, &output(), 2)),
            "{name}: complete before start"
        );
        assert_eq!(
            count(&graph, Status::Proposed),
            0,
            "{name}: a refused transition must not write any fact"
        );
        assert!(
            illegal(engine.approve(RUN, STAGE, 2)),
            "{name}: approve before start"
        );
        assert!(
            illegal(engine.fail(RUN, STAGE, "x", 2)),
            "{name}: fail before start"
        );
        assert!(
            illegal(engine.reject(RUN, STAGE, 2)),
            "{name}: reject before start"
        );
        engine.start(RUN, STAGE, 3).unwrap();
        assert!(illegal(engine.start(RUN, STAGE, 4)), "{name}: start twice");
        assert!(
            illegal(engine.approve(RUN, STAGE, 4)),
            "{name}: approve while running"
        );
        engine.complete(RUN, STAGE, &output(), 5).unwrap();
        assert!(
            illegal(engine.complete(RUN, STAGE, &output(), 6)),
            "{name}: complete twice"
        );
        engine.approve(RUN, STAGE, 7).unwrap();
        assert!(
            illegal(engine.reject(RUN, STAGE, 8)),
            "{name}: reject after approval"
        );
        assert!(
            illegal(engine.start(RUN, STAGE, 8)),
            "{name}: restart after approval"
        );
        assert_eq!(
            engine.status(RUN, STAGE).unwrap().status,
            StageStatus::Approved,
            "{name}: state unchanged by the refusals"
        );
        assert_eq!(count(&graph, Status::Proposed), 3, "{name}");
    });
}

#[test]
fn an_unknown_run_or_stage_is_an_error_not_a_panic() {
    each_backend(|name, w| {
        let (engine, _g) = w.open(None);
        assert!(
            matches!(
                engine.status("nope", STAGE),
                Err(StageError::NotFound { .. })
            ),
            "{name}"
        );
        assert!(
            matches!(
                engine.start("nope", STAGE, 1),
                Err(StageError::NotFound { .. })
            ),
            "{name}"
        );
    });
}

#[test]
fn a_failed_stage_records_why_and_can_be_resumed() {
    each_backend(|name, w| {
        let (engine, graph) = w.open(None);
        new_run(&engine);
        engine.start(RUN, STAGE, 2).unwrap();
        engine.fail(RUN, STAGE, "cost_cap", 3).unwrap();
        let s = engine.status(RUN, STAGE).unwrap();
        assert_eq!(
            (s.status, s.failure_reason.as_deref()),
            (StageStatus::Failed, Some("cost_cap")),
            "{name}"
        );
        engine.start(RUN, STAGE, 4).unwrap(); // resume
        let s = engine.status(RUN, STAGE).unwrap();
        assert_eq!(
            (s.status, s.failure_reason),
            (StageStatus::Running, None),
            "{name}: the old reason is cleared"
        );
        engine.complete(RUN, STAGE, &output(), 5).unwrap();
        assert_eq!(count(&graph, Status::Proposed), 3, "{name}");
    });
}

// ---- no partial output

/// A graph store that refuses every write, as a full disk or a dead backend would.
struct Broken(Arc<dyn GraphStore>);

impl GraphStore for Broken {
    fn upsert_batch(&self, _: &Batch) -> Result<(), GraphError> {
        Err(GraphError::backend("write", "disk full"))
    }
    fn get_node(&self, id: &sre_core::Id) -> Result<Option<NodeRecord>, GraphError> {
        self.0.get_node(id)
    }
    fn get_edge(&self, key: &graph::EdgeKey) -> Result<Option<graph::EdgeRecord>, GraphError> {
        self.0.get_edge(key)
    }
    fn neighbours(
        &self,
        id: &sre_core::Id,
        d: graph::Direction,
        k: Option<EdgeKind>,
    ) -> Result<Vec<graph::Neighbour>, GraphError> {
        self.0.neighbours(id, d, k)
    }
    fn path(
        &self,
        a: &sre_core::Id,
        b: &sre_core::Id,
        n: usize,
    ) -> Result<Option<Vec<sre_core::Id>>, GraphError> {
        self.0.path(a, b, n)
    }
    fn set_status(&self, k: &FactKey, s: Status) -> Result<(), GraphError> {
        self.0.set_status(k, s)
    }
    fn list_by_status(&self, s: Status) -> Result<Vec<StoredFact>, GraphError> {
        self.0.list_by_status(s)
    }
}

#[test]
fn a_failed_graph_write_fails_the_stage_and_leaves_nothing_behind() {
    each_backend(|name, w| {
        let (_unused, graph) = w.open(None);
        drop(_unused);
        let db = w.dir.path().join("workbench.db");
        let backup = w.dir.path().join("backups");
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
        let engine = StageEngine::new(conn, Arc::new(Broken(graph.clone())));
        new_run(&engine);
        engine.start(RUN, STAGE, 2).unwrap();
        let err = engine.complete(RUN, STAGE, &output(), 3).unwrap_err();
        assert!(matches!(err, StageError::Graph(_)), "{name}: {err}");
        let s = engine.status(RUN, STAGE).unwrap();
        assert_eq!(s.status, StageStatus::Failed, "{name}");
        assert!(s.failure_reason.unwrap().contains("graph"), "{name}");
        assert_eq!(count(&graph, Status::Proposed), 0, "{name}");
    });
}

#[test]
fn a_batch_the_graph_rejects_is_all_or_nothing() {
    each_backend(|name, w| {
        let (engine, graph) = w.open(None);
        new_run(&engine);
        engine.start(RUN, STAGE, 2).unwrap();
        // The edge points at a node that is not in the batch: the whole write must fail.
        let (a, ghost) = (svc("a"), svc("ghost"));
        let bad = Batch {
            nodes: vec![a.clone()],
            edges: vec![edge(EdgeKind::Calls, &a, &ghost)],
        };
        assert!(engine.complete(RUN, STAGE, &bad, 3).is_err(), "{name}");
        assert_eq!(
            engine.status(RUN, STAGE).unwrap().status,
            StageStatus::Failed,
            "{name}"
        );
        assert_eq!(
            graph.get_node(&a.id).unwrap(),
            None,
            "{name}: the good node must not be kept"
        );
    });
}

#[test]
fn output_that_is_not_proposed_or_belongs_to_another_stage_is_refused_before_anything_is_written() {
    each_backend(|name, w| {
        let (engine, graph) = w.open(None);
        new_run(&engine);
        // R2: a stage may not write a fact as verified.
        engine.start(RUN, STAGE, 2).unwrap();
        let mut verified = svc("a");
        verified.status = Status::Verified;
        verified.body["envelope"]["status"] = "verified".into();
        let err = engine
            .complete(
                RUN,
                STAGE,
                &Batch {
                    nodes: vec![verified],
                    edges: vec![],
                },
                3,
            )
            .unwrap_err();
        assert!(matches!(err, StageError::BadOutput { .. }), "{name}: {err}");
        let s = engine.status(RUN, STAGE).unwrap();
        assert_eq!(s.status, StageStatus::Failed, "{name}");
        assert!(
            s.failure_reason.unwrap().starts_with("invalid_output"),
            "{name}"
        );
        // A fact stamped with a different stage.
        engine.start(RUN, STAGE, 4).unwrap();
        let mut other = svc("b");
        other.body["envelope"]["stage"] = "code".into();
        let err = engine
            .complete(
                RUN,
                STAGE,
                &Batch {
                    nodes: vec![other],
                    edges: vec![],
                },
                5,
            )
            .unwrap_err();
        assert!(matches!(err, StageError::BadOutput { .. }), "{name}: {err}");
        assert_eq!(
            count(&graph, Status::Proposed) + count(&graph, Status::Verified),
            0,
            "{name}"
        );
    });
}

// ---- a crash mid-stage

fn crash_at(point: CrashPoint) -> Option<Arc<dyn Fn(CrashPoint) -> bool + Send + Sync>> {
    Some(Arc::new(move |p| p == point))
}

fn crash_and_recover(point: CrashPoint, facts_were_written: bool) {
    each_backend(|name, w| {
        {
            let (engine, graph) = w.open(crash_at(point));
            new_run(&engine);
            engine.start(RUN, STAGE, 2).unwrap();
            let err = engine.complete(RUN, STAGE, &output(), 3).unwrap_err();
            assert!(matches!(err, StageError::Crashed(_)), "{name}: {err}");
            assert_eq!(
                count(&graph, Status::Proposed) > 0,
                facts_were_written,
                "{name}: where the crash happened"
            );
        } // the process dies here: every handle is dropped

        let (engine, graph) = w.open(None);
        assert_eq!(
            engine.status(RUN, STAGE).unwrap().status,
            StageStatus::Running,
            "{name}: the stage was caught mid-run"
        );
        let recovered = engine.recover(10).unwrap();
        assert_eq!(recovered.len(), 1, "{name}");
        let s = engine.status(RUN, STAGE).unwrap();
        assert_eq!(
            (s.status, s.failure_reason.as_deref()),
            (StageStatus::Failed, Some("interrupted")),
            "{name}"
        );
        // Never partial output: whatever was written is no longer proposed, so nothing downstream sees it.
        assert_eq!(count(&graph, Status::Proposed), 0, "{name}");
        assert_eq!(
            count(&graph, Status::Rejected),
            if facts_were_written { 3 } else { 0 },
            "{name}"
        );
        // A second recovery finds nothing to do.
        assert!(engine.recover(11).unwrap().is_empty(), "{name}");
        // And the stage can be run again from where it stopped.
        engine.start(RUN, STAGE, 12).unwrap();
        engine.complete(RUN, STAGE, &output(), 13).unwrap();
        assert_eq!(
            count(&graph, Status::Proposed),
            3,
            "{name}: one copy of each fact"
        );
        assert_eq!(count(&graph, Status::Rejected), 0, "{name}");
    });
}

#[test]
fn a_crash_after_the_facts_are_written_but_before_the_stage_is_marked_leaves_no_partial_output() {
    crash_and_recover(CrashPoint::AfterGraphWrite, true);
}

#[test]
fn a_crash_before_any_fact_is_written_leaves_the_stage_failed_and_the_graph_empty() {
    crash_and_recover(CrashPoint::BeforeGraphWrite, false);
}

#[test]
fn recovery_leaves_stages_that_were_not_mid_run_alone() {
    each_backend(|name, w| {
        {
            let (engine, _graph) = w.open(None);
            new_run(&engine);
            engine.start(RUN, STAGE, 2).unwrap();
            engine.complete(RUN, STAGE, &output(), 3).unwrap(); // awaiting approval, and then a clean restart
        }
        let (engine, graph) = w.open(None);
        assert!(
            engine.recover(10).unwrap().is_empty(),
            "{name}: nothing was mid-run"
        );
        assert_eq!(
            engine.status(RUN, STAGE).unwrap().status,
            StageStatus::AwaitingApproval,
            "{name}"
        );
        assert_eq!(
            engine.status(RUN, Stage::Code).unwrap().status,
            StageStatus::Pending,
            "{name}"
        );
        assert_eq!(
            count(&graph, Status::Proposed),
            3,
            "{name}: the finished stage's facts are untouched"
        );
    });
}

// ---- idempotence (R18) and rejection

#[test]
fn running_a_stage_again_creates_no_duplicate_facts() {
    each_backend(|name, w| {
        let (engine, graph) = w.open(None);
        new_run(&engine);
        engine.start(RUN, STAGE, 2).unwrap();
        engine.complete(RUN, STAGE, &output(), 3).unwrap();
        // Rejected and re-run.
        engine.reject(RUN, STAGE, 4).unwrap();
        engine.start(RUN, STAGE, 5).unwrap();
        engine.complete(RUN, STAGE, &output(), 6).unwrap();
        // Failed and resumed.
        engine.reject(RUN, STAGE, 7).unwrap();
        engine.start(RUN, STAGE, 8).unwrap();
        engine.fail(RUN, STAGE, "timeout", 9).unwrap();
        engine.start(RUN, STAGE, 10).unwrap();
        engine.complete(RUN, STAGE, &output(), 11).unwrap();
        let total: usize = [
            Status::Proposed,
            Status::Rejected,
            Status::Verified,
            Status::Approved,
        ]
        .iter()
        .map(|s| count(&graph, *s))
        .sum();
        assert_eq!(
            total, 3,
            "{name}: three facts however many times the stage ran"
        );
        assert_eq!(
            count(&graph, Status::Proposed),
            3,
            "{name}: and they are live again"
        );
    });
}

#[test]
fn rejecting_a_stage_returns_it_to_pending_and_marks_its_facts_rejected() {
    each_backend(|name, w| {
        let (engine, graph) = w.open(None);
        new_run(&engine);
        engine.start(RUN, STAGE, 2).unwrap();
        engine.complete(RUN, STAGE, &output(), 3).unwrap();
        engine.reject(RUN, STAGE, 4).unwrap();
        let s = engine.status(RUN, STAGE).unwrap();
        assert_eq!(
            (s.status, s.failure_reason),
            (StageStatus::Pending, None),
            "{name}"
        );
        assert_eq!(count(&graph, Status::Rejected), 3, "{name}");
        assert_eq!(count(&graph, Status::Proposed), 0, "{name}");
        // The rejected facts keep their stage and body: they are marked, not deleted.
        let rejected = graph.list_by_status(Status::Rejected).unwrap();
        assert!(
            rejected.iter().any(
                |f| matches!(f, StoredFact::Node(n) if n.body["envelope"]["status"] == "rejected")
            ),
            "{name}"
        );
    });
}

#[test]
fn only_the_stage_that_is_rejected_loses_its_facts() {
    each_backend(|name, w| {
        let (engine, graph) = w.open(None);
        new_run(&engine);
        engine.start(RUN, Stage::Topology, 2).unwrap();
        engine.complete(RUN, Stage::Topology, &output(), 3).unwrap();
        // Another stage's facts, from the same run.
        engine.start(RUN, Stage::Code, 4).unwrap();
        let mut c = svc("c");
        c.body["envelope"]["stage"] = "code".into();
        engine
            .complete(
                RUN,
                Stage::Code,
                &Batch {
                    nodes: vec![c],
                    edges: vec![],
                },
                5,
            )
            .unwrap();
        engine.reject(RUN, Stage::Topology, 6).unwrap();
        assert_eq!(count(&graph, Status::Rejected), 3, "{name}");
        assert_eq!(
            count(&graph, Status::Proposed),
            1,
            "{name}: the code stage's fact is untouched"
        );
    });
}

// ---- failures that are not crashes

#[test]
fn a_database_failure_after_the_facts_are_written_does_not_leave_live_facts() {
    each_backend(|name, w| {
        let (engine, graph) = w.open(None);
        new_run(&engine);
        engine.start(RUN, STAGE, 2).unwrap();
        // Make the final state change fail, as a full disk or a locked database would.
        let other = rusqlite::Connection::open(w.dir.path().join("workbench.db")).unwrap();
        other
            .execute_batch(
                "CREATE TRIGGER refuse_completion BEFORE UPDATE ON stage_runs
                 WHEN NEW.status = 'awaiting_approval'
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
            .unwrap();
        let err = engine.complete(RUN, STAGE, &output(), 3).unwrap_err();
        assert!(matches!(err, StageError::Db { .. }), "{name}: {err}");
        let s = engine.status(RUN, STAGE).unwrap();
        assert_eq!(
            s.status,
            StageStatus::Failed,
            "{name}: the stage must not be left running"
        );
        assert!(
            s.failure_reason.unwrap().starts_with("db_write_failed"),
            "{name}"
        );
        assert_eq!(
            count(&graph, Status::Proposed),
            0,
            "{name}: facts written moments earlier must not stay live"
        );
        assert_eq!(count(&graph, Status::Rejected), 3, "{name}");
    });
}

/// A graph store whose `set_status` works a fixed number of times and then fails.
struct FailsAfter {
    inner: Arc<dyn GraphStore>,
    left: std::sync::atomic::AtomicUsize,
}

impl GraphStore for FailsAfter {
    fn upsert_batch(&self, b: &Batch) -> Result<(), GraphError> {
        self.inner.upsert_batch(b)
    }
    fn get_node(&self, id: &sre_core::Id) -> Result<Option<NodeRecord>, GraphError> {
        self.inner.get_node(id)
    }
    fn get_edge(&self, key: &graph::EdgeKey) -> Result<Option<graph::EdgeRecord>, GraphError> {
        self.inner.get_edge(key)
    }
    fn neighbours(
        &self,
        id: &sre_core::Id,
        d: graph::Direction,
        k: Option<EdgeKind>,
    ) -> Result<Vec<graph::Neighbour>, GraphError> {
        self.inner.neighbours(id, d, k)
    }
    fn path(
        &self,
        a: &sre_core::Id,
        b: &sre_core::Id,
        n: usize,
    ) -> Result<Option<Vec<sre_core::Id>>, GraphError> {
        self.inner.path(a, b, n)
    }
    fn set_status(&self, k: &FactKey, s: Status) -> Result<(), GraphError> {
        use std::sync::atomic::Ordering;
        if self
            .left
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_err()
        {
            return Err(GraphError::backend("set status", "interrupted"));
        }
        self.inner.set_status(k, s)
    }
    fn list_by_status(&self, s: Status) -> Result<Vec<StoredFact>, GraphError> {
        self.inner.list_by_status(s)
    }
}

#[test]
fn a_reject_that_stops_half_way_can_be_finished_by_rejecting_again() {
    each_backend(|name, w| {
        {
            let (_e, graph) = w.open(None);
            let db = w.dir.path().join("workbench.db");
            let backup = w.dir.path().join("backups");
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
            let flaky = Arc::new(FailsAfter {
                inner: graph.clone(),
                left: std::sync::atomic::AtomicUsize::new(1),
            });
            let engine = StageEngine::new(conn, flaky);
            new_run(&engine);
            engine.start(RUN, STAGE, 2).unwrap();
            engine.complete(RUN, STAGE, &output(), 3).unwrap();
            assert!(
                engine.reject(RUN, STAGE, 4).is_err(),
                "{name}: the second fact cannot be rejected"
            );
            assert_eq!(
                engine.status(RUN, STAGE).unwrap().status,
                StageStatus::AwaitingApproval,
                "{name}: the stage did not move"
            );
            assert_eq!(
                count(&graph, Status::Rejected),
                1,
                "{name}: one fact was rejected before it stopped"
            );
            assert_eq!(count(&graph, Status::Proposed), 2, "{name}");
        }
        let (engine, graph) = w.open(None);
        engine.reject(RUN, STAGE, 5).unwrap();
        assert_eq!(
            engine.status(RUN, STAGE).unwrap().status,
            StageStatus::Pending,
            "{name}"
        );
        assert_eq!(
            count(&graph, Status::Rejected),
            3,
            "{name}: rejecting again finishes the job"
        );
        assert_eq!(count(&graph, Status::Proposed), 0, "{name}");
    });
}

// ---- several projects in one database, each with its own graph

#[test]
fn recovery_only_touches_stages_of_the_engines_own_project() {
    for (name, file, make) in BACKENDS {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("workbench.db");
        let backup = dir.path().join("backups");
        let open_engine =
            |project: &str, hook: Option<CrashPoint>| -> (StageEngine, Arc<dyn GraphStore>) {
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
                    "INSERT OR IGNORE INTO projects (id, name, created_at) VALUES (?1, ?1, 1)",
                    [project],
                )
                .unwrap();
                let graph = make(&dir.path().join(format!("{project}-{file}")));
                let mut engine = StageEngine::new(conn, graph.clone()).with_project(project);
                if let Some(point) = hook {
                    engine = engine.with_crash_hook(Arc::new(move |p| p == point));
                }
                (engine, graph)
            };
        {
            // Project p2's process dies with its facts written.
            let (b, b_graph) = open_engine("p2", Some(CrashPoint::AfterGraphWrite));
            b.create_run("run-b", "p2", "journey:b", 1).unwrap();
            b.start("run-b", STAGE, 2).unwrap();
            assert!(b.complete("run-b", STAGE, &output(), 3).is_err());
            assert_eq!(count(&b_graph, Status::Proposed), 3, "{name}");
        }
        // Project p1's engine starts up first and recovers. It must leave p2 alone.
        let (a, _a_graph) = open_engine("p1", None);
        a.create_run("run-a", "p1", "journey:a", 1).unwrap();
        assert!(
            a.recover(10).unwrap().is_empty(),
            "{name}: p1 has nothing interrupted"
        );
        let (b, b_graph) = open_engine("p2", None);
        assert_eq!(
            b.status("run-b", STAGE).unwrap().status,
            StageStatus::Running,
            "{name}: p2's stage was not touched by p1's recovery"
        );
        // p2's own recovery then cleans up p2's graph.
        assert_eq!(b.recover(11).unwrap().len(), 1, "{name}");
        assert_eq!(count(&b_graph, Status::Proposed), 0, "{name}");
        assert_eq!(
            count(&b_graph, Status::Rejected),
            3,
            "{name}: the facts in p2's own graph were rejected"
        );
    }
}

#[test]
fn an_engine_refuses_runs_that_belong_to_another_project() {
    use pipeline::gate::{Decision, Gate, GateError, Role};
    for (name, file, make) in BACKENDS {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("workbench.db");
        let backup = dir.path().join("backups");
        let open_engine = |project: &str| -> (StageEngine, Arc<dyn GraphStore>) {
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
                "INSERT OR IGNORE INTO projects (id, name, created_at) VALUES (?1, ?1, 1)",
                [project],
            )
            .unwrap();
            let graph = make(&dir.path().join(format!("{project}-{file}")));
            (
                StageEngine::new(conn, graph.clone()).with_project(project),
                graph,
            )
        };
        let (a, a_graph) = open_engine("p1");
        let (b, b_graph) = open_engine("p2");
        a.create_run("run-a", "p1", "journey:a", 1).unwrap();
        b.create_run("run-b", "p2", "journey:b", 1).unwrap();
        // Both projects have a stage waiting for approval, with facts that share the same ids
        // (graph ids are not project-scoped).
        for (e, r) in [(&a, "run-a"), (&b, "run-b")] {
            e.start(r, STAGE, 2).unwrap();
            e.complete(r, STAGE, &output(), 3).unwrap();
        }
        let not_found = |r: Result<(), StageError>| matches!(r, Err(StageError::NotFound { .. }));
        // Project p1's engine can neither see nor change p2's run.
        assert!(
            matches!(a.status("run-b", STAGE), Err(StageError::NotFound { .. })),
            "{name}"
        );
        assert!(
            matches!(a.stages("run-b"), Err(StageError::NotFound { .. })),
            "{name}"
        );
        assert!(not_found(a.start("run-b", STAGE, 4)), "{name}: start");
        assert!(not_found(a.fail("run-b", STAGE, "x", 4)), "{name}: fail");
        assert!(not_found(a.approve("run-b", STAGE, 4)), "{name}: approve");
        assert!(not_found(a.reject("run-b", STAGE, 4)), "{name}: reject");
        assert!(
            not_found(a.complete("run-b", STAGE, &output(), 4)),
            "{name}: complete"
        );
        assert!(
            matches!(
                a.intent_keys("run-b", STAGE),
                Err(StageError::NotFound { .. })
            ),
            "{name}"
        );
        // Nor create runs for another project.
        assert!(
            a.create_run("run-x", "p2", "journey:x", 5).is_err(),
            "{name}: create_run for another project"
        );
        // The gate goes through the same engine.
        let gate = Gate::new(Arc::new(a));
        let err = gate
            .decide(
                "run-b",
                STAGE,
                &Decision::reject("Alex", Role::Sre, None),
                6,
            )
            .unwrap_err();
        assert!(
            matches!(err, GateError::Stage(StageError::NotFound { .. })),
            "{name}: {err}"
        );
        // Nothing of p2's changed, and p1's own facts (same ids) were not touched through p2's run.
        assert_eq!(
            b.status("run-b", STAGE).unwrap().status,
            StageStatus::AwaitingApproval,
            "{name}"
        );
        assert_eq!(count(&b_graph, Status::Proposed), 3, "{name}");
        assert_eq!(count(&a_graph, Status::Proposed), 3, "{name}");
        assert_eq!(
            count(&a_graph, Status::Rejected) + count(&b_graph, Status::Rejected),
            0,
            "{name}"
        );
    }
}

// ---- writing a stage's output in steps (S4.3)

fn extra() -> Batch {
    Batch {
        nodes: vec![svc("c")],
        edges: vec![],
    }
}

#[test]
fn a_running_stage_can_write_its_output_in_steps_and_all_of_it_is_covered() {
    each_backend(|name, w| {
        let (engine, graph) = w.open(None);
        new_run(&engine);
        engine.start(RUN, STAGE, 2).unwrap();
        engine.append(RUN, STAGE, &output(), 3).unwrap();
        // Still running; the first step's facts are in the graph, proposed.
        assert_eq!(
            engine.status(RUN, STAGE).unwrap().status,
            StageStatus::Running,
            "{name}"
        );
        assert_eq!(count(&graph, Status::Proposed), 3, "{name}");
        engine.complete(RUN, STAGE, &extra(), 4).unwrap();
        assert_eq!(
            engine.status(RUN, STAGE).unwrap().status,
            StageStatus::AwaitingApproval,
            "{name}"
        );
        // The intent holds every step, once.
        assert_eq!(engine.intent_keys(RUN, STAGE).unwrap().len(), 4, "{name}");
        engine.approve(RUN, STAGE, 5).unwrap();
        assert_eq!(
            count(&graph, Status::Approved),
            0,
            "approve_facts is the gate's job, not the engine's: {name}"
        );
    });
}

#[test]
fn rejecting_a_stage_that_wrote_in_steps_rejects_every_step() {
    each_backend(|name, w| {
        let (engine, graph) = w.open(None);
        new_run(&engine);
        engine.start(RUN, STAGE, 2).unwrap();
        engine.append(RUN, STAGE, &output(), 3).unwrap();
        engine.complete(RUN, STAGE, &extra(), 4).unwrap();
        engine.reject(RUN, STAGE, 5).unwrap();
        assert_eq!(count(&graph, Status::Rejected), 4, "{name}");
        assert_eq!(count(&graph, Status::Proposed), 0, "{name}");
    });
}

#[test]
fn only_a_running_stage_takes_more_output() {
    each_backend(|name, w| {
        let (engine, _graph) = w.open(None);
        new_run(&engine);
        // Pending.
        assert!(
            matches!(
                engine.append(RUN, STAGE, &output(), 2),
                Err(StageError::NotRunning {
                    status: StageStatus::Pending,
                    ..
                })
            ),
            "{name}"
        );
        engine.start(RUN, STAGE, 2).unwrap();
        engine.complete(RUN, STAGE, &output(), 3).unwrap();
        // Awaiting approval.
        assert!(
            matches!(
                engine.append(RUN, STAGE, &extra(), 4),
                Err(StageError::NotRunning {
                    status: StageStatus::AwaitingApproval,
                    ..
                })
            ),
            "{name}"
        );
    });
}

#[test]
fn output_that_breaks_the_rules_fails_the_stage_and_rejects_what_it_had_already_written() {
    each_backend(|name, w| {
        let (engine, graph) = w.open(None);
        new_run(&engine);
        engine.start(RUN, STAGE, 2).unwrap();
        engine.append(RUN, STAGE, &output(), 3).unwrap();
        // A fact another stage owns, in the second step.
        let mut bad = extra();
        bad.nodes[0].body["envelope"]["stage"] = serde_json::json!("code");
        let err = engine.append(RUN, STAGE, &bad, 4).unwrap_err();
        assert!(matches!(err, StageError::BadOutput { .. }), "{name}: {err}");
        let state = engine.status(RUN, STAGE).unwrap();
        assert_eq!(state.status, StageStatus::Failed, "{name}");
        assert!(
            state.failure_reason.unwrap().starts_with("invalid_output"),
            "{name}"
        );
        assert_eq!(
            count(&graph, Status::Proposed),
            0,
            "no partial output: {name}"
        );
        assert_eq!(count(&graph, Status::Rejected), 3, "{name}");
    });
}

#[test]
fn a_stage_that_fails_between_steps_leaves_no_live_facts_and_can_be_run_again() {
    each_backend(|name, w| {
        let (engine, graph) = w.open(None);
        new_run(&engine);
        engine.start(RUN, STAGE, 2).unwrap();
        engine.append(RUN, STAGE, &output(), 3).unwrap();
        engine.fail(RUN, STAGE, "cost_cap", 4).unwrap();
        assert_eq!(count(&graph, Status::Proposed), 0, "{name}");
        assert_eq!(count(&graph, Status::Rejected), 3, "{name}");
        // Resume: the same facts are written again (R18) and the stage can complete and be approved.
        engine.start(RUN, STAGE, 5).unwrap();
        engine.append(RUN, STAGE, &output(), 6).unwrap();
        engine.complete(RUN, STAGE, &extra(), 7).unwrap();
        assert_eq!(count(&graph, Status::Proposed), 4, "{name}");
        assert_eq!(count(&graph, Status::Rejected), 0, "{name}");
        assert_eq!(
            engine.intent_keys(RUN, STAGE).unwrap().len(),
            4,
            "the old intent does not linger: {name}"
        );
    });
}

#[test]
fn a_crash_after_an_appended_step_is_cleaned_up_on_restart() {
    each_backend(|name, w| {
        {
            let (engine, graph) = w.open(None);
            new_run(&engine);
            engine.start(RUN, STAGE, 2).unwrap();
            engine.append(RUN, STAGE, &output(), 3).unwrap();
            assert_eq!(count(&graph, Status::Proposed), 3, "{name}");
            // The process dies here: no complete, no fail.
        }
        let (engine, graph) = w.open(None);
        let recovered = engine.recover(10).unwrap();
        assert_eq!(recovered.len(), 1, "{name}");
        assert_eq!(
            engine.status(RUN, STAGE).unwrap().status,
            StageStatus::Failed,
            "{name}"
        );
        assert_eq!(count(&graph, Status::Proposed), 0, "{name}");
        assert_eq!(count(&graph, Status::Rejected), 3, "{name}");
    });
}
