//! S3.2: OTLP JSON trace files into the `spans` table: one transaction per file, de-duplicated on
//! trace id + span id, malformed files rejected with a message naming the first bad record.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use rusqlite::Connection;
use serde_json::json;
use telemetry::import::{ImportError, import_bytes, import_file};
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

fn count(c: &Connection) -> i64 {
    c.query_row("SELECT COUNT(*) FROM spans", [], |r| r.get(0))
        .unwrap()
}

struct Row {
    trace: String,
    span: String,
    parent: Option<String>,
    service: String,
    name: String,
    kind: String,
    start: i64,
    end: i64,
    status: Option<String>,
    attributes: String,
    links: String,
}

const T1: &str = "0123456789abcdef0123456789abcdef";
const T2: &str = "fedcba9876543210fedcba9876543210";

fn span(trace: &str, id: &str, parent: &str, kind: i64) -> serde_json::Value {
    json!({
        "traceId": trace, "spanId": id, "parentSpanId": parent, "name": "op", "kind": kind,
        "startTimeUnixNano": "1000", "endTimeUnixNano": "2500",
        "attributes": [
            {"key": "rpc.system", "value": {"stringValue": "grpc"}},
            {"key": "retries", "value": {"intValue": "3"}},
            {"key": "ok", "value": {"boolValue": true}},
            {"key": "ratio", "value": {"doubleValue": 0.5}}
        ],
        "links": [{"traceId": T2, "spanId": "aaaaaaaaaaaaaaaa"}],
        "status": {"code": 2}
    })
}

fn doc(service: &str, spans: Vec<serde_json::Value>) -> Vec<u8> {
    json!({"resourceSpans": [{
        "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": service}}]},
        "scopeSpans": [{"spans": spans}]
    }]})
    .to_string()
    .into_bytes()
}

#[test]
fn spans_are_stored_with_their_fields() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let report = import_bytes(
        &mut c,
        &doc("checkout", vec![span(T1, "1111111111111111", "", 3)]),
        "t.json",
    )
    .unwrap();
    assert_eq!(
        (report.spans_in_file, report.inserted, report.duplicates),
        (1, 1, 0)
    );
    let sql = "SELECT trace_id, span_id, parent_span_id, service, name, kind, start_unix_nano, end_unix_nano, status_code, attributes_json, links_json FROM spans";
    let row = c
        .query_row(sql, [], |r| {
            Ok(Row {
                trace: r.get(0)?,
                span: r.get(1)?,
                parent: r.get(2)?,
                service: r.get(3)?,
                name: r.get(4)?,
                kind: r.get(5)?,
                start: r.get(6)?,
                end: r.get(7)?,
                status: r.get(8)?,
                attributes: r.get(9)?,
                links: r.get(10)?,
            })
        })
        .unwrap();
    assert_eq!(
        (
            row.trace.as_str(),
            row.span.as_str(),
            row.service.as_str(),
            row.name.as_str(),
            row.kind.as_str()
        ),
        (T1, "1111111111111111", "checkout", "op", "client")
    );
    assert_eq!(row.parent, None, "an empty parent id is no parent");
    assert_eq!((row.start, row.end), (1000, 2500));
    assert_eq!(row.status.as_deref(), Some("error"));
    let attrs: serde_json::Value = serde_json::from_str(&row.attributes).unwrap();
    assert_eq!(
        attrs,
        json!({"rpc.system": "grpc", "retries": 3, "ok": true, "ratio": 0.5})
    );
    let links: serde_json::Value = serde_json::from_str(&row.links).unwrap();
    assert_eq!(
        links,
        json!([{"trace_id": T2, "span_id": "aaaaaaaaaaaaaaaa"}])
    );
}

