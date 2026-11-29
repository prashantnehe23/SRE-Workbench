//! S5.2: the criticality score. Arithmetic over the service view and the code facts; no model (R3).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;

use graph::{EdgeKind, EdgeRecord, FactKey, GraphStore, NodeKind, NodeRecord, StoredFact};
use ingest::manifest::{declared, parse_compose, parse_proto};
use ingest::repo::scan;
use pipeline::code_stage::run_code_stage;
use pipeline::criticality::{CriticalityConfig, ScoredService, score};
use pipeline::projection::{ProjectionConfig, ServiceView, ViewCall, ViewService, project};
use pipeline::reconcile::run_topology_stage;
use pipeline::stage::StageEngine;
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use pipeline::validator::GitSource;
use sre_core::{
    CallMode, Calls, Confidence, EvidenceRef, FactEnvelope, Id, Service, Source, Stage, Status,
    Timestamp,
};
use tempfile::TempDir;

const NOW: i64 = 1_764_345_600_000;

fn cfg() -> CriticalityConfig {
    CriticalityConfig::default()
}

fn by<'a>(v: &'a [ScoredService], name: &str) -> &'a ScoredService {
    v.iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no {name}"))
}

// ---------- configuration ----------

#[test]
fn the_weights_and_threshold_are_configuration_and_checked() {
    let c = CriticalityConfig::bundled().unwrap();
    assert_eq!(c, CriticalityConfig::default());
    assert_eq!(
        (
            c.weights.share,
            c.weights.synchronous,
            c.weights.failure_propagates,
            c.weights.no_alternative_path,
            c.critical_at
        ),
        (0.4, 0.3, 0.2, 0.1, 0.7)
    );
    let bad = |w: &str| {
        CriticalityConfig::from_json(&format!(r#"{{"weights": {w}, "critical_at": 0.7}}"#)).is_err()
    };
    assert!(
        bad(
            r#"{"share":0.5,"synchronous":0.3,"failure_propagates":0.2,"no_alternative_path":0.1}"#
        ),
        "sum 1.1"
    );
    assert!(
        bad(
            r#"{"share":-0.1,"synchronous":0.6,"failure_propagates":0.3,"no_alternative_path":0.2}"#
        ),
        "negative"
    );
    assert!(bad(r#"{"share":1.0}"#), "missing weights");
    assert!(CriticalityConfig::from_json("{").is_err());
    assert!(
        CriticalityConfig::from_json(
            r#"{"weights":{"share":1,"synchronous":0,"failure_propagates":0,"no_alternative_path":0},"critical_at":1.5}"#
        )
        .is_err(),
        "threshold outside 0..=1"
    );
}

// ---------- hand-built views: the arithmetic and the alternative-path input ----------

fn envelope(evidence: &str) -> FactEnvelope {
    let mut e = FactEnvelope::new(
        Source::Trace,
        Confidence::new(0.9).unwrap(),
        EvidenceRef::new(evidence).unwrap(),
        Stage::Topology,
        Timestamp(NOW),
    );
    e.status = Status::Verified;
    e
}

fn vs(name: &str, traces: u64) -> ViewService {
    let id = Id::new(format!("service:{name}")).unwrap();
    let s = Service {
        id: id.clone(),
        name: name.into(),
        envelope: envelope(&format!("evidence:svc:{name}")),
    };
    ViewService {
        name: name.into(),
        node: NodeRecord::new(NodeKind::Service, &id, &s).unwrap(),
        traces,
    }
}

fn vc(from: &str, to: &str, mode: CallMode) -> ViewCall {
    let (f, t) = (
        Id::new(format!("service:{from}")).unwrap(),
        Id::new(format!("service:{to}")).unwrap(),
    );
    let c = Calls {
        from: f.clone(),
        to: t.clone(),
        protocol: "grpc".into(),
        mode,
        call_count: None,
        timeout_ms: None,
        retries: None,
        envelope: envelope(&format!("evidence:edge:{from}>{to}")),
    };
    ViewCall {
        from: from.into(),
        to: to.into(),
        edge: EdgeRecord::new(EdgeKind::Calls, &f, &t, &c).unwrap(),
        traces: 1,
    }
}

fn view(
    entry: &str,
    traces: u64,
    services: &[(&str, u64)],
    calls: &[(&str, &str, CallMode)],
) -> ServiceView {
    ServiceView {
        entry_point: format!("{entry} GET /x"),
        traces,
        services: services.iter().map(|(n, t)| vs(n, *t)).collect(),
        calls: calls.iter().map(|(f, t, m)| vc(f, t, *m)).collect(),
        ..ServiceView::default()
    }
}

fn empty_graph() -> graph::sqlite::SqliteGraph {
    let dir = TempDir::new().unwrap();
    let g = graph::sqlite::SqliteGraph::open(&dir.path().join("g.sqlite")).unwrap();
    std::mem::forget(dir);
    g
}

#[test]
fn the_score_is_the_weighted_sum_of_four_inputs_and_critical_at_the_threshold() {
    use CallMode::{Async, Sync};
    // a (entry) -> b sync, a -> c async; b seen in 3 of 4 traces; c in 1 of 4.
    let v = view(
        "a",
        4,
        &[("a", 4), ("b", 3), ("c", 1)],
        &[("a", "b", Sync), ("a", "c", Async)],
    );
    let g = empty_graph();
    let r = score(&g, &v, &cfg()).unwrap();
    let b = by(&r, "b");
    // share 0.75, sync 1, no code facts so unknown 0.5, a single route so 1.
    assert_eq!(
        (
            b.inputs.share.value,
            b.inputs.synchronous.value,
            b.inputs.failure_propagates.value,
            b.inputs.no_alternative_path.value
        ),
        (0.75, 1.0, 0.5, 1.0)
    );
    assert!((b.score - (0.4 * 0.75 + 0.3 + 0.2 * 0.5 + 0.1)).abs() < 1e-12);
    assert!(b.critical, "0.80 is 0.7 or above");
    let c = by(&r, "c");
    assert_eq!(
        c.inputs.synchronous.value, 0.0,
        "only reached asynchronously"
    );
    assert!((c.score - (0.4 * 0.25 + 0.0 + 0.2 * 0.5 + 0.1)).abs() < 1e-12);
    assert!(!c.critical);
    // Sorted by score, highest first; ties by name.
    let names: Vec<&str> = r.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["a", "b", "c"]);

    // 0.7 exactly is critical; weights are applied from configuration.
    let only_sync = CriticalityConfig::from_json(
        r#"{"weights":{"share":0.0,"synchronous":0.7,"failure_propagates":0.3,"no_alternative_path":0.0},"critical_at":0.7}"#,
    )
    .unwrap();
    let r = score(&g, &v, &only_sync).unwrap();
    let b = by(&r, "b");
    assert!((b.score - (0.7 + 0.3 * 0.5)).abs() < 1e-12);
    let r = score(
        &g,
        &v,
        &CriticalityConfig::from_json(
            r#"{"weights":{"share":0.0,"synchronous":1.0,"failure_propagates":0.0,"no_alternative_path":0.0},"critical_at":1.0}"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        by(&r, "b").critical,
        "equal to the threshold counts as critical"
    );
    assert!(!by(&r, "c").critical);
}

#[test]
fn a_service_with_two_separate_routes_to_it_has_an_alternative_path() {
    use CallMode::Sync;
    // a -> b -> d and a -> c -> d: d can be reached two ways; b and c cannot.
    let v = view(
        "a",
        1,
        &[("a", 1), ("b", 1), ("c", 1), ("d", 1)],
        &[
            ("a", "b", Sync),
            ("a", "c", Sync),
            ("b", "d", Sync),
            ("c", "d", Sync),
        ],
    );
    let r = score(&empty_graph(), &v, &cfg()).unwrap();
    assert_eq!(by(&r, "d").inputs.no_alternative_path.value, 0.0);
    assert_eq!(by(&r, "b").inputs.no_alternative_path.value, 1.0);
    assert_eq!(by(&r, "c").inputs.no_alternative_path.value, 1.0);
    assert_eq!(
        by(&r, "a").inputs.no_alternative_path.value,
        1.0,
        "the entry"
    );
    // A chain has one route to its end.
    let v = view(
        "a",
        1,
        &[("a", 1), ("b", 1), ("c", 1)],
        &[("a", "b", Sync), ("b", "c", Sync)],
    );
    let r = score(&empty_graph(), &v, &cfg()).unwrap();
    assert_eq!(by(&r, "c").inputs.no_alternative_path.value, 1.0);
    // Every input says what it rests on.
    let d = by(
        &score(
            &empty_graph(),
            &view(
                "a",
                1,
                &[("a", 1), ("b", 1), ("c", 1), ("d", 1)],
                &[
                    ("a", "b", Sync),
                    ("a", "c", Sync),
                    ("b", "d", Sync),
                    ("c", "d", Sync),
                ],
            ),
            &cfg(),
        )
        .unwrap(),
        "d",
    )
    .clone();
    assert!(d.inputs.no_alternative_path.basis.contains('2'));
    assert!(!d.inputs.no_alternative_path.evidence.is_empty());
}

#[test]
fn an_empty_view_scores_nothing() {
    let r = score(&empty_graph(), &ServiceView::default(), &cfg()).unwrap();
    assert!(r.is_empty());
}

// ---------- the fixture ----------

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/otel-demo")
}

struct World {
    _dir: TempDir,
    engine: Arc<StageEngine>,
    sql: rusqlite::Connection,
}

/// The fixture through the topology and code stages, with everything the validator can check
/// verified (as the real flow does before approval).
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
    engine
        .create_run("run1", "p1", "journey:checkout", 1)
        .unwrap();
    let repo = root().join("repo");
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
    let mut sql = rusqlite::Connection::open(dir.path().join("w.db")).unwrap();
    telemetry::import::import_file(&mut sql, &root().join("traces.otlp.json")).unwrap();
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
    World {
        _dir: dir,
        engine,
        sql,
    }
}

fn fixture_scores(w: &World) -> Vec<ScoredService> {
    let v = project(
        w.engine.graph().as_ref(),
        &w.sql,
        "frontend POST /api/checkout",
        &ProjectionConfig::default(),
    )
    .unwrap();
    score(w.engine.graph().as_ref(), &v, &cfg()).unwrap()
}

#[test]
fn on_the_fixture_payment_is_critical_and_accounting_and_fraud_detection_are_not() {
    let w = world();
    let r = fixture_scores(&w);
    assert_eq!(r.len(), 11);

    let payment = by(&r, "payment");
    assert!(payment.critical, "{payment:?}");
    // 433 of 433 checkouts, a synchronous gRPC call, the error is returned by chargeCard and
    // PlaceOrder (nothing absorbs it), one route.
    assert_eq!(
        (
            payment.inputs.share.value,
            payment.inputs.synchronous.value,
            payment.inputs.failure_propagates.value,
            payment.inputs.no_alternative_path.value
        ),
        (1.0, 1.0, 1.0, 1.0)
    );
    assert!((payment.score - 1.0).abs() < 1e-12);

    for name in ["accounting", "fraud-detection"] {
        let s = by(&r, name);
        assert!(!s.critical, "{name}: {s:?}");
        assert!(s.score < 0.7, "{name}");
        assert_eq!(
            s.inputs.synchronous.value, 0.0,
            "{name}: reached through the queue"
        );
    }
    // Ranked: payment above the queue consumers.
    let pos = |n: &str| r.iter().position(|s| s.name == n).unwrap();
    assert!(pos("payment") < pos("accounting") && pos("payment") < pos("fraud-detection"));
    assert!(r.windows(2).all(|p| p[0].score >= p[1].score));
}

#[test]
fn every_score_carries_its_four_inputs_and_the_evidence_behind_each() {
    let w = world();
    let r = fixture_scores(&w);
    let payment = by(&r, "payment");
    for (label, i) in [
        ("share", &payment.inputs.share),
        ("synchronous", &payment.inputs.synchronous),
        ("failure_propagates", &payment.inputs.failure_propagates),
        ("no_alternative_path", &payment.inputs.no_alternative_path),
    ] {
        assert!(!i.basis.is_empty(), "{label} has no basis");
        assert!(!i.evidence.is_empty(), "{label} has no evidence");
    }
    assert!(payment.inputs.share.basis.contains("433"));
    // Propagation rests on the rules that read the code.
    assert!(
        payment
            .inputs
            .failure_propagates
            .evidence
            .iter()
            .any(|e| e.starts_with("evidence:rule:")),
        "{:?}",
        payment.inputs.failure_propagates.evidence
    );
    // The queue consumers have no code fact about their calls: unknown, and it says so.
    let acc = by(&r, "accounting");
    assert_eq!(acc.inputs.failure_propagates.value, 0.5);
    assert!(acc.inputs.failure_propagates.basis.contains("no code fact"));
}

#[test]
fn an_error_that_is_logged_or_ignored_does_not_propagate_but_any_returned_path_does() {
    let w = world();
    let r = fixture_scores(&w);
    // checkout -> email: the error is returned, then only logged by PlaceOrder.
    assert_eq!(by(&r, "email").inputs.failure_propagates.value, 0.0);
    assert!(
        by(&r, "email")
            .inputs
            .failure_propagates
            .basis
            .contains("logged")
    );
    // checkout -> cart: GetCart's error is returned (and EmptyCart's ignored): the worst case counts.
    assert_eq!(by(&r, "cart").inputs.failure_propagates.value, 1.0);
}

#[test]
fn only_verified_rules_are_read_and_nothing_is_written() {
    let w = world();
    let g = w.engine.graph();
    let all = |g: &dyn GraphStore| -> Vec<StoredFact> {
        [
            Status::Proposed,
            Status::Verified,
            Status::Approved,
            Status::Rejected,
        ]
        .into_iter()
        .flat_map(|s| g.list_by_status(s).unwrap())
        .collect()
    };
    let before = all(g.as_ref());
    let _ = fixture_scores(&w);
    assert_eq!(all(g.as_ref()), before, "scoring writes nothing");

    // R4: take the payment call's rules out of the readable set and the input becomes unknown.
    let rules: Vec<Id> = before
        .iter()
        .filter_map(|f| match f {
            StoredFact::Node(n)
                if n.kind == NodeKind::Rule
                    && n.id.as_str().starts_with("rule:checkout.call.payment.") =>
            {
                Some(n.id.clone())
            }
            _ => None,
        })
        .collect();
    assert!(!rules.is_empty());
    for id in rules {
        g.set_status(&FactKey::Node(id), Status::Proposed).unwrap();
    }
    let r = fixture_scores(&w);
    assert_eq!(by(&r, "payment").inputs.failure_propagates.value, 0.5);
}
