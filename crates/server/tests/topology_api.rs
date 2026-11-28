//! S3.6 (server side): `getTopology` returns the project's graph, built by the real topology stage
//! from the fixture, in the shape the contract promises.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::FactKey;
use http_body_util::BodyExt;
use ingest::manifest::{declared, parse_compose, parse_proto};
use pipeline::reconcile::run_topology_stage;
use serde_json::{Value, json};
use server::workspace::FsWorkspace;
use sre_core::redact::Redactor;
use sre_core::{Id, Status, Timestamp};
use tempfile::TempDir;
use tower::ServiceExt;

const NOW: i64 = 1_764_345_600_000;

struct Fx {
    dir: TempDir,
    ws: Arc<FsWorkspace>,
    app: Router,
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    let sql = rusqlite::Connection::open(ws.db_path()).unwrap();
    sql.execute(
        "INSERT INTO projects (id, name, created_at) VALUES ('p1', 'demo', 1)",
        [],
    )
    .unwrap();
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    Fx { dir, ws, app }
}

fn contract() -> Value {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    serde_yaml_ng::from_str(&std::fs::read_to_string(root.join("api/openapi.yaml")).unwrap())
        .unwrap()
}

fn valid_against(schema: &str, instance: &Value) {
    let wrapped = json!({"$ref": format!("#/components/schemas/{schema}"), "components": contract()["components"]});
    let v = jsonschema::validator_for(&wrapped).unwrap();
    let errors: Vec<String> = v.iter_errors(instance).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "{errors:?}");
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    let r = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = r.status();
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Run the real topology stage on the fixture into project p1.
fn run_stage_on_fixture(f: &Fx) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/otel-demo");
    let repo = root.join("repo");
    assert!(
        repo.join("compose.yaml").exists(),
        "the demo repository is missing: run scripts/fetch-fixture.sh $(cat fixtures/otel-demo/COMMIT)"
    );
    let read = |f: &str| std::fs::read_to_string(repo.join(f)).unwrap();
    let compose = [
        parse_compose(&read("compose.yaml"), "compose.yaml").unwrap(),
        parse_compose(&read("compose.full.yaml"), "compose.full.yaml").unwrap(),
    ];
    let protos = [parse_proto(&read("pb/demo.proto"), "pb/demo.proto").unwrap()];
    let m = declared(&compose, &protos, Timestamp(NOW));
    let mut sql = rusqlite::Connection::open(f.ws.db_path()).unwrap();
    telemetry::import::import_file(&mut sql, &root.join("traces.otlp.json")).unwrap();
    let t = telemetry::topology::derive(&sql, Timestamp(NOW)).unwrap();
    let gate = f.ws.project_gate_without_run("p1").unwrap();
    gate.engine()
        .create_run("run1", "p1", "journey:checkout", 1)
        .unwrap();
    run_topology_stage(gate.engine(), "run1", "p1", &m, &t, NOW).unwrap();
}

#[tokio::test]
async fn the_topology_of_the_fixture_matches_the_contract_and_shows_what_the_stage_found() {
    let f = fx();
    run_stage_on_fixture(&f);
    let (status, body) = get(&f.app, "/api/projects/p1/graph/topology").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    valid_against("Topology", &body);

    let nodes = body["nodes"].as_array().unwrap();
    let edges = body["edges"].as_array().unwrap();
    let services: Vec<&str> = nodes
        .iter()
        .filter(|n| n["kind"] == "service")
        .map(|n| n["name"].as_str().unwrap())
        .collect();
    for s in [
        "checkout",
        "payment",
        "accounting",
        "fraud-detection",
        "kafka",
    ] {
        assert!(services.contains(&s), "{s}");
    }
    let edge = |from: &str, to: &str| {
        edges
            .iter()
            .find(|e| e["id"] == format!("CALLS|service:{from}|service:{to}"))
            .unwrap_or_else(|| panic!("{from}->{to}"))
    };
    // Facts carry their envelope (R1): source, confidence, evidence reference.
    let p = edge("checkout", "payment");
    assert_eq!(p["body"]["mode"], "sync");
    assert_eq!(p["body"]["protocol"], "grpc");
    assert_eq!(p["body"]["envelope"]["source"], "trace");
    assert!(p["body"]["envelope"]["confidence"].as_f64().unwrap() > 0.9);
    assert!(
        p["body"]["envelope"]["evidence_ref"]
            .as_str()
            .unwrap()
            .starts_with("evidence:trace:")
    );
    // The queue is asynchronous; a declared-only edge is the manifest's, with zero observed calls.
    assert_eq!(edge("checkout", "accounting")["body"]["mode"], "async");
    let k = edge("checkout", "kafka");
    assert_eq!(
        (
            k["body"]["envelope"]["source"].as_str(),
            k["body"]["call_count"].as_u64()
        ),
        (Some("manifest"), Some(0))
    );

    // The evidence each fact cites is in `nodes`, named so a person can read it.
    let ev_id = p["body"]["envelope"]["evidence_ref"].as_str().unwrap();
    let ev = nodes.iter().find(|n| n["id"] == ev_id).unwrap();
    assert_eq!(ev["kind"], "evidence");
    assert!(ev["name"].as_str().unwrap().starts_with("trace "));

    // The conflicts: checkout -> shipping / email, declared gRPC, observed http.
    let conflicts = body["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 2, "{conflicts:?}");
    for to in ["shipping", "email"] {
        let c = conflicts
            .iter()
            .find(|c| c["winning_fact"]["id"] == format!("CALLS|service:checkout|service:{to}"))
            .unwrap();
        assert_eq!(c["winning_fact"]["type"], "edge");
        assert_eq!(c["losing_fact"]["type"], "node");
        assert!(c["reason"].as_str().unwrap().contains("grpc"));
        // The losing fact is a node the response carries.
        let loser = c["losing_fact"]["id"].as_str().unwrap();
        assert!(nodes.iter().any(|n| n["id"] == loser), "{loser}");
    }
    // Deterministic order.
    let ids: Vec<&str> = edges.iter().map(|e| e["id"].as_str().unwrap()).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted);
}

