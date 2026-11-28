//! S3.4: call edges derived from traces: cross-service parent-child spans are synchronous calls,
//! queue consumers joined to their producer by span links are asynchronous ones (R3, R5: trace is
//! the strongest source).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use rusqlite::Connection;
use serde_json::{Value, json};
use sre_core::{CallMode, EvidenceLocator, Fact, Source, Stage, Status, Timestamp};
use telemetry::import::{import_bytes, import_file};
use telemetry::topology::derive;
use tempfile::TempDir;

const NOW: Timestamp = Timestamp(1_764_345_600_000);

fn db(dir: &TempDir) -> Connection {
    open_with(
        &StoreFiles {
            db: &dir.path().join("w.db"),
            graph: None,
            backup_dir: &dir.path().join("b"),
        },
        MIGRATIONS,
        "20261128T000000Z",
    )
    .unwrap()
}

fn trace(n: u8) -> String {
    format!("{n:032x}")
}
fn sid(n: u32) -> String {
    format!("{n:016x}")
}

fn attr(k: &str, v: &str) -> Value {
    json!({"key": k, "value": {"stringValue": v}})
}

#[allow(clippy::too_many_arguments)]
fn span(
    t: u8,
    id: u32,
    parent: Option<u32>,
    name: &str,
    kind: u8,
    attrs: Vec<Value>,
    links: Vec<(u8, u32)>,
) -> Value {
    json!({
        "traceId": trace(t), "spanId": sid(id), "parentSpanId": parent.map(sid).unwrap_or_default(),
        "name": name, "kind": kind, "startTimeUnixNano": "1", "endTimeUnixNano": "2",
        "attributes": attrs,
        "links": links.into_iter().map(|(t, s)| json!({"traceId": trace(t), "spanId": sid(s)})).collect::<Vec<_>>()
    })
}

fn load(c: &mut Connection, services: &[(&str, Vec<Value>)]) {
    let rs: Vec<Value> = services
        .iter()
        .map(|(name, spans)| {
            json!({"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": name}}]},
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

fn edges(c: &Connection) -> BTreeMap<(String, String), (String, CallMode, u64)> {
    derive(c, NOW)
        .unwrap()
        .calls
        .into_iter()
        .map(|d| {
            let c = d.calls;
            (
                (
                    c.from.as_str().trim_start_matches("service:").to_owned(),
                    c.to.as_str().trim_start_matches("service:").to_owned(),
                ),
                (c.protocol, c.mode, c.call_count.unwrap()),
            )
        })
        .collect()
}

#[test]
fn a_client_span_with_a_server_child_in_another_service_is_a_synchronous_call() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    load(
        &mut c,
        &[
            (
                "a",
                vec![
                    span(1, 1, None, "in", 2, vec![], vec![]),
                    span(
                        1,
                        2,
                        Some(1),
                        "call b",
                        3,
                        vec![attr("rpc.system.name", "grpc")],
                        vec![],
                    ),
                    span(2, 11, None, "in", 2, vec![], vec![]),
                    span(
                        2,
                        12,
                        Some(11),
                        "call b",
                        3,
                        vec![attr("rpc.system.name", "grpc")],
                        vec![],
                    ),
                    // A client span whose child is in the SAME service is not a cross-service call.
                    span(2, 13, Some(11), "self", 3, vec![], vec![]),
                    span(2, 14, Some(13), "inner", 2, vec![], vec![]),
                ],
            ),
            (
                "b",
                vec![
                    span(1, 3, Some(2), "handle", 2, vec![], vec![]),
                    span(2, 15, Some(12), "handle", 2, vec![], vec![]),
                ],
            ),
        ],
    );
    let e = edges(&c);
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(
        e[&("a".into(), "b".into())],
        ("grpc".to_owned(), CallMode::Sync, 2)
    );
}

#[test]
fn the_protocol_comes_from_the_client_span_attributes() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let case = |t: u8, attrs: Vec<Value>| -> (Vec<Value>, Vec<Value>) {
        (
            vec![
                span(t, 1, None, "in", 2, vec![], vec![]),
                span(t, 2, Some(1), "out", 3, attrs, vec![]),
            ],
            vec![span(t, 3, Some(2), "handle", 2, vec![], vec![])],
        )
    };
    let mut a_spans = vec![];
    let mut resources: Vec<(String, Vec<Value>)> = vec![];
    for (i, (target, attrs)) in [
        ("g1", vec![attr("rpc.system.name", "grpc")]),
        ("g2", vec![attr("rpc.system", "grpc")]),
        ("h1", vec![attr("http.request.method", "POST")]),
        ("h2", vec![attr("http.method", "GET")]),
        ("d1", vec![attr("db.system", "redis")]),
        ("m1", vec![attr("messaging.system", "rabbitmq")]),
        ("u1", vec![]),
    ]
    .into_iter()
    .enumerate()
    {
        let (mine, theirs) = case(i as u8 + 1, attrs);
        a_spans.extend(mine);
        resources.push((target.to_owned(), theirs));
    }
    let mut all: Vec<(&str, Vec<Value>)> = vec![("a", a_spans)];
    for (n, s) in &resources {
        all.push((n.as_str(), s.clone()));
    }
    load(&mut c, &all);
    let e = edges(&c);
    let proto = |to: &str| e[&("a".to_owned(), to.to_owned())].0.clone();
    assert_eq!(proto("g1"), "grpc");
    assert_eq!(proto("g2"), "grpc");
    assert_eq!(proto("h1"), "http");
    assert_eq!(proto("h2"), "http");
    assert_eq!(proto("d1"), "redis");
    assert_eq!(proto("m1"), "rabbitmq");
    assert_eq!(proto("u1"), "unknown");
}