#[test]
fn kinds_and_statuses_accept_numbers_and_otlp_names() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let mut a = span(T1, "1111111111111111", "", 0);
    a["kind"] = json!("SPAN_KIND_SERVER");
    a["status"] = json!({"code": "STATUS_CODE_OK"});
    let mut b = span(T1, "2222222222222222", "", 0);
    b["kind"] = json!(5);
    b.as_object_mut().unwrap().remove("status");
    import_bytes(&mut c, &doc("s", vec![a, b]), "t.json").unwrap();
    let rows: Vec<(String, Option<String>)> = {
        let mut st = c
            .prepare("SELECT kind, status_code FROM spans ORDER BY span_id")
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(
        rows,
        [
            ("server".to_owned(), Some("ok".to_owned())),
            ("consumer".to_owned(), Some("unset".to_owned()))
        ]
    );
}

#[test]
fn importing_the_same_file_twice_changes_nothing() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let bytes = doc(
        "s",
        vec![
            span(T1, "1111111111111111", "", 2),
            span(T1, "2222222222222222", "1111111111111111", 3),
        ],
    );
    let first = import_bytes(&mut c, &bytes, "t.json").unwrap();
    let snapshot: Vec<String> = {
        let mut st = c
            .prepare("SELECT trace_id || span_id || name || attributes_json FROM spans ORDER BY 1")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let second = import_bytes(&mut c, &bytes, "t.json").unwrap();
    assert_eq!((first.inserted, first.duplicates), (2, 0));
    assert_eq!((second.inserted, second.duplicates), (0, 2));
    assert_eq!(count(&c), 2);
    let after: Vec<String> = {
        let mut st = c
            .prepare("SELECT trace_id || span_id || name || attributes_json FROM spans ORDER BY 1")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(snapshot, after);
}

#[test]
fn a_span_repeated_inside_one_file_is_stored_once() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let s = span(T1, "1111111111111111", "", 2);
    let r = import_bytes(&mut c, &doc("s", vec![s.clone(), s]), "t.json").unwrap();
    assert_eq!((r.spans_in_file, r.inserted, r.duplicates), (2, 1, 1));
}

#[test]
fn a_malformed_file_is_rejected_naming_the_first_bad_record_and_stores_nothing() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let mut bad_trace = span(T1, "2222222222222222", "", 2);
    bad_trace["traceId"] = json!("not-hex");
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (doc("s", vec![span(T1, "1111111111111111", "", 2), bad_trace.clone(), span("zz", "3", "", 2)]), "resourceSpans[0].scopeSpans[0].spans[1]"),
        (doc("s", vec![{ let mut s = span(T1, "1111111111111111", "", 2); s["spanId"] = json!("short"); s }]), "spanId"),
        (doc("s", vec![{ let mut s = span(T1, "1111111111111111", "", 2); s["endTimeUnixNano"] = json!("10"); s }]), "ends before it starts"),
        (doc("s", vec![{ let mut s = span(T1, "1111111111111111", "", 2); s["kind"] = json!(9); s }]), "kind"),
        (doc("s", vec![{ let mut s = span(T1, "1111111111111111", "", 2); s["name"] = json!(""); s }]), "name"),
        (doc("s", vec![{ let mut s = span(T1, "1111111111111111", "", 2); s["startTimeUnixNano"] = json!("abc"); s }]), "startTimeUnixNano"),
        (json!({"resourceSpans": [{"resource": {"attributes": []}, "scopeSpans": [{"spans": [span(T1, "1111111111111111", "", 2)]}]}]}).to_string().into_bytes(), "service.name"),
        (json!({"nothing": 1}).to_string().into_bytes(), "resourceSpans"),
    ];
    for (bytes, needle) in cases {
        let err = import_bytes(&mut c, &bytes, "bad.json").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(needle), "{needle}: {msg}");
        assert!(msg.contains("bad.json"), "{msg}");
        assert_eq!(count(&c), 0, "nothing is kept from a rejected file: {msg}");
    }
    // The first bad record is the one named, not a later one.
    let err = import_bytes(
        &mut c,
        &doc(
            "s",
            vec![
                span(T1, "1111111111111111", "", 2),
                bad_trace,
                span("zz", "3", "", 2),
            ],
        ),
        "bad.json",
    )
    .unwrap_err();
    assert!(
        matches!(&err, ImportError::Record { path, .. } if path.ends_with("spans[1]")),
        "{err}"
    );
}

