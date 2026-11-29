//! S7.3: the instrumentation plan. For each SLI: whether the spans in the store can compute it,
//! naming them, or what to add and where. Worked out from the store (R3), never by a model; an
//! "existing" claim cites only span names that are really there.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use pipeline::instrumentation::{AddKind, Instrumentation, plan};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use rusqlite::Connection;
use serde_json::{Value, json};
use sre_core::redact::Redactor;
use sre_core::{
    Comparison, Condition, ConditionValue, Confidence, EventSource, EvidenceRef, FactEnvelope,
    GoodEvents, Id, Scalar, Sli, SliScope, Source, Stage, Tenet, Threshold, Timestamp, ValidEvents,
};
use telemetry::import::import_bytes;
use tempfile::TempDir;

fn store() -> (TempDir, Connection) {
    let dir = TempDir::new().unwrap();
    let mut c = open_with(
        &StoreFiles {
            db: &dir.path().join("w.db"),
            graph: None,
            backup_dir: &dir.path().join("b"),
        },
        MIGRATIONS,
        "20261128T000000Z",
    )
    .unwrap();
    // checkout has a client span `pay` with an http.route attribute and a server span `PlaceOrder`.
    let span = |t: u8, i: u32, name: &str, kind: u8, attrs: Value| -> Value {
        json!({"traceId": format!("{t:032x}"), "spanId": format!("{i:016x}"), "name": name, "kind": kind,
               "startTimeUnixNano": "1", "endTimeUnixNano": "2",
               "attributes": attrs.as_object().unwrap().iter().map(|(k, v)| json!({"key": k, "value": {"stringValue": v}})).collect::<Vec<_>>()})
    };
    let spans = vec![
        span(1, 1, "PlaceOrder", 2, json!({})),
        span(1, 2, "pay", 3, json!({"http.route": "/charge"})),
        span(2, 3, "PlaceOrder", 2, json!({})),
        span(2, 4, "pay", 3, json!({"http.route": "/charge"})),
    ];
    import_bytes(
        &mut c,
        json!({"resourceSpans": [{"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "checkout"}}]},
                                   "scopeSpans": [{"spans": spans}]}]})
        .to_string()
        .as_bytes(),
        "t.json",
    )
    .unwrap();
    (dir, c)
}

fn cond(field: &str, op: Comparison, v: Scalar) -> Condition {
    Condition {
        field: field.into(),
        op,
        value: ConditionValue::One(v),
    }
}

fn sli(
    source: EventSource,
    service: &str,
    name: &str,
    good: Vec<Condition>,
    filters: Vec<Condition>,
) -> Sli {
    Sli {
        id: Id::new("sli:x").unwrap(),
        name: "x".into(),
        tenet: Tenet::Availability,
        scope: SliScope::Component,
        valid: ValidEvents {
            description: "d".into(),
            source,
            service: service.into(),
            name: name.into(),
            filters,
        },
        good: GoodEvents {
            description: "g".into(),
            conditions: good,
        },
        threshold: Some(Threshold {
            value: 300.0,
            unit: "ms".into(),
        }),
        envelope: FactEnvelope::new(
            Source::Llm,
            Confidence::new(0.6).unwrap(),
            EvidenceRef::new("evidence:x").unwrap(),
            Stage::Sli,
            Timestamp(1),
        ),
    }
}

fn ok_status() -> Vec<Condition> {
    vec![cond(
        "status_code",
        Comparison::Neq,
        Scalar::Text("ERROR".into()),
    )]
}

fn plan_of(c: &Connection, s: &Sli) -> Instrumentation {
    plan(
        c,
        s,
        "checkout call to payment (src/checkout/main.go:581)",
        &Redactor::standard(),
    )
    .unwrap()
}

#[test]
fn when_the_spans_exist_the_sli_can_be_computed_and_the_plan_names_them() {
    let (_d, c) = store();
    let p = plan_of(
        &c,
        &sli(EventSource::Span, "checkout", "pay", ok_status(), vec![]),
    );
    assert!(p.existing);
    assert_eq!(p.existing_spans, ["pay"]);
    assert!(p.to_add.is_empty(), "{:?}", p.to_add);
    // The duration of a span is always there, so a latency condition needs nothing added.
    let lat = sli(
        EventSource::Span,
        "checkout",
        "PlaceOrder",
        vec![cond("duration_ms", Comparison::Lte, Scalar::Number(300.0))],
        vec![],
    );
    let p = plan_of(&c, &lat);
    assert!(p.existing && p.to_add.is_empty());
    assert_eq!(p.existing_spans, ["PlaceOrder"]);
}