#[test]
fn a_consumer_linked_to_a_producer_is_an_asynchronous_call_from_the_producer() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let pub_attrs = vec![
        attr("messaging.system", "kafka"),
        attr("messaging.destination.name", "orders"),
    ];
    load(
        &mut c,
        &[
            (
                "producer",
                vec![
                    span(1, 1, None, "in", 2, vec![], vec![]),
                    span(
                        1,
                        2,
                        Some(1),
                        "publish orders",
                        4,
                        pub_attrs.clone(),
                        vec![],
                    ),
                    span(2, 3, None, "publish orders", 4, pub_attrs, vec![]),
                ],
            ),
            (
                "consumer",
                vec![
                    span(10, 21, None, "receive orders", 5, vec![], vec![(1, 2)]),
                    span(11, 22, None, "receive orders", 5, vec![], vec![(2, 3)]),
                    // Two links to one producer service still count the message once.
                    span(
                        12,
                        23,
                        None,
                        "receive orders",
                        5,
                        vec![],
                        vec![(1, 2), (2, 3)],
                    ),
                    // A link to a span that is not stored cannot be attributed.
                    span(13, 24, None, "receive orders", 5, vec![], vec![(99, 99)]),
                    // No links at all.
                    span(14, 25, None, "receive orders", 5, vec![], vec![]),
                ],
            ),
            (
                "selfish",
                vec![
                    span(
                        20,
                        31,
                        None,
                        "publish t",
                        4,
                        vec![attr("messaging.system", "kafka")],
                        vec![],
                    ),
                    span(21, 32, None, "receive t", 5, vec![], vec![(20, 31)]),
                ],
            ),
        ],
    );
    let d = derive(&c, NOW).unwrap();
    let e = edges(&c);
    assert_eq!(
        e[&("producer".into(), "consumer".into())],
        ("kafka".to_owned(), CallMode::Async, 3)
    );
    assert!(
        !e.contains_key(&("selfish".to_owned(), "selfish".to_owned())),
        "no self calls"
    );
    assert_eq!(
        d.unattributed_consumers, 2,
        "one dangling link and one with no link"
    );
}

#[test]
fn every_derived_fact_is_a_trace_fact_with_evidence_that_exists() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    load(
        &mut c,
        &[
            (
                "a",
                vec![
                    span(1, 1, None, "in", 2, vec![], vec![]),
                    span(
                        1,
                        2,
                        Some(1),
                        "out",
                        3,
                        vec![attr("rpc.system.name", "grpc")],
                        vec![],
                    ),
                ],
            ),
            ("b", vec![span(1, 3, Some(2), "handle", 2, vec![], vec![])]),
        ],
    );
    let d = derive(&c, NOW).unwrap();
    let names: Vec<&str> = d.services.iter().map(|s| s.service.name.as_str()).collect();
    assert_eq!(names, ["a", "b"], "every observed service, in name order");
    let exists = |t: &str, s: &str| -> bool {
        c.query_row(
            "SELECT EXISTS (SELECT 1 FROM spans WHERE trace_id=?1 AND span_id=?2)",
            [t, s],
            |r| r.get(0),
        )
        .unwrap()
    };
    for s in &d.services {
        let e = s.service.envelope();
        assert_eq!(
            (e.source, e.stage, e.status),
            (Source::Trace, Stage::Topology, Status::Proposed)
        );
        assert_eq!(e.evidence_ref.as_str(), s.evidence.id.as_str());
        let EvidenceLocator::Trace { trace_id, span_id } = &s.evidence.locator else {
            panic!()
        };
        assert!(exists(trace_id, span_id));
    }
    let call = &d.calls[0];
    let e = call.calls.envelope();
    assert_eq!(
        (e.source, e.stage, e.status, e.created_at),
        (Source::Trace, Stage::Topology, Status::Proposed, NOW)
    );
    assert_eq!(
        (call.calls.from.as_str(), call.calls.to.as_str()),
        ("service:a", "service:b")
    );
    let EvidenceLocator::Trace { trace_id, span_id } = &call.evidence.locator else {
        panic!()
    };
    assert!(exists(trace_id, span_id));
    // The evidence span is one of the spans that made the edge: the client span.
    assert_eq!(
        (trace_id.as_str(), span_id.as_str()),
        (trace(1).as_str(), sid(2).as_str())
    );
}

