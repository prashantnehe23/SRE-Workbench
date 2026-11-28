//! S3.5: where the manifest and the traces disagree, the trace fact is active, the manifest's
//! claim is kept and a conflict row is written; an edge declared but never seen is flagged, not
//! deleted (R5).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;

use graph::{EdgeKey, EdgeKind, NodeKind, StoredFact};
use ingest::manifest::{ComposeFile, declared, parse_compose, parse_proto};
use pipeline::reconcile::{Reconciled, reconcile, run_topology_stage};
use pipeline::stage::{StageEngine, StageStatus};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use pipeline::validator::GitSource;
use rusqlite::Connection;
use serde_json::{Value, json};
use sre_core::{CallMode, Calls, Id, Source, Stage, Status, Timestamp};
use telemetry::import::{import_bytes, import_file};
use telemetry::topology::derive;
use tempfile::TempDir;

const NOW: Timestamp = Timestamp(1_764_345_600_000);

struct World {
    dir: TempDir,
    engine: Arc<StageEngine>,
}

fn world() -> World {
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
    engine.create_run("run1", "p1", "j1", 1).unwrap();
    World { dir, engine }
}

impl World {
    fn sql(&self) -> Connection {
        Connection::open(self.dir.path().join("w.db")).unwrap()
    }
}

fn trace(n: u8) -> String {
    format!("{n:032x}")
}
fn sid(n: u32) -> String {
    format!("{n:016x}")
}

/// Spans for one call `from -> to` seen `times` times, with the client span's attributes.
fn calls_seen(c: &mut Connection, from: &str, to: &str, times: u8, attrs: Vec<Value>) {
    let base = (from.len() * 7 + to.len()) as u8 * 10;
    let mut a = vec![];
    let mut b = vec![];
    for i in 0..times {
        let t = trace(base + i);
        a.push(json!({"traceId": t, "spanId": sid(1), "name": "out", "kind": 3, "startTimeUnixNano": "1", "endTimeUnixNano": "2", "attributes": attrs}));
        b.push(json!({"traceId": t, "spanId": sid(2), "parentSpanId": sid(1), "name": "h", "kind": 2, "startTimeUnixNano": "1", "endTimeUnixNano": "2"}));
    }
    let rs = |name: &str, spans: Vec<Value>| json!({"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": name}}]}, "scopeSpans": [{"spans": spans}]});
    import_bytes(
        c,
        json!({"resourceSpans": [rs(from, a), rs(to, b)]})
            .to_string()
            .as_bytes(),
        "t.json",
    )
    .unwrap();
}

fn attr(k: &str, v: &str) -> Value {
    json!({"key": k, "value": {"stringValue": v}})
}

fn manifest(yaml: &str, proto: Option<&str>) -> ingest::manifest::Declared {
    let compose: ComposeFile = parse_compose(yaml, "compose.yaml").unwrap();
    let protos = proto
        .map(|p| vec![parse_proto(p, "demo.proto").unwrap()])
        .unwrap_or_default();
    declared(&[compose], &protos, NOW)
}

fn calls_of(r: &Reconciled, from: &str, to: &str) -> Calls {
    let key = EdgeKey::new(
        EdgeKind::Calls,
        Id::new(format!("service:{from}")).unwrap(),
        Id::new(format!("service:{to}")).unwrap(),
    );
    let e = r
        .batch
        .edges
        .iter()
        .find(|e| e.key() == key)
        .unwrap_or_else(|| panic!("no edge {from}->{to}"));
    serde_json::from_value(e.body.clone()).unwrap()
}

fn has_edge(r: &Reconciled, from: &str, to: &str) -> bool {
    r.batch.edges.iter().any(|e| {
        e.kind == EdgeKind::Calls
            && e.from.as_str() == format!("service:{from}")
            && e.to.as_str() == format!("service:{to}")
    })
}

const COMPOSE_AB_GRPC: &str = "services:\n  a:\n    environment:\n      - B_ADDR\n  b: {}\n";
const PROTO_B: &str = "service BService {\n  rpc Do(X) returns (Y) {}\n}\n";