#[test]
fn an_attribute_the_spans_carry_is_fine_and_one_they_do_not_is_to_be_added_where() {
    let (_d, c) = store();
    let with_route = sli(
        EventSource::Span,
        "checkout",
        "pay",
        ok_status(),
        vec![cond(
            "http.route",
            Comparison::Eq,
            Scalar::Text("/charge".into()),
        )],
    );
    assert!(plan_of(&c, &with_route).existing);
    let missing = sli(
        EventSource::Span,
        "checkout",
        "pay",
        vec![cond(
            "payment.provider_status",
            Comparison::Eq,
            Scalar::Text("ok".into()),
        )],
        vec![],
    );
    let p = plan_of(&c, &missing);
    assert!(
        !p.existing,
        "the attribute is not on the spans, so it cannot be computed"
    );
    assert_eq!(
        p.existing_spans,
        ["pay"],
        "the span exists even though the attribute does not"
    );
    assert_eq!(p.to_add.len(), 1);
    let a = &p.to_add[0];
    assert_eq!(
        (a.kind, a.name.as_str()),
        (AddKind::Attribute, "payment.provider_status")
    );
    assert!(
        a.location.contains("src/checkout/main.go:581"),
        "{}",
        a.location
    );
    assert!(a.note.contains("pay"), "{}", a.note);
}

#[test]
fn a_span_that_is_not_in_the_store_is_to_be_added_and_the_plan_names_what_the_service_does_have() {
    let (_d, c) = store();
    let p = plan_of(
        &c,
        &sli(EventSource::Span, "checkout", "ship", ok_status(), vec![]),
    );
    assert!(!p.existing);
    assert!(
        p.existing_spans.is_empty(),
        "no existing claim without a span that exists"
    );
    let a = &p.to_add[0];
    assert_eq!((a.kind, a.name.as_str()), (AddKind::Span, "ship"));
    assert!(
        a.note.contains("PlaceOrder") && a.note.contains("pay"),
        "{}",
        a.note
    );
    // A service that has no spans at all says so.
    let p = plan_of(
        &c,
        &sli(EventSource::Span, "ghost", "x", ok_status(), vec![]),
    );
    assert!(
        p.to_add[0].note.contains("no spans"),
        "{}",
        p.to_add[0].note
    );
}

#[test]
fn a_metric_sli_cannot_be_computed_because_the_store_holds_spans_only() {
    let (_d, c) = store();
    let p = plan_of(
        &c,
        &sli(
            EventSource::Metric,
            "checkout",
            "orders_total",
            ok_status(),
            vec![],
        ),
    );
    assert!(!p.existing && p.existing_spans.is_empty());
    assert_eq!(p.to_add[0].kind, AddKind::Metric);
    assert!(
        p.to_add[0].note.contains("spans only"),
        "{}",
        p.to_add[0].note
    );
}

#[test]
fn every_span_an_existing_claim_cites_is_really_in_the_store() {
    let (_d, c) = store();
    for (service, name) in [
        ("checkout", "pay"),
        ("checkout", "PlaceOrder"),
        ("checkout", "nope"),
        ("other", "pay"),
    ] {
        let p = plan_of(
            &c,
            &sli(EventSource::Span, service, name, ok_status(), vec![]),
        );
        for s in &p.existing_spans {
            let n: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM spans WHERE service = ?1 AND name = ?2",
                    [service, s.as_str()],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(n > 0, "{service}/{s} is claimed but not in the store");
        }
        assert_eq!(
            p.existing,
            !p.existing_spans.is_empty() && p.to_add.is_empty()
        );
    }
}

#[test]
fn text_from_the_store_is_redacted_in_the_plan() {
    let (_d, mut c) = {
        let (d, c) = store();
        (d, c)
    };
    let key = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789ABCD";
    import_bytes(
        &mut c,
        json!({"resourceSpans": [{"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "leaky"}}]},
              "scopeSpans": [{"spans": [{"traceId": format!("{:032x}", 9), "spanId": format!("{:016x}", 9),
                  "name": format!("GET /x?token={key}"), "kind": 2, "startTimeUnixNano": "1", "endTimeUnixNano": "2"}]}]}]})
        .to_string()
        .as_bytes(),
        "t.json",
    )
    .unwrap();
    let p = plan_of(
        &c,
        &sli(EventSource::Span, "leaky", "missing", ok_status(), vec![]),
    );
    assert!(
        !serde_json::to_string(&p.to_add.iter().map(|a| a.note.clone()).collect::<Vec<_>>())
            .unwrap()
            .contains(key)
    );
}
