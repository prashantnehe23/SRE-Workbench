//! S5.1: the service view is a query on the graph, scoped to the traces that start at the journey's
//! entry point; it is not a copy and it writes nothing.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use graph::{EdgeKey, EdgeKind, FactKey, GraphStore, StoredFact};
use ingest::manifest::declared;
use pipeline::projection::{ProjectionConfig, project};
use pipeline::reconcile::run_topology_stage;
use pipeline::stage::StageEngine;
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use rusqlite::Connection;
use serde_json::{Value, json};
use sre_core::{CallMode, Id, Status, Timestamp};
use telemetry::import::{import_bytes, import_file};
use telemetry::topology::derive;
use tempfile::TempDir;

const NOW: Timestamp = Timestamp(1_764_345_600_000);
const FIXTURE_ENTRY: &str = "frontend POST /api/checkout";

struct World {
    _dir: TempDir,
    sql: Connection,
    engine: Arc<StageEngine>,
}

impl World {
    fn graph(&self) -> &Arc<dyn GraphStore> {
        self.engine.graph()
    }
}

/// A project whose spans are loaded by `load`, whose topology stage has run, and whose topology
/// facts are then all marked verified (the validator's job; S2.9 has its own tests).
fn world(load: impl FnOnce(&mut Connection)) -> World {
    let dir = TempDir::new().unwrap();
    let mut sql = open_with(
        &StoreFiles {
            db: &dir.path().join("w.db"),
            graph: None,
            backup_dir: &dir.path().join("b"),
        },
        MIGRATIONS,
        "20261128T000000Z",
    )
    .unwrap();
    sql.execute(
        "INSERT INTO projects (id, name, created_at) VALUES ('p1','demo',1)",
        [],
    )
    .unwrap();
    load(&mut sql);
    let graph = Arc::new(graph::sqlite::SqliteGraph::open(&dir.path().join("g.sqlite")).unwrap());
    let conn = Connection::open(dir.path().join("w.db")).unwrap();
    let engine = Arc::new(StageEngine::new(conn, graph));
    engine.create_run("run1", "p1", "j1", 1).unwrap();
    let derived = derive(&sql, NOW).unwrap();
    run_topology_stage(
        &engine,
        "run1",
        "p1",
        &declared(&[], &[], NOW),
        &derived,
        NOW.0,
    )
    .unwrap();
    let w = World {
        _dir: dir,
        sql,
        engine,
    };
    for f in w.graph().list_by_status(Status::Proposed).unwrap() {
        let key = match f {
            StoredFact::Node(n) => FactKey::Node(n.id),
            StoredFact::Edge(e) => FactKey::Edge(e.key()),
        };
        w.graph().set_status(&key, Status::Verified).unwrap();
    }
    w
}

fn trace(n: u8) -> String {
    format!("{n:032x}")
}
fn sid(n: u32) -> String {
    format!("{n:016x}")
}

/// (trace, span, parent, name, kind)
type Sp = (u8, u32, Option<u32>, &'static str, u8);

fn load_spans(c: &mut Connection, services: &[(&str, Vec<Sp>)]) {
    let rs: Vec<Value> = services
        .iter()
        .map(|(svc, spans)| {
            let spans: Vec<Value> = spans
                .iter()
                .map(|(t, id, parent, name, kind)| {
                    json!({
                        "traceId": trace(*t), "spanId": sid(*id),
                        "parentSpanId": parent.map(sid).unwrap_or_default(),
                        "name": name, "kind": kind,
                        "startTimeUnixNano": "1", "endTimeUnixNano": "2"
                    })
                })
                .collect();
            json!({"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": svc}}]},
                   "scopeSpans": [{"spans": spans}]})
        })
        .collect();
    import_bytes(
        c,
        json!({"resourceSpans": rs}).to_string().as_bytes(),
        "t.json",
    )
    .unwrap();
}

