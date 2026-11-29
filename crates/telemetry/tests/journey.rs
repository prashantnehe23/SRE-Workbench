//! S5.1 (telemetry half): which services and calls the traces that pass a journey's entry point
//! touch. A query over stored spans, no model (R3).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use rusqlite::Connection;
use serde_json::{Value, json};
use telemetry::import::{import_bytes, import_file};
use telemetry::journey::{EntryPoint, scan};
use tempfile::TempDir;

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

/// (trace, span, parent, name, kind, links)
type Sp = (u8, u32, Option<u32>, &'static str, u8, Vec<(u8, u32)>);

fn sp(t: u8, id: u32, parent: Option<u32>, name: &'static str, kind: u8) -> Sp {
    (t, id, parent, name, kind, vec![])
}

fn load(c: &mut Connection, services: &[(&str, Vec<Sp>)]) {
    let rs: Vec<Value> = services
        .iter()
        .map(|(svc, spans)| {
            let spans: Vec<Value> = spans
                .iter()
                .map(|(t, id, parent, name, kind, links)| {
                    json!({
                        "traceId": trace(*t), "spanId": sid(*id),
                        "parentSpanId": parent.map(sid).unwrap_or_default(),
                        "name": name, "kind": kind,
                        "startTimeUnixNano": "1", "endTimeUnixNano": "2",
                        "links": links.iter().map(|(t, s)| json!({"traceId": trace(*t), "spanId": sid(*s)})).collect::<Vec<_>>()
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

const ENTRY: &str = "web POST /buy";

#[test]
fn the_entry_point_is_a_service_then_a_span_name() {
    let e = EntryPoint::parse("frontend POST /api/checkout").unwrap();
    assert_eq!(
        (e.service.as_str(), e.span_name.as_str()),
        ("frontend", "POST /api/checkout")
    );
    assert!(EntryPoint::parse("").is_err());
    assert!(EntryPoint::parse("frontend").is_err(), "no span name");
    assert!(EntryPoint::parse("   frontend   ").is_err());
}

#[test]
fn only_traces_through_the_entry_point_count_and_only_what_it_reaches() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    load(
        &mut c,
        &[
            // Trace 1 starts at the entry point (web) and calls api. Trace 2 passes through api
            // too but never touches the entry point; it also calls billing, which the journey does not use.
            (
                "web",
                vec![
                    sp(1, 1, None, "POST /buy", 2),
                    sp(1, 2, Some(1), "call api", 3),
                    sp(2, 20, None, "GET /other", 2),
                    sp(2, 21, Some(20), "call billing", 3),
                ],
            ),
            ("api", vec![sp(1, 3, Some(2), "handle", 2)]),
            ("billing", vec![sp(2, 22, Some(21), "handle", 2)]),
        ],
    );
    let r = scan(&c, &EntryPoint::parse(ENTRY).unwrap()).unwrap();
    assert_eq!(r.traces, 1);
    assert_eq!(
        r.services.keys().map(String::as_str).collect::<Vec<_>>(),
        ["api", "web"]
    );
    assert_eq!(
        r.calls.keys().cloned().collect::<Vec<_>>(),
        [("web".to_owned(), "api".to_owned())]
    );
}

#[test]
fn what_calls_the_entry_point_is_not_part_of_the_journey() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    load(
        &mut c,
        &[
            (
                "proxy",
                vec![sp(1, 1, None, "ingress", 2), sp(1, 2, Some(1), "to web", 3)],
            ),
            (
                "web",
                vec![
                    sp(1, 3, Some(2), "POST /buy", 2),
                    sp(1, 4, Some(3), "call api", 3),
                ],
            ),
            ("api", vec![sp(1, 5, Some(4), "handle", 2)]),
        ],
    );
    let r = scan(&c, &EntryPoint::parse(ENTRY).unwrap()).unwrap();
    assert_eq!(
        r.services.keys().map(String::as_str).collect::<Vec<_>>(),
        ["api", "web"]
    );
    assert!(
        !r.calls
            .contains_key(&("proxy".to_owned(), "web".to_owned()))
    );
}

#[test]
fn a_service_counts_once_per_trace_however_often_it_is_called() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    load(
        &mut c,
        &[
            (
                "web",
                vec![
                    sp(1, 1, None, "POST /buy", 2),
                    sp(1, 2, Some(1), "a", 3),
                    sp(1, 3, Some(1), "b", 3),
                    sp(2, 10, None, "POST /buy", 2),
                    sp(2, 11, Some(10), "a", 3),
                    // a second entry span in the same trace must not double the trace
                    sp(2, 12, Some(11), "POST /buy", 2),
                ],
            ),
            (
                "api",
                vec![
                    sp(1, 4, Some(2), "h", 2),
                    sp(1, 5, Some(3), "h", 2),
                    sp(2, 13, Some(11), "h", 2),
                ],
            ),
        ],
    );
    let r = scan(&c, &EntryPoint::parse(ENTRY).unwrap()).unwrap();
    assert_eq!(r.traces, 2);
    assert_eq!(r.services["api"], 2);
    assert_eq!(r.services["web"], 2);
    assert_eq!(r.calls[&("web".to_owned(), "api".to_owned())], 2);
}

#[test]
fn a_consumer_in_another_trace_is_reached_through_its_link_to_the_producer() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let mut consumer = sp(9, 90, None, "order-consumed", 5);
    consumer.5 = vec![(1, 2)];
    load(
        &mut c,
        &[
            (
                "web",
                vec![
                    sp(1, 1, None, "POST /buy", 2),
                    sp(1, 2, Some(1), "publish", 4),
                ],
            ),
            ("ledger", vec![consumer]),
            // A consumer that links to nothing on this journey must stay out.
            ("stranger", vec![sp(8, 80, None, "other", 5)]),
        ],
    );
    let r = scan(&c, &EntryPoint::parse(ENTRY).unwrap()).unwrap();
    assert_eq!(
        r.services.keys().map(String::as_str).collect::<Vec<_>>(),
        ["ledger", "web"]
    );
    assert_eq!(r.services["ledger"], 1, "counted for the producer's trace");
    assert_eq!(
        r.calls.keys().cloned().collect::<Vec<_>>(),
        [("web".to_owned(), "ledger".to_owned())]
    );
}

#[test]
fn no_trace_through_the_entry_point_gives_an_empty_result() {
    let dir = TempDir::new().unwrap();
    let c = db(&dir);
    let r = scan(&c, &EntryPoint::parse(ENTRY).unwrap()).unwrap();
    assert_eq!((r.traces, r.services.len(), r.calls.len()), (0, 0, 0));
}

#[test]
fn on_the_fixture_the_checkout_traces_reach_the_answer_keys_services_and_flagd() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    import_file(
        &mut c,
        &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/otel-demo/traces.otlp.json"),
    )
    .unwrap();
    let r = scan(
        &c,
        &EntryPoint::parse("frontend POST /api/checkout").unwrap(),
    )
    .unwrap();
    assert_eq!(r.traces, 433);
    let mut names: Vec<&str> = r.services.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "accounting",
            "cart",
            "checkout",
            "currency",
            "email",
            "flagd",
            "fraud-detection",
            "frontend",
            "payment",
            "product-catalog",
            "quote",
            "shipping",
        ]
    );
    // Not on the journey: the load generator and the proxy sit above the entry point.
    assert!(!r.services.contains_key("load-generator"));
    assert!(!r.services.contains_key("frontend-proxy"));
    assert_eq!(r.services["payment"], 433);
    assert!(r.calls.contains_key(&("checkout".into(), "payment".into())));
    assert!(
        r.calls
            .contains_key(&("checkout".into(), "accounting".into()))
    );
}