#[test]
fn a_contradictory_manifest_loses_to_the_trace_is_kept_and_written_to_conflicts() {
    let w = world();
    let mut c = w.sql();
    // The manifest says a calls b over gRPC; the traces show HTTP.
    calls_seen(
        &mut c,
        "a",
        "b",
        5,
        vec![attr("http.request.method", "POST")],
    );
    let m = manifest(COMPOSE_AB_GRPC, Some(PROTO_B));
    assert_eq!(m.calls[0].calls.protocol, "grpc");
    let t = derive(&c, NOW).unwrap();
    let r = reconcile(&m, &t, NOW);

    // 1. The trace fact is the active one.
    let active = calls_of(&r, "a", "b");
    assert_eq!(active.envelope.source, Source::Trace);
    assert_eq!(
        (active.protocol.as_str(), active.mode, active.call_count),
        ("http", CallMode::Sync, Some(5))
    );
    assert_eq!(
        r.batch
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls)
            .count(),
        1,
        "one active edge per pair"
    );

    // 2. The manifest's claim is kept: its evidence node is in the batch, and the conflict says what it claimed.
    let kept = "evidence:manifest:compose.yaml:services.a.environment.B_ADDR".to_owned();
    assert!(
        r.batch
            .nodes
            .iter()
            .any(|n| n.kind == NodeKind::Evidence && n.id.as_str() == kept),
        "manifest evidence kept"
    );

    // 3. One conflict: winner is the trace edge, loser the manifest's evidence, with a readable reason.
    assert_eq!(r.conflicts.len(), 1);
    let k = &r.conflicts[0];
    assert_eq!(k.winning_fact, "edge:CALLS|service:a|service:b");
    assert_eq!(k.losing_fact, format!("node:{kept}"));
    assert!(
        k.reason.contains("grpc") && k.reason.contains("http"),
        "{}",
        k.reason
    );
    assert!(
        k.reason.contains("compose.yaml") && k.reason.contains("B_ADDR"),
        "{}",
        k.reason
    );
    assert!(k.reason.contains("5 calls"), "{}", k.reason);

    // And it is stored in the `conflicts` table, once however often it is recorded.
    w.engine.record_conflicts("p1", &r.conflicts, 10).unwrap();
    w.engine.record_conflicts("p1", &r.conflicts, 11).unwrap();
    let rows: Vec<(String, String, String, String, String, Option<String>)> = {
        let c = w.sql();
        let mut st = c.prepare("SELECT id, project_id, winning_fact, losing_fact, reason, resolved_by FROM conflicts").unwrap();
        st.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    };
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (rows[0].1.as_str(), rows[0].2.as_str(), rows[0].3.as_str()),
        (
            "p1",
            "edge:CALLS|service:a|service:b",
            format!("node:{kept}").as_str()
        )
    );
    assert_eq!(rows[0].5, None, "unresolved");
}

#[test]
fn a_declared_edge_never_seen_in_traces_is_flagged_not_deleted() {
    let w = world();
    let mut c = w.sql();
    calls_seen(&mut c, "a", "b", 3, vec![attr("rpc.system.name", "grpc")]);
    // The manifest also declares a -> c and d -> a, which no trace shows.
    let m = manifest(
        "services:\n  a:\n    environment:\n      - B_ADDR\n      - C_ADDR\n  b: {}\n  c: {}\n  d:\n    environment:\n      - A_ADDR\n",
        Some(PROTO_B),
    );
    let r = reconcile(&m, &derive(&c, NOW).unwrap(), NOW);
    for (from, to) in [("a", "c"), ("d", "a")] {
        assert!(has_edge(&r, from, to), "{from}->{to} must not be deleted");
        let e = calls_of(&r, from, to);
        assert_eq!(e.envelope.source, Source::Manifest);
        assert_eq!(e.call_count, Some(0), "observed zero times");
    }
    let flagged: Vec<String> = r
        .declared_not_observed
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(flagged.len(), 2, "{flagged:?}");
    assert!(
        flagged
            .iter()
            .any(|f| f.contains("service:a") && f.contains("service:c"))
    );
    // It is not a conflict: nothing contradicts it, it is just unseen.
    assert!(r.conflicts.is_empty());
    // The observed edge is not flagged.
    assert!(
        !r.declared_not_observed
            .iter()
            .any(|k| k.to.as_str() == "service:b")
    );
}

#[test]
fn with_no_traces_at_all_nothing_is_flagged_because_nothing_was_looked_for() {
    let w = world();
    let c = w.sql();
    let m = manifest(COMPOSE_AB_GRPC, Some(PROTO_B));
    let r = reconcile(&m, &derive(&c, NOW).unwrap(), NOW);
    assert!(r.declared_not_observed.is_empty());
    assert_eq!(calls_of(&r, "a", "b").call_count, None);
    assert!(r.conflicts.is_empty());
}

#[test]
fn agreeing_sources_give_one_trace_edge_and_no_conflict() {
    let w = world();
    let mut c = w.sql();
    calls_seen(&mut c, "a", "b", 4, vec![attr("rpc.system.name", "grpc")]);
    let r = reconcile(
        &manifest(COMPOSE_AB_GRPC, Some(PROTO_B)),
        &derive(&c, NOW).unwrap(),
        NOW,
    );
    assert!(r.conflicts.is_empty());
    assert_eq!(calls_of(&r, "a", "b").envelope.source, Source::Trace);
    assert!(r.declared_not_observed.is_empty());
    // The manifest's corroborating evidence is still kept.
    assert!(
        r.batch
            .nodes
            .iter()
            .any(|n| n.id.as_str().starts_with("evidence:manifest:"))
    );
}

