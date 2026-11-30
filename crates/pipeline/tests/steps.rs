//! S13.2: the design steps' gates. What blocks each gate, whether it is passed, and approving a step:
//! one approval per stage of the step that is awaiting approval, by the named person (R4). Gates 3 and 4
//! are judged from records: baselines for the approved SLIs, and agreed SLOs.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use graph::conformance::svc;
use graph::{Batch, FactKey, GraphStore, NodeKind, NodeRecord};
use pipeline::gate::{Decision, Gate, Role};
use pipeline::stage::StageEngine;
use pipeline::steps::{BlockerCode, StepError, StepId, approve_step, step_gates};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use rusqlite::Connection;
use sre_core::{Id, Stage, Status};
use tempfile::TempDir;

const RUN: &str = "run1";

struct World {
    dir: TempDir,
    gate: Gate,
    graph: Arc<dyn GraphStore>,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let conn = open_with(
        &StoreFiles {
            db: &dir.path().join("w.db"),
            graph: None,
            backup_dir: &dir.path().join("b"),
        },
        MIGRATIONS,
        "x",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO projects (id, name, created_at) VALUES ('p1', 'demo', 1)",
        [],
    )
    .unwrap();
    let graph: Arc<dyn GraphStore> =
        Arc::new(graph::sqlite::SqliteGraph::open(&dir.path().join("g.sqlite")).unwrap());
    let engine = Arc::new(StageEngine::new(conn, graph.clone()));
    engine.create_run(RUN, "p1", "journey:p1", 1).unwrap();
    World {
        dir,
        gate: Gate::new(engine),
        graph,
    }
}

impl World {
    fn sql(&self) -> Connection {
        Connection::open(self.dir.path().join("w.db")).unwrap()
    }
    fn engine(&self) -> &StageEngine {
        self.gate.engine()
    }
    /// Run a stage to `awaiting_approval` with the given facts, all checked (verified).
    fn run(&self, stage: Stage, mut nodes: Vec<NodeRecord>) {
        let e = self.engine();
        // Each fact carries the stage that wrote it.
        for n in &mut nodes {
            n.body["envelope"]["stage"] = serde_json::to_value(stage).unwrap();
        }
        e.start(RUN, stage, 2).unwrap();
        let ids: Vec<Id> = nodes.iter().map(|n| n.id.clone()).collect();
        e.complete(
            RUN,
            stage,
            &Batch {
                nodes,
                edges: vec![],
            },
            3,
        )
        .unwrap();
        for id in ids {
            self.graph
                .set_status(&FactKey::Node(id), Status::Verified)
                .unwrap();
        }
    }
    fn approve(&self, stage: Stage) {
        self.gate
            .decide(
                RUN,
                stage,
                &Decision::approve("Alex Rivera", Role::Sre, None),
                4,
            )
            .unwrap();
    }
    fn gate_of(&self, step: StepId) -> pipeline::steps::StepGate {
        step_gates(self.engine(), RUN)
            .unwrap()
            .into_iter()
            .find(|g| g.step == step)
            .unwrap()
    }
}

fn node(kind: NodeKind, id: &str) -> NodeRecord {
    let mut n = svc(id
        .trim_start_matches(|c: char| c != ':')
        .trim_start_matches(':'));
    n.kind = kind;
    n.id = Id::new(id).unwrap();
    n
}

#[test]
fn the_five_gated_steps_in_order_with_their_gates() {
    let w = world();
    let gates = step_gates(w.engine(), RUN).unwrap();
    let shape: Vec<(StepId, Option<u8>, Vec<Stage>)> = gates
        .iter()
        .map(|g| (g.step, g.gate, g.stages.clone()))
        .collect();
    assert_eq!(
        shape,
        vec![
            (StepId::Journey, None, vec![Stage::Journey]),
            (
                StepId::Topology,
                Some(1),
                vec![Stage::Topology, Stage::Code, Stage::ServiceView]
            ),
            (StepId::Fmea, Some(2), vec![Stage::Fmea]),
            (StepId::Sli, Some(3), vec![Stage::Sli, Stage::Baseline]),
            (StepId::Slo, Some(4), vec![Stage::Slo]),
        ]
    );
}

#[test]
fn nothing_to_approve_says_why() {
    let w = world();
    let j = w.gate_of(StepId::Journey);
    assert!(!j.passed && !j.approvable && j.awaiting.is_empty());
    assert_eq!(j.blockers[0].code, BlockerCode::StageNotRun);
    assert_eq!(j.blockers[0].message, "The journey stage has not run yet.");
    // A later step is also held by the gate before it.
    let t = w.gate_of(StepId::Topology);
    assert!(
        t.blockers
            .iter()
            .any(|b| b.code == BlockerCode::PreviousGate
                && b.message == "The journey must be approved first.")
    );
}