/// web -> api on the journey; web -> billing only in another trace; `loner` only in another trace.
fn small(c: &mut Connection) {
    load_spans(
        c,
        &[
            (
                "web",
                vec![
                    (1, 1, None, "POST /buy", 2),
                    (1, 2, Some(1), "call api", 3),
                    (2, 20, None, "GET /other", 2),
                    (2, 21, Some(20), "call billing", 3),
                ],
            ),
            ("api", vec![(1, 3, Some(2), "handle", 2)]),
            (
                "billing",
                vec![(2, 22, Some(21), "handle", 2), (3, 30, None, "x", 2)],
            ),
            ("loner", vec![(4, 40, None, "x", 2)]),
        ],
    );
}

fn names(v: &pipeline::projection::ServiceView) -> Vec<&str> {
    v.services.iter().map(|s| s.name.as_str()).collect()
}

fn everything(g: &dyn GraphStore) -> Vec<StoredFact> {
    [
        Status::Proposed,
        Status::Verified,
        Status::Approved,
        Status::Rejected,
    ]
    .into_iter()
    .flat_map(|s| g.list_by_status(s).unwrap())
    .collect()
}

fn cfg() -> ProjectionConfig {
    ProjectionConfig::default()
}

#[test]
fn only_the_services_and_calls_on_traces_from_the_entry_point_are_in_the_view() {
    let w = world(small);
    // The graph holds every service seen anywhere...
    assert!(
        w.graph()
            .get_node(&Id::new("service:billing").unwrap())
            .unwrap()
            .is_some()
    );
    let v = project(w.graph().as_ref(), &w.sql, "web POST /buy", &cfg()).unwrap();
    // ...the view holds the journey's.
    assert_eq!(names(&v), ["api", "web"]);
    assert_eq!(v.traces, 1);
    assert_eq!(v.calls.len(), 1);
    assert_eq!(
        (v.calls[0].from.as_str(), v.calls[0].to.as_str()),
        ("web", "api")
    );
    assert_eq!(v.calls[0].edge.body["mode"], "sync");
    assert_eq!(v.services[0].traces, 1);
}

#[test]
fn the_view_is_a_query_it_returns_the_graphs_own_facts_and_writes_nothing() {
    let w = world(small);
    let before = everything(w.graph().as_ref());
    let v = project(w.graph().as_ref(), &w.sql, "web POST /buy", &cfg()).unwrap();
    assert_eq!(everything(w.graph().as_ref()), before, "no write");
    for s in &v.services {
        assert_eq!(
            Some(&s.node),
            w.graph().get_node(&s.node.id).unwrap().as_ref(),
            "{} is the stored node",
            s.name
        );
    }
    for c in &v.calls {
        assert_eq!(
            Some(&c.edge),
            w.graph().get_edge(&c.edge.key()).unwrap().as_ref()
        );
    }
    // Because it is a query, a change in the graph shows at once: no copy to go stale.
    w.graph()
        .set_status(
            &FactKey::Node(Id::new("service:api").unwrap()),
            Status::Rejected,
        )
        .unwrap();
    let v = project(w.graph().as_ref(), &w.sql, "web POST /buy", &cfg()).unwrap();
    assert_eq!(names(&v), ["web"]);
    assert!(v.calls.is_empty(), "an edge to a rejected service is gone");
}

#[test]
fn proposed_facts_are_not_read_and_what_was_left_out_is_reported() {
    let w = world(small);
    w.graph()
        .set_status(
            &FactKey::Node(Id::new("service:api").unwrap()),
            Status::Proposed,
        )
        .unwrap();
    let v = project(w.graph().as_ref(), &w.sql, "web POST /buy", &cfg()).unwrap();
    assert_eq!(names(&v), ["web"], "R4: a proposed service is not read");
    assert_eq!(v.unreadable_services, ["api"]);
    assert_eq!(
        v.unreadable_calls,
        [("web".to_owned(), "api".to_owned())],
        "the call to it is reported too"
    );
}