#[test]
fn confidence_grows_with_how_often_the_call_was_seen() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let mut a = vec![];
    let mut b = vec![];
    // 12 calls a->b, 1 call a->c.
    for i in 0..12u8 {
        a.push(span(i + 1, 1, None, "in", 2, vec![], vec![]));
        a.push(span(i + 1, 2, Some(1), "out", 3, vec![], vec![]));
        b.push(span(i + 1, 3, Some(2), "h", 2, vec![], vec![]));
    }
    a.push(span(50, 1, None, "in", 2, vec![], vec![]));
    a.push(span(50, 2, Some(1), "out", 3, vec![], vec![]));
    let cc = vec![span(50, 3, Some(2), "h", 2, vec![], vec![])];
    load(&mut c, &[("a", a), ("b", b), ("c", cc)]);
    let d = derive(&c, NOW).unwrap();
    let conf = |to: &str| {
        d.calls
            .iter()
            .find(|x| x.calls.to.as_str() == to)
            .unwrap()
            .calls
            .envelope()
            .confidence
            .get()
    };
    assert!(
        conf("service:b") > conf("service:c"),
        "{} vs {}",
        conf("service:b"),
        conf("service:c")
    );
    assert!(conf("service:c") > 0.0 && conf("service:b") <= 1.0);
}

#[test]
fn attribute_values_beyond_the_allowlist_never_reach_a_fact() {
    // R12: spans carry credentials in URLs, headers and SQL. Only protocol-naming attributes are read.
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let secret = "SECRETTOKEN123";
    load(
        &mut c,
        &[
            (
                "a",
                vec![
                    span(1, 1, None, "in", 2, vec![], vec![]),
                    span(
                        1,
                        2,
                        Some(1),
                        "out",
                        3,
                        vec![
                            attr("rpc.system.name", "grpc"),
                            attr("url.full", &format!("http://u:{secret}@b/x")),
                            attr(
                                "http.request.header.authorization",
                                &format!("Bearer {secret}"),
                            ),
                            attr("db.statement", &format!("select '{secret}'")),
                        ],
                        vec![],
                    ),
                ],
            ),
            (
                "b",
                vec![span(
                    1,
                    3,
                    Some(2),
                    "handle",
                    2,
                    vec![attr("http.target", secret)],
                    vec![],
                )],
            ),
        ],
    );
    let d = derive(&c, NOW).unwrap();
    assert!(!format!("{d:?}").contains(secret));
    assert_eq!(d.calls.len(), 1);
}

#[test]
fn an_empty_span_store_gives_an_empty_topology() {
    let dir = TempDir::new().unwrap();
    let c = db(&dir);
    let d = derive(&c, NOW).unwrap();
    assert!(d.services.is_empty() && d.calls.is_empty());
    assert_eq!(d.unattributed_consumers, 0);
}

#[test]
fn derivation_is_deterministic_and_repeating_it_changes_nothing() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    load(
        &mut c,
        &[
            (
                "a",
                vec![
                    span(1, 1, None, "in", 2, vec![], vec![]),
                    span(1, 2, Some(1), "out", 3, vec![], vec![]),
                ],
            ),
            ("b", vec![span(1, 3, Some(2), "h", 2, vec![], vec![])]),
        ],
    );
    assert_eq!(derive(&c, NOW).unwrap(), derive(&c, NOW).unwrap());
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/otel-demo/traces.otlp.json")
}

