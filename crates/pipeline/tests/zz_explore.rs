#![allow(clippy::unwrap_used, clippy::expect_used)]
use graph::{GraphStore, NodeKind, StoredFact};
use ingest::manifest::{declared, parse_compose, parse_proto};
use ingest::repo::scan;
use pipeline::code_stage::run_code_stage;
use pipeline::reconcile::run_topology_stage;
use pipeline::stage::StageEngine;
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use pipeline::validator::GitSource;
use sre_core::{Stage, Status, Timestamp};
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;
const NOW: i64 = 1_764_345_600_000;
#[test]
fn explore() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/otel-demo");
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
    let engine = Arc::new(StageEngine::new(conn, graph));
    engine
        .create_run("run1", "p1", "journey:checkout", 1)
        .unwrap();
    let repo = root.join("repo");
    let read = |f: &str| std::fs::read_to_string(repo.join(f)).unwrap();
    let compose = [
        parse_compose(&read("compose.yaml"), "compose.yaml").unwrap(),
        parse_compose(&read("compose.full.yaml"), "compose.full.yaml").unwrap(),
    ];
    let protos = [parse_proto(&read("pb/demo.proto"), "pb/demo.proto").unwrap()];
    let m = declared(&compose, &protos, Timestamp(NOW));
    let mut sql = rusqlite::Connection::open(dir.path().join("w.db")).unwrap();
    telemetry::import::import_file(&mut sql, &root.join("traces.otlp.json")).unwrap();
    let t = telemetry::topology::derive(&sql, Timestamp(NOW)).unwrap();
    run_topology_stage(&engine, "run1", "p1", &m, &t, NOW).unwrap();
    let git = GitSource::new(&repo);
    engine
        .validate_stage("run1", Stage::Topology, &git, NOW)
        .unwrap();
    engine.approve("run1", Stage::Topology, NOW).unwrap();
    let s = scan(&repo, &compose).unwrap();
    run_code_stage(&engine, "run1", &repo, &s, NOW).unwrap();
    engine
        .validate_stage("run1", Stage::Code, &git, NOW)
        .unwrap();
    let mut ev = std::collections::BTreeMap::new();
    for st in [Status::Verified, Status::Proposed] {
        for f in engine.graph().list_by_status(st).unwrap() {
            if let StoredFact::Node(n) = &f {
                if n.kind == NodeKind::Evidence {
                    ev.insert(n.id.as_str().to_owned(), n.body["locator"].to_string());
                }
            }
        }
    }
    for st in [Status::Verified, Status::Proposed] {
        for f in engine.graph().list_by_status(st).unwrap() {
            match f {
                StoredFact::Node(n) if n.kind == NodeKind::Component => println!(
                    "COMP {} svc={} kind={} st={:?} ev={}",
                    n.id.as_str(),
                    n.body["service_id"],
                    n.body["kind"],
                    n.status,
                    ev.get(n.body["envelope"]["evidence_ref"].as_str().unwrap())
                        .cloned()
                        .unwrap_or_default()
                ),
                StoredFact::Node(n) if n.kind == NodeKind::Rule => println!(
                    "  RULE {} [{}] {} st={:?} ev={}",
                    n.id.as_str(),
                    n.body["kind"],
                    n.body["statement"],
                    n.status,
                    ev.get(n.body["envelope"]["evidence_ref"].as_str().unwrap())
                        .cloned()
                        .unwrap_or_default()
                ),
                StoredFact::Edge(e)
                    if e.from.as_str().starts_with("component:")
                        && e.kind == graph::EdgeKind::Calls =>
                {
                    println!(
                        "  CALL {} -> {} {} {}",
                        e.from.as_str(),
                        e.to.as_str(),
                        e.body["mode"],
                        e.body["timeout_ms"]
                    )
                }
                _ => {}
            }
        }
    }
}