#[test]
fn a_proposed_fact_a_person_can_clear_blocks_the_gate_and_says_how_many() {
    let w = world();
    w.run(Stage::Journey, vec![]);
    w.approve(Stage::Journey);
    w.run(
        Stage::Topology,
        vec![
            node(NodeKind::Rule, "rule:a"),
            node(NodeKind::Rule, "rule:b"),
            node(NodeKind::Service, "service:c"),
        ],
    );
    // One rule is still only proposed: the validator did not confirm it, and a person can edit or
    // reject a rule on screen (owner decision, 30 Nov 2026: only clearable facts block).
    w.graph
        .set_status(&FactKey::Node(Id::new("rule:b").unwrap()), Status::Proposed)
        .unwrap();
    let t = w.gate_of(StepId::Topology);
    assert_eq!(t.awaiting, vec![Stage::Topology]);
    assert!(!t.approvable);
    assert_eq!(t.blockers.len(), 1, "{:?}", t.blockers);
    assert_eq!(t.blockers[0].code, BlockerCode::ProposedFacts);
    assert_eq!(t.blockers[0].count, Some(1));
    assert_eq!(
        t.blockers[0].message,
        "1 rule is still proposed: edit or reject it first."
    );
    let err = approve_step(
        &w.gate,
        RUN,
        StepId::Topology,
        &Decision::approve("Alex", Role::Sre, None),
        5,
    )
    .unwrap_err();
    assert!(
        matches!(err, StepError::Blocked(ref m) if m.contains("1 rule is still proposed")),
        "{err:?}"
    );
    assert_eq!(
        w.engine().status(RUN, Stage::Topology).unwrap().status,
        pipeline::stage::StageStatus::AwaitingApproval
    );
}

#[test]
fn a_proposed_fact_nobody_can_clear_on_screen_is_a_warning_not_a_blocker() {
    let w = world();
    // Journey steps stay proposed until the journey is approved (S1.2): no screen verifies them.
    w.engine().start(RUN, Stage::Journey, 2).unwrap();
    let mut step = node(NodeKind::Step, "step:p1:1");
    step.body["envelope"]["stage"] = serde_json::to_value(Stage::Journey).unwrap();
    w.engine()
        .complete(
            RUN,
            Stage::Journey,
            &Batch {
                nodes: vec![step.clone(), {
                    let mut s2 = node(NodeKind::Step, "step:p1:2");
                    s2.body["envelope"]["stage"] = serde_json::to_value(Stage::Journey).unwrap();
                    s2
                }],
                edges: vec![],
            },
            3,
        )
        .unwrap();
    let j = w.gate_of(StepId::Journey);
    assert!(j.approvable && j.blockers.is_empty(), "{:?}", j.blockers);
    assert_eq!(j.warnings.len(), 1);
    assert_eq!(j.warnings[0].code, BlockerCode::UncheckedFacts);
    assert_eq!(
        j.warnings[0].message,
        "2 journey steps are proposed and not checked; approving accepts them as they stand."
    );
    let after = approve_step(
        &w.gate,
        RUN,
        StepId::Journey,
        &Decision::approve("Alex", Role::Sre, None),
        5,
    )
    .unwrap();
    assert!(after.passed && after.warnings.is_empty());
    assert_eq!(
        w.graph
            .get_node(&Id::new("step:p1:1").unwrap())
            .unwrap()
            .unwrap()
            .status,
        Status::Approved
    );
}