#[test]
fn on_the_fixture_the_key_edges_are_found_with_the_right_protocol_and_mode() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    import_file(&mut c, &fixture()).unwrap();
    let d = derive(&c, NOW).unwrap();
    let key: serde_yaml_ng::Value = serde_yaml_ng::from_str(
        &std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/otel-demo/answer-key.yaml"),
        )
        .unwrap(),
    )
    .unwrap();
    let found: BTreeMap<(String, String), (String, CallMode, u64)> = edges(&c);

    // Synchronous edges: each one the key lists, with the key's protocol.
    for e in key["edges"]["sync"].as_sequence().unwrap() {
        let (from, to, proto) = (
            e["from"].as_str().unwrap(),
            e["to"].as_str().unwrap(),
            e["protocol"].as_str().unwrap(),
        );
        let got = found
            .get(&(from.to_owned(), to.to_owned()))
            .unwrap_or_else(|| panic!("{from} -> {to} not derived; got {:?}", found.keys()));
        assert_eq!(got.1, CallMode::Sync, "{from} -> {to}");
        assert_eq!(got.0, proto, "{from} -> {to}");
    }
    // Exact counts, checked independently against the raw trace file by the reviewer.
    for ((from, to), count) in [
        (("frontend", "checkout"), 433),
        (("checkout", "payment"), 433),
        (("checkout", "cart"), 832),
        (("checkout", "currency"), 1249),
        (("checkout", "product-catalog"), 816),
        (("checkout", "shipping"), 832),
        (("checkout", "email"), 399),
        (("shipping", "quote"), 433),
    ] {
        assert_eq!(
            found[&(from.to_owned(), to.to_owned())].2,
            count,
            "{from} -> {to}"
        );
    }
    assert_eq!(found[&("checkout".into(), "accounting".into())].2, 779);
    assert_eq!(found[&("checkout".into(), "fraud-detection".into())].2, 638);
    // checkout -> payment, called once per checkout, is synchronous gRPC.
    assert_eq!(found[&("checkout".into(), "payment".into())].0, "grpc");
    assert_eq!(
        found[&("checkout".into(), "payment".into())].1,
        CallMode::Sync
    );

    // The queue: the producer's consumers are asynchronous kafka calls.
    let producer = key["edges"]["async"]["producer"].as_str().unwrap();
    for consumer in key["edges"]["async"]["consumers"].as_sequence().unwrap() {
        let consumer = consumer.as_str().unwrap();
        let got = found
            .get(&(producer.to_owned(), consumer.to_owned()))
            .unwrap_or_else(|| panic!("{producer} -> {consumer}"));
        assert_eq!(
            (got.0.as_str(), got.1),
            (
                key["edges"]["async"]["queue"].as_str().unwrap(),
                CallMode::Async
            )
        );
    }
    // Every service the key names is a service in the derived graph.
    let names: Vec<&str> = d.services.iter().map(|s| s.service.name.as_str()).collect();
    for s in key["services"].as_sequence().unwrap() {
        assert!(names.contains(&s.as_str().unwrap()), "{s:?}");
    }
    // Some queue messages cannot be tied to a producer; that is reported, not guessed.
    assert_eq!(
        d.unattributed_consumers, 307,
        "306 fraud-detection and 1 accounting consumer span carry no link"
    );
}

#[test]
fn a_protocol_value_that_is_not_a_plain_name_becomes_unknown() {
    // R12: protocol names are copied from span attributes, so only short plain names pass.
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    load(
        &mut c,
        &[
            (
                "a",
                vec![
                    span(1, 1, None, "in", 2, vec![], vec![]),
                    span(
                        1,
                        2,
                        Some(1),
                        "out",
                        3,
                        vec![attr("db.system", "Bearer SECRETTOKEN123 with spaces")],
                        vec![],
                    ),
                ],
            ),
            ("b", vec![span(1, 3, Some(2), "h", 2, vec![], vec![])]),
        ],
    );
    let d = derive(&c, NOW).unwrap();
    assert_eq!(d.calls[0].calls.protocol, "unknown");
    assert!(!format!("{d:?}").contains("SECRETTOKEN123"));
}

#[test]
fn a_service_and_an_edge_citing_the_same_span_get_different_evidence_ids() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    // Service a's first span (1,1) is also the client span of the edge a->b.
    load(
        &mut c,
        &[
            ("a", vec![span(1, 1, None, "out", 3, vec![], vec![])]),
            ("b", vec![span(1, 3, Some(1), "h", 2, vec![], vec![])]),
        ],
    );
    let d = derive(&c, NOW).unwrap();
    let mut ids: Vec<&str> = d.services.iter().map(|s| s.evidence.id.as_str()).collect();
    ids.extend(d.calls.iter().map(|x| x.evidence.id.as_str()));
    let unique: std::collections::BTreeSet<&&str> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "{ids:?}");
}

#[test]
fn a_consumer_linked_to_producers_in_two_services_gives_an_edge_from_each() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let attrs = vec![attr("messaging.system", "kafka")];
    load(
        &mut c,
        &[
            (
                "p1",
                vec![span(1, 1, None, "pub", 4, attrs.clone(), vec![])],
            ),
            ("p2", vec![span(2, 2, None, "pub", 4, attrs, vec![])]),
            (
                "c",
                vec![span(3, 3, None, "recv", 5, vec![], vec![(1, 1), (2, 2)])],
            ),
        ],
    );
    let e = edges(&c);
    assert_eq!(e[&("p1".into(), "c".into())].2, 1);
    assert_eq!(e[&("p2".into(), "c".into())].2, 1);
}