#[tokio::test]
async fn rejected_facts_are_not_shown_and_proposed_ones_are() {
    let f = fx();
    run_stage_on_fixture(&f);
    let gate = f.ws.project_gate_without_run("p1").unwrap();
    gate.engine()
        .graph()
        .set_status(
            &FactKey::Node(Id::new("service:payment").unwrap()),
            Status::Rejected,
        )
        .unwrap();
    let (_, body) = get(&f.app, "/api/projects/p1/graph/topology").await;
    let names: Vec<&str> = body["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["kind"] == "service")
        .map(|n| n["name"].as_str().unwrap())
        .collect();
    assert!(!names.contains(&"payment"));
    assert!(names.contains(&"checkout"), "proposed facts are shown");
}

#[tokio::test]
async fn a_resolved_conflict_is_no_longer_listed() {
    let f = fx();
    run_stage_on_fixture(&f);
    rusqlite::Connection::open(f.ws.db_path())
        .unwrap()
        .execute("UPDATE conflicts SET resolved_by='pat', resolution='ok', resolved_at=1 WHERE winning_fact LIKE '%service:shipping'", [])
        .unwrap();
    let (_, body) = get(&f.app, "/api/projects/p1/graph/topology").await;
    assert_eq!(body["conflicts"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn an_empty_project_has_an_empty_topology_and_an_unknown_one_is_404() {
    let f = fx();
    let (status, body) = get(&f.app, "/api/projects/p1/graph/topology").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"nodes": [], "edges": [], "conflicts": []}));
    valid_against("Topology", &body);
    let (status, body) = get(&f.app, "/api/projects/nope/graph/topology").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");
    // A path-like project id never touches the file system.
    let (status, _) = get(&f.app, "/api/projects/..%2F..%2Fetc/graph/topology").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let _ = &f.dir;
}

#[tokio::test]
async fn a_call_that_starts_at_a_component_is_not_part_of_the_service_graph() {
    use graph::{Batch, EdgeKind, EdgeRecord, NodeKind, NodeRecord};
    use sre_core::{
        CallMode, Calls, Component, ComponentKind, Confidence, EvidenceRef, FactEnvelope, Source,
    };
    let f = fx();
    run_stage_on_fixture(&f);
    let (_, before) = get(&f.app, "/api/projects/p1/graph/topology").await;
    let env = FactEnvelope::new(
        Source::Code,
        Confidence::new(0.9).unwrap(),
        EvidenceRef::new("evidence:x").unwrap(),
        sre_core::Stage::Code,
        Timestamp(NOW),
    );
    let cid = Id::new("component:checkout.call.payment.Charge").unwrap();
    let component = Component {
        id: cid.clone(),
        service_id: Id::new("service:checkout").unwrap(),
        name: "c".into(),
        kind: ComponentKind::SynchronousCall,
        envelope: env.clone(),
    };
    let calls = Calls {
        from: cid.clone(),
        to: Id::new("service:payment").unwrap(),
        protocol: "grpc".into(),
        mode: CallMode::Sync,
        call_count: None,
        timeout_ms: Some(1000),
        retries: None,
        envelope: env,
    };
    f.ws.project_gate_without_run("p1")
        .unwrap()
        .engine()
        .graph()
        .upsert_batch(&Batch {
            nodes: vec![NodeRecord::new(NodeKind::Component, &cid, &component).unwrap()],
            edges: vec![EdgeRecord::new(EdgeKind::Calls, &cid, &calls.to.clone(), &calls).unwrap()],
        })
        .unwrap();
    let (_, after) = get(&f.app, "/api/projects/p1/graph/topology").await;
    assert_eq!(
        before["edges"], after["edges"],
        "the component's call must not appear as a service edge"
    );
}