#[test]
fn text_that_is_not_json_reports_where() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let err = import_bytes(&mut c, b"{\"resourceSpans\": [\n  {oops}\n]}", "x.json").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("x.json") && msg.contains("line 2"), "{msg}");
    assert_eq!(count(&c), 0);
}

#[test]
fn a_database_failure_part_way_leaves_nothing_behind() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    c.execute_batch(
        "CREATE TRIGGER boom BEFORE INSERT ON spans WHEN NEW.span_id = '3333333333333333' BEGIN SELECT RAISE(ABORT, 'disk on fire'); END;",
    )
    .unwrap();
    let bytes = doc(
        "s",
        vec![
            span(T1, "1111111111111111", "", 2),
            span(T1, "2222222222222222", "", 2),
            span(T1, "3333333333333333", "", 2),
            span(T1, "4444444444444444", "", 2),
        ],
    );
    let err = import_bytes(&mut c, &bytes, "t.json").unwrap_err();
    assert!(matches!(err, ImportError::Db { .. }), "{err}");
    assert!(err.to_string().contains("disk on fire"));
    assert_eq!(count(&c), 0, "one transaction per file");
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/otel-demo/traces.otlp.json")
}

#[test]
fn the_recorded_fixture_imports_completely_and_a_second_import_adds_nothing() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    // Independent count: unique (trace, span) pairs read straight from the JSON.
    let text = std::fs::read_to_string(fixture()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let mut keys = std::collections::BTreeSet::new();
    let mut total = 0u64;
    for rs in v["resourceSpans"].as_array().unwrap() {
        for ss in rs["scopeSpans"].as_array().unwrap() {
            for sp in ss["spans"].as_array().unwrap() {
                total += 1;
                keys.insert((
                    sp["traceId"].as_str().unwrap().to_owned(),
                    sp["spanId"].as_str().unwrap().to_owned(),
                ));
            }
        }
    }
    drop(v);
    drop(text);
    let first = import_file(&mut c, &fixture()).unwrap();
    assert_eq!(first.spans_in_file, total);
    assert_eq!(first.inserted, keys.len() as u64);
    assert_eq!(count(&c) as usize, keys.len());
    let second = import_file(&mut c, &fixture()).unwrap();
    assert_eq!(second.inserted, 0);
    assert_eq!(count(&c) as usize, keys.len());
    // The real data has what later stories need: the checkout journeys and the queue links.
    let checkout: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM spans WHERE service='checkout' AND kind='server'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(checkout >= 200, "{checkout}");
    let linked: i64 = c.query_row("SELECT COUNT(*) FROM spans WHERE kind='consumer' AND links_json IS NOT NULL AND links_json != '[]'", [], |r| r.get(0)).unwrap();
    assert!(linked > 0, "consumer spans carry links");
}

#[test]
fn a_missing_file_is_an_error_naming_it() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let err = import_file(&mut c, &dir.path().join("nope.json")).unwrap_err();
    assert!(matches!(err, ImportError::Io { .. }));
    assert!(err.to_string().contains("nope.json"));
}