#[test]
fn approving_a_step_writes_one_approval_per_waiting_stage_by_the_named_person() {
    let w = world();
    w.run(Stage::Journey, vec![]);
    w.approve(Stage::Journey);
    w.run(Stage::Topology, vec![node(NodeKind::Service, "service:a")]);
    let decision = Decision::approve("Sam Lee", Role::Development, Some("Looks right.".into()));
    let after = approve_step(&w.gate, RUN, StepId::Topology, &decision, 5).unwrap();
    // The topology stage is approved; code and service view have not run, so the gate is not passed.
    assert_eq!(after.awaiting, Vec::<Stage>::new());
    assert!(!after.passed);
    assert_eq!(after.remaining, vec![Stage::Code, Stage::ServiceView]);
    let rows: Vec<(String, String, String, Option<String>)> = {
        let sql = w.sql();
        let mut st = sql
            .prepare("SELECT r.stage, a.approver_name, a.approver_role, a.comment FROM approvals a \
                 JOIN stage_runs r ON r.id = a.stage_run_id WHERE r.stage <> 'journey' ORDER BY a.decided_at")
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        rows,
        vec![(
            "topology".into(),
            "Sam Lee".into(),
            "development".into(),
            Some("Looks right.".into())
        )]
    );
    // Then the code stage and the service view, each through the same gate: three records in all.
    w.run(
        Stage::Code,
        vec![node(NodeKind::Component, "component:a.handler")],
    );
    approve_step(&w.gate, RUN, StepId::Topology, &decision, 6).unwrap();
    w.run(Stage::ServiceView, vec![]);
    let done = approve_step(&w.gate, RUN, StepId::Topology, &decision, 7).unwrap();
    assert!(done.passed && done.blockers.is_empty());
    let n: i64 = w
        .sql()
        .query_row(
            "SELECT COUNT(*) FROM approvals a JOIN stage_runs r ON r.id = a.stage_run_id \
             WHERE r.stage IN ('topology','code','service_view') AND a.approver_name = 'Sam Lee' AND a.decision = 'approved'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 3);
}

#[test]
fn a_gate_cannot_be_approved_before_the_previous_gate() {
    let w = world();
    w.run(Stage::Journey, vec![]);
    // The journey is waiting, not approved: approving the topology step is refused with a reason.
    let err = approve_step(
        &w.gate,
        RUN,
        StepId::Topology,
        &Decision::approve("Alex", Role::Sre, None),
        5,
    )
    .unwrap_err();
    match err {
        StepError::PreviousGate(m) => assert_eq!(m, "The journey must be approved first."),
        other => panic!("{other:?}"),
    }
}

#[test]
fn gate_3_needs_a_finished_baseline_for_every_approved_sli_and_gate_4_an_agreed_slo() {
    let w = world();
    for stage in [
        Stage::Journey,
        Stage::Topology,
        Stage::Code,
        Stage::ServiceView,
        Stage::Fmea,
    ] {
        w.run(stage, vec![]);
        w.approve(stage);
    }
    let sli = |id: &str| node(NodeKind::Sli, id);
    w.run(Stage::Sli, vec![sli("sli:a"), sli("sli:b")]);
    let g3 = w.gate_of(StepId::Sli);
    assert!(g3.approvable, "{:?}", g3.blockers);
    approve_step(
        &w.gate,
        RUN,
        StepId::Sli,
        &Decision::approve("Alex", Role::Sre, None),
        5,
    )
    .unwrap();

    let g3 = w.gate_of(StepId::Sli);
    assert!(!g3.passed && !g3.approvable);
    assert_eq!(g3.blockers[0].code, BlockerCode::NoBaseline);
    assert_eq!(
        g3.blockers[0].message,
        "2 approved SLIs have no finished baseline."
    );
    let sql = w.sql();
    for (id, sli_id, status) in [("s1", "sli:a", "done"), ("s2", "sli:b", "failed")] {
        sql.execute(
            "INSERT INTO simulations (id, project_id, sli_id, config_json, status, started_at) VALUES (?1, 'p1', ?2, '{}', ?3, 1)",
            [id, sli_id, status],
        )
        .unwrap();
    }
    assert_eq!(
        w.gate_of(StepId::Sli).blockers[0].message,
        "1 approved SLI has no finished baseline."
    );
    sql.execute(
        "INSERT INTO simulations (id, project_id, sli_id, config_json, status, started_at) VALUES ('s3', 'p1', 'sli:b', '{}', 'done', 2)",
        [],
    )
    .unwrap();
    let g3 = w.gate_of(StepId::Sli);
    assert!(g3.passed && g3.blockers.is_empty(), "{:?}", g3.blockers);

    let g4 = w.gate_of(StepId::Slo);
    assert!(!g4.passed && !g4.approvable && g4.awaiting.is_empty());
    assert_eq!(g4.blockers[0].code, BlockerCode::NoSlo);
    assert_eq!(
        g4.blockers[0].message,
        "2 approved SLIs have no agreed SLO."
    );
    for (slo, sli_id) in [("slo:a", "sli:a"), ("slo:b", "sli:b")] {
        sql.execute(
            "INSERT INTO slo_records (project_id, slo_id, sli_id, origin, created_at) VALUES ('p1', ?1, ?2, 'synthetic', 1)",
            [slo, sli_id],
        )
        .unwrap();
        sql.execute(
            "INSERT INTO slo_approvals (project_id, slo_id, position, name, role, approved_at) VALUES ('p1', ?1, 0, 'Alex', 'sre', 1)",
            [slo],
        )
        .unwrap();
    }
    assert!(w.gate_of(StepId::Slo).passed);
    // Nothing to click for gate 4: the agreement is made on the SLO screen.
    let err = approve_step(
        &w.gate,
        RUN,
        StepId::Slo,
        &Decision::approve("Alex", Role::Sre, None),
        9,
    )
    .unwrap_err();
    assert!(matches!(err, StepError::NothingToApprove(_)), "{err:?}");
}

#[test]
fn a_proposed_sli_blocks_gate_3() {
    let w = world();
    for stage in [
        Stage::Journey,
        Stage::Topology,
        Stage::Code,
        Stage::ServiceView,
        Stage::Fmea,
    ] {
        w.run(stage, vec![]);
        w.approve(stage);
    }
    w.run(Stage::Sli, vec![node(NodeKind::Sli, "sli:a")]);
    w.graph
        .set_status(&FactKey::Node(Id::new("sli:a").unwrap()), Status::Proposed)
        .unwrap();
    let g3 = w.gate_of(StepId::Sli);
    assert!(!g3.approvable);
    assert_eq!(g3.blockers[0].code, BlockerCode::ProposedFacts);
    assert_eq!(
        g3.blockers[0].message,
        "1 SLI is still proposed: edit or reject it first."
    );
}