#[test]
fn a_call_the_traces_show_but_the_graph_lacks_is_reported_not_invented() {
    let w = world(small);
    w.graph()
        .set_status(
            &FactKey::Edge(EdgeKey::new(
                EdgeKind::Calls,
                Id::new("service:web").unwrap(),
                Id::new("service:api").unwrap(),
            )),
            Status::Proposed,
        )
        .unwrap();
    let v = project(w.graph().as_ref(), &w.sql, "web POST /buy", &cfg()).unwrap();
    assert_eq!(names(&v), ["api", "web"]);
    assert!(v.calls.is_empty());
    assert_eq!(v.unreadable_calls, [("web".to_owned(), "api".to_owned())]);
}

#[test]
fn excluded_services_are_dropped_with_their_calls_and_named() {
    let w = world(small);
    let c = ProjectionConfig::from_json(r#"{"exclude_services": ["api"]}"#).unwrap();
    let v = project(w.graph().as_ref(), &w.sql, "web POST /buy", &c).unwrap();
    assert_eq!(names(&v), ["web"]);
    assert!(v.calls.is_empty());
    assert_eq!(v.excluded, ["api"]);
    // Naming a service the journey never reaches reports nothing.
    let c = ProjectionConfig::from_json(r#"{"exclude_services": ["billing"]}"#).unwrap();
    let v = project(w.graph().as_ref(), &w.sql, "web POST /buy", &c).unwrap();
    assert!(v.excluded.is_empty());
}

#[test]
fn the_bundled_configuration_excludes_the_feature_flag_service() {
    let c = ProjectionConfig::bundled().unwrap();
    assert!(c.exclude_services.contains("flagd"));
    assert_eq!(ProjectionConfig::default(), c);
    assert!(ProjectionConfig::from_json("{").is_err());
    assert!(
        ProjectionConfig::from_json(r#"{"exclude": []}"#).is_err(),
        "unknown field"
    );
    assert!(
        ProjectionConfig::from_json(r#"{"exclude_services": [""]}"#).is_err(),
        "blank name"
    );
}

#[test]
fn a_bad_entry_point_is_an_error() {
    let w = world(small);
    assert!(project(w.graph().as_ref(), &w.sql, "web", &cfg()).is_err());
}

#[test]
fn on_the_fixture_the_view_is_the_answer_keys_service_list() {
    let w = world(|c| {
        import_file(
            c,
            &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/otel-demo/traces.otlp.json"),
        )
        .unwrap();
    });
    let key: Value = serde_yaml_ng::from_str(
        &std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/otel-demo/answer-key.yaml"),
        )
        .unwrap(),
    )
    .unwrap();
    let expected: BTreeSet<String> = key["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(expected.len(), 11);

    let v = project(w.graph().as_ref(), &w.sql, FIXTURE_ENTRY, &cfg()).unwrap();
    let got: BTreeSet<String> = v.services.iter().map(|s| s.name.clone()).collect();
    assert_eq!(got, expected);
    assert_eq!(v.traces, 433);
    assert_eq!(v.excluded, ["flagd"]);
    assert!(v.unreadable_services.is_empty() && v.unreadable_calls.is_empty());

    // Every call is a graph edge between two services of the view.
    let calls: BTreeSet<(&str, &str)> = v
        .calls
        .iter()
        .map(|c| (c.from.as_str(), c.to.as_str()))
        .collect();
    for e in key["edges"]["sync"].as_array().unwrap() {
        let pair = (e["from"].as_str().unwrap(), e["to"].as_str().unwrap());
        assert!(calls.contains(&pair), "{pair:?} missing");
    }
    for to in ["accounting", "fraud-detection"] {
        let c = v
            .calls
            .iter()
            .find(|c| c.from == "checkout" && c.to == to)
            .unwrap_or_else(|| panic!("checkout -> {to}"));
        assert_eq!(c.edge.body["mode"], json!(CallMode::Async));
    }
    assert!(
        calls
            .iter()
            .all(|(f, t)| got.contains(*f) && got.contains(*t))
    );
    // The entry's upstream and the platform service are not there.
    assert!(!got.contains("load-generator") && !got.contains("frontend-proxy"));
    assert!(!calls.iter().any(|(f, t)| *f == "flagd" || *t == "flagd"));
    let payment = v.services.iter().find(|s| s.name == "payment").unwrap();
    assert_eq!(payment.traces, 433);
}