#[test]
fn wrong_types_name_their_record_just_like_wrong_values() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let good = || span(T1, "1111111111111111", "", 2);
    let with = |f: &dyn Fn(&mut serde_json::Value)| {
        let mut s = span(T1, "2222222222222222", "", 2);
        f(&mut s);
        s
    };
    let cases: Vec<(serde_json::Value, &str)> = vec![
        (with(&|s| s["name"] = json!(5)), "`name` must be a string"),
        (
            with(&|s| s["traceId"] = json!(5)),
            "`traceId` must be a string",
        ),
        (
            with(&|s| s["attributes"] = json!({"a": 1})),
            "`attributes` must be an array",
        ),
        (with(&|s| s["attributes"] = json!([5])), "attributes[0]"),
        (
            with(&|s| s["links"] = json!("x")),
            "`links` must be an array",
        ),
        (with(&|s| s["kind"] = json!(true)), "`kind`"),
        (json!("not a span"), "a span must be an object"),
    ];
    for (bad, needle) in cases {
        let err = import_bytes(&mut c, &doc("s", vec![good(), bad]), "t.json").unwrap_err();
        assert!(
            matches!(&err, ImportError::Record { path, .. } if path.ends_with("spans[1]")),
            "{needle}: {err}"
        );
        assert!(err.to_string().contains(needle), "{needle}: {err}");
    }
    // Structural wrong types, above the spans.
    for (bytes, path) in [
        (json!({"resourceSpans": {}}), "resourceSpans"),
        (json!({"resourceSpans": [5]}), "resourceSpans[0]"),
        (
            json!({"resourceSpans": [{"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "s"}}]}, "scopeSpans": [{"spans": {}}]}]}),
            "resourceSpans[0].scopeSpans[0]",
        ),
        (
            json!({"resourceSpans": [{"resource": {"attributes": {}}}]}),
            "resourceSpans[0].resource",
        ),
        (json!([]), "resourceSpans"),
    ] {
        let err = import_bytes(&mut c, bytes.to_string().as_bytes(), "t.json").unwrap_err();
        assert!(
            matches!(&err, ImportError::Record { path: p, .. } if p.starts_with(path)),
            "{path}: {err}"
        );
    }
    assert_eq!(count(&c), 0);
}

#[test]
fn the_first_bad_record_is_reported_whatever_kind_of_fault_it_is() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let mut value_fault = span(T1, "2222222222222222", "", 2);
    value_fault["spanId"] = json!("nothex");
    let mut type_fault = span(T1, "3333333333333333", "", 2);
    type_fault["name"] = json!(5);
    // A value fault at 1 and a type fault at 3: the earlier one is named.
    let err = import_bytes(
        &mut c,
        &doc(
            "s",
            vec![
                span(T1, "1111111111111111", "", 2),
                value_fault.clone(),
                span(T1, "5555555555555555", "", 2),
                type_fault.clone(),
            ],
        ),
        "t.json",
    )
    .unwrap_err();
    assert!(
        matches!(&err, ImportError::Record { path, .. } if path.ends_with("spans[1]")),
        "{err}"
    );
    // And the other way round.
    let err = import_bytes(
        &mut c,
        &doc(
            "s",
            vec![
                span(T1, "1111111111111111", "", 2),
                type_fault,
                span(T1, "5555555555555555", "", 2),
                value_fault,
            ],
        ),
        "t.json",
    )
    .unwrap_err();
    assert!(
        matches!(&err, ImportError::Record { path, .. } if path.ends_with("spans[1]")),
        "{err}"
    );
}

#[test]
fn all_zero_ids_are_invalid_and_a_zero_parent_means_no_parent() {
    let dir = TempDir::new().unwrap();
    let mut c = db(&dir);
    let zero_trace = "0".repeat(32);
    let zero_span = "0".repeat(16);
    for bad in [
        span(&zero_trace, "1111111111111111", "", 2),
        span(T1, &zero_span, "", 2),
    ] {
        let err = import_bytes(&mut c, &doc("s", vec![bad]), "t.json").unwrap_err();
        assert!(err.to_string().contains("all zeros"), "{err}");
    }
    import_bytes(
        &mut c,
        &doc("s", vec![span(T1, "1111111111111111", &zero_span, 2)]),
        "t.json",
    )
    .unwrap();
    let parent: Option<String> = c
        .query_row("SELECT parent_span_id FROM spans", [], |r| r.get(0))
        .unwrap();
    assert_eq!(parent, None);
}