#[test]
fn a_manifest_that_does_not_know_the_protocol_is_not_a_disagreement() {
    let w = world();
    let mut c = w.sql();
    calls_seen(
        &mut c,
        "a",
        "b",
        2,
        vec![attr("http.request.method", "GET")],
    );
    // No proto, no scheme: the manifest protocol is `unknown`, which claims nothing.
    let r = reconcile(
        &manifest(COMPOSE_AB_GRPC, None),
        &derive(&c, NOW).unwrap(),
        NOW,
    );
    assert!(r.conflicts.is_empty());
}

#[test]
fn a_different_sync_or_async_mode_is_a_disagreement() {
    let w = world();
    let mut c = w.sql();
    calls_seen(
        &mut c,
        "a",
        "kafka",
        2,
        vec![attr("rpc.system.name", "grpc")],
    );
    let r = reconcile(
        &manifest(
            "services:\n  a:\n    environment:\n      - KAFKA_ADDR\n  kafka: {}\n",
            None,
        ),
        &derive(&c, NOW).unwrap(),
        NOW,
    );
    assert_eq!(
        r.conflicts.len(),
        1,
        "manifest says async kafka, traces say sync grpc"
    );
    assert!(
        r.conflicts[0].reason.contains("async") || r.conflicts[0].reason.contains("Async"),
        "{}",
        r.conflicts[0].reason
    );
}

#[test]
fn services_are_merged_with_the_trace_fact_winning_and_manifest_only_services_kept() {
    let w = world();
    let mut c = w.sql();
    calls_seen(&mut c, "a", "b", 2, vec![]);
    let r = reconcile(
        &manifest(
            "services:\n  a:\n    environment:\n      - B_ADDR\n  b: {}\n  lonely: {}\n",
            None,
        ),
        &derive(&c, NOW).unwrap(),
        NOW,
    );
    let services: Vec<(String, Source)> = r
        .batch
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Service)
        .map(|n| {
            (
                n.id.as_str().to_owned(),
                serde_json::from_value::<sre_core::Service>(n.body.clone())
                    .unwrap()
                    .envelope
                    .source,
            )
        })
        .collect();
    assert_eq!(services.len(), 3, "{services:?}");
    for (id, source) in &services {
        match id.as_str() {
            "service:a" | "service:b" => assert_eq!(*source, Source::Trace, "{id}"),
            "service:lonely" => assert_eq!(*source, Source::Manifest),
            other => panic!("{other}"),
        }
    }
}

#[test]
fn every_fact_is_proposed_and_stamped_for_the_topology_stage() {
    let w = world();
    let mut c = w.sql();
    calls_seen(
        &mut c,
        "a",
        "b",
        2,
        vec![attr("http.request.method", "GET")],
    );
    let r = reconcile(
        &manifest(COMPOSE_AB_GRPC, Some(PROTO_B)),
        &derive(&c, NOW).unwrap(),
        NOW,
    );
    for n in &r.batch.nodes {
        assert_eq!(n.status, Status::Proposed, "{}", n.id.as_str());
        assert_eq!(n.body["envelope"]["stage"], "topology");
    }
    for e in &r.batch.edges {
        assert_eq!(e.status, Status::Proposed);
        assert_eq!(e.body["envelope"]["stage"], "topology");
    }
    assert_eq!(
        reconcile(
            &manifest(COMPOSE_AB_GRPC, Some(PROTO_B)),
            &derive(&c, NOW).unwrap(),
            NOW
        )
        .conflicts,
        r.conflicts,
        "deterministic"
    );
}

fn repo() -> PathBuf {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/otel-demo/repo");
    assert!(
        p.join("compose.yaml").exists(),
        "the demo repository is missing: run scripts/fetch-fixture.sh $(cat fixtures/otel-demo/COMMIT)"
    );
    p
}

