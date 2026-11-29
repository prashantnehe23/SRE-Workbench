//! S1.2 (engine half): a stage may start only when the stage before it is approved (R4).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use graph::Batch;
use pipeline::stage::{ORDER, StageEngine, StageError};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use sre_core::Stage;
use tempfile::TempDir;

fn engine() -> (TempDir, StageEngine) {
    let dir = TempDir::new().unwrap();
    let conn = open_with(
        &StoreFiles {
            db: &dir.path().join("w.db"),
            graph: None,
            backup_dir: &dir.path().join("b"),
        },
        MIGRATIONS,
        "20261128T000000Z",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO projects (id, name, created_at) VALUES ('p1','demo',1)",
        [],
    )
    .unwrap();
    let graph = Arc::new(graph::sqlite::SqliteGraph::open(&dir.path().join("g.sqlite")).unwrap());
    let e = StageEngine::new(conn, graph);
    e.create_run("run1", "p1", "journey:p1", 1).unwrap();
    (dir, e)
}

#[test]
fn the_first_stage_may_always_start_and_no_other_may_until_the_one_before_is_approved() {
    let (_d, e) = engine();
    e.ensure_can_start("run1", Stage::Journey).unwrap();
    for stage in &ORDER[1..] {
        let err = e.ensure_can_start("run1", *stage).unwrap_err();
        assert!(
            matches!(err, StageError::Blocked { .. }),
            "{stage:?}: {err}"
        );
    }
}

#[test]
fn the_message_names_both_stages_and_says_what_to_do() {
    let (_d, e) = engine();
    let m = e
        .ensure_can_start("run1", Stage::Topology)
        .unwrap_err()
        .to_string();
    assert!(
        m.contains("topology") && m.contains("journey") && m.contains("approve"),
        "{m}"
    );
}

#[test]
fn approving_the_journey_opens_only_the_next_stage() {
    let (_d, e) = engine();
    e.start("run1", Stage::Journey, 2).unwrap();
    // Still running: not approved, so still blocked.
    assert!(e.ensure_can_start("run1", Stage::Topology).is_err());
    e.complete("run1", Stage::Journey, &Batch::default(), 3)
        .unwrap();
    assert!(
        e.ensure_can_start("run1", Stage::Topology).is_err(),
        "awaiting approval is not approved"
    );
    e.approve("run1", Stage::Journey, 4).unwrap();
    e.ensure_can_start("run1", Stage::Topology).unwrap();
    assert!(e.ensure_can_start("run1", Stage::Code).is_err());
    // Rejecting returns the journey to pending: blocked again.
}

#[test]
fn a_rejected_journey_blocks_again() {
    let (_d, e) = engine();
    e.start("run1", Stage::Journey, 2).unwrap();
    e.complete("run1", Stage::Journey, &Batch::default(), 3)
        .unwrap();
    e.reject("run1", Stage::Journey, 4).unwrap();
    assert!(e.ensure_can_start("run1", Stage::Topology).is_err());
}