#[test]
fn the_whole_topology_stage_on_the_fixture() {
    let w = world();
    let mut c = w.sql();
    let repo = repo();
    let read = |f: &str| std::fs::read_to_string(repo.join(f)).unwrap();
    let compose = [
        parse_compose(&read("compose.yaml"), "compose.yaml").unwrap(),
        parse_compose(&read("compose.full.yaml"), "compose.full.yaml").unwrap(),
    ];
    let protos = [parse_proto(&read("pb/demo.proto"), "pb/demo.proto").unwrap()];
    let m = declared(&compose, &protos, NOW);
    import_file(
        &mut c,
        &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/otel-demo/traces.otlp.json"),
    )
    .unwrap();
    let t = derive(&c, NOW).unwrap();

    // Run through the stage engine: start, reconcile, write one batch, record conflicts.
    let r = run_topology_stage(&w.engine, "run1", "p1", &m, &t, NOW.0).unwrap();
    let state = w.engine.status("run1", Stage::Topology).unwrap();
    assert_eq!(state.status, StageStatus::AwaitingApproval);

    // checkout -> shipping and checkout -> email: declared as gRPC (the demo has proto services for
    // both) but observed as HTTP. The trace wins, and each is a conflict.
    for to in ["shipping", "email"] {
        let e = calls_of(&r, "checkout", to);
        assert_eq!(
            (e.protocol.as_str(), e.envelope.source),
            ("http", Source::Trace),
            "{to}"
        );
        let id = format!("edge:CALLS|service:checkout|service:{to}");
        assert!(
            r.conflicts.iter().any(|k| k.winning_fact == id),
            "{to}: {:?}",
            r.conflicts
        );
    }
    // checkout -> payment: both say gRPC, so no conflict.
    assert_eq!(calls_of(&r, "checkout", "payment").protocol, "grpc");
    assert!(
        !r.conflicts
            .iter()
            .any(|k| k.winning_fact.contains("service:payment"))
    );
    // The queue is observed as checkout -> consumers (async, from the traces)...
    assert_eq!(calls_of(&r, "checkout", "accounting").mode, CallMode::Async);
    // ...while the manifest's `-> kafka` edges, which traces cannot show, are flagged and kept.
    assert!(has_edge(&r, "checkout", "kafka"));
    assert!(
        r.declared_not_observed
            .iter()
            .any(|k| k.from.as_str() == "service:checkout" && k.to.as_str() == "service:kafka")
    );

    // The conflicts are in SQLite.
    let n: i64 = w
        .sql()
        .query_row(
            "SELECT COUNT(*) FROM conflicts WHERE project_id='p1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n as usize, r.conflicts.len());

    // R2 end to end: the validator verifies what traces show and leaves the manifest's claims alone.
    let git = GitSource::new(&repo);
    w.engine
        .validate_stage("run1", Stage::Topology, &git, NOW.0)
        .unwrap();
    let graph = w.engine.graph();
    let status = |id: &str| {
        graph
            .get_node(&Id::new(id).unwrap())
            .unwrap()
            .unwrap()
            .status
    };
    assert_eq!(
        status("service:payment"),
        Status::Verified,
        "trace evidence checks out"
    );
    let flagged = graph
        .get_edge(&EdgeKey::new(
            EdgeKind::Calls,
            Id::new("service:checkout").unwrap(),
            Id::new("service:kafka").unwrap(),
        ))
        .unwrap()
        .unwrap();
    assert_eq!(
        flagged.status,
        Status::Proposed,
        "a manifest claim cannot be verified yet"
    );
    let verified_edges = graph
        .list_by_status(Status::Verified)
        .unwrap()
        .into_iter()
        .filter(|f| matches!(f, StoredFact::Edge(_)))
        .count();
    assert!(verified_edges > 10);
}

#[test]
fn a_trace_with_no_recognised_protocol_does_not_contradict_the_manifest() {
    let w = world();
    let mut c = w.sql();
    // The traces show the call but name no protocol.
    calls_seen(&mut c, "a", "b", 3, vec![]);
    let r = reconcile(
        &manifest(COMPOSE_AB_GRPC, Some(PROTO_B)),
        &derive(&c, NOW).unwrap(),
        NOW,
    );
    assert_eq!(calls_of(&r, "a", "b").protocol, "unknown");
    assert!(r.conflicts.is_empty(), "{:?}", r.conflicts);
}

#[test]
fn a_conflict_a_person_has_resolved_is_not_overwritten_by_a_later_run() {
    let w = world();
    let mut c = w.sql();
    calls_seen(
        &mut c,
        "a",
        "b",
        5,
        vec![attr("http.request.method", "POST")],
    );
    let r = reconcile(
        &manifest(COMPOSE_AB_GRPC, Some(PROTO_B)),
        &derive(&c, NOW).unwrap(),
        NOW,
    );
    w.engine.record_conflicts("p1", &r.conflicts, 10).unwrap();
    w.sql()
        .execute(
            "UPDATE conflicts SET resolved_by='pat', resolution='accept trace', resolved_at=20",
            [],
        )
        .unwrap();
    let mut changed = r.conflicts.clone();
    changed[0].reason = "something else".into();
    w.engine.record_conflicts("p1", &changed, 30).unwrap();
    let (reason, by): (String, Option<String>) = w
        .sql()
        .query_row("SELECT reason, resolved_by FROM conflicts", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(by.as_deref(), Some("pat"));
    assert_eq!(
        reason, r.conflicts[0].reason,
        "the resolved row is left as it was"
    );
}
