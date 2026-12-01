//! S8.4: the SLI engine. Good and valid event counts per 1-minute bucket (R6), the same way from
//! spans and from simulation results, with a latency histogram for display only.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use rusqlite::Connection;
use sre_core::{
    Comparison, Condition, ConditionValue, Confidence, EventSource, EvidenceRef, FactEnvelope,
    GoodEvents, Id, Scalar, Sli, SliScope, Source, Stage, Tenet, Threshold, Timestamp, ValidEvents,
};
use telemetry::sli_engine::{
    EngineError, Event, Origin, SimulatedRequest, compute, events_from_simulation,
    events_from_spans, store_buckets,
};
use tempfile::TempDir;

const BASE: i64 = 1_700_000_040; // a whole minute: 1_700_000_040 = 28_333_334 * 60
const SEC: i64 = 1_000_000_000;

fn cond(field: &str, op: Comparison, v: Scalar) -> Condition {
    Condition {
        field: field.into(),
        op,
        value: ConditionValue::One(v),
    }
}

/// Valid: every `Charge` span of `checkout`. Good: not an error and within 800 ms.
fn sli(source: EventSource, filters: Vec<Condition>) -> Sli {
    Sli {
        id: Id::new("sli:checkout.latency").unwrap(),
        name: "Checkout latency".into(),
        tenet: Tenet::Latency,
        scope: SliScope::Boundary,
        valid: ValidEvents {
            description: "charge calls".into(),
            source,
            service: "checkout".into(),
            name: "Charge".into(),
            filters,
        },
        good: GoodEvents {
            description: "answered well".into(),
            conditions: vec![
                cond("status_code", Comparison::Neq, Scalar::Text("ERROR".into())),
                cond("duration_ms", Comparison::Lte, Scalar::Number(799.0)),
            ],
        },
        threshold: Some(Threshold {
            value: 799.0,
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

fn event(id: &str, end_s: f64, duration_ms: f64, status: &str) -> Event {
    Event {
        id: id.into(),
        service: "checkout".into(),
        name: "Charge".into(),
        kind: "client".into(),
        status_code: status.into(),
        duration_ms,
        end_unix_nano: (end_s * SEC as f64).round() as i64,
        attributes: serde_json::Map::new(),
    }
}

/// 1,000 events, event `i` ending `i * 0.6` s after BASE, lasting `i` ms, an error when `i` is a
/// multiple of 10. Worked out by hand:
///   valid: all 1,000, 100 to each of 10 minutes (event 100 ends at exactly +60 s);
///   good: not an error and `i <= 799`: in minutes 0 to 7, 100 events less the 10 multiples of 10
///   = 90 each; none in minutes 8 and 9. 8 * 90 = 720.
fn thousand() -> Vec<Event> {
    (0..1000)
        .map(|i| {
            event(
                &format!("t:{i}"),
                BASE as f64 + i as f64 * 0.6,
                i as f64,
                if i % 10 == 0 { "error" } else { "ok" },
            )
        })
        .collect()
}

#[test]
fn a_thousand_known_events_give_the_hand_calculated_ratio_exactly() {
    let c = compute(&sli(EventSource::Span, vec![]), thousand()).unwrap();
    let total_good: u64 = c.buckets.values().map(|b| b.good).sum();
    let total_valid: u64 = c.buckets.values().map(|b| b.valid).sum();
    assert_eq!((total_good, total_valid), (720, 1000));
    assert_eq!(c.buckets.len(), 10);
    for (i, (start, b)) in c.buckets.iter().enumerate() {
        assert_eq!(
            *start,
            BASE + 60 * i as i64,
            "bucket {i} starts on the minute"
        );
        assert_eq!(b.valid, 100, "bucket {i}");
        assert_eq!(b.good, if i < 8 { 90 } else { 0 }, "bucket {i}");
    }
}

#[test]
fn the_order_the_events_arrive_in_does_not_change_the_result() {
    let straight = compute(&sli(EventSource::Span, vec![]), thousand()).unwrap();
    let mut shuffled = thousand();
    shuffled.reverse();
    // Interleave the two halves as well, so it is not just a reversal.
    let (a, b) = shuffled.split_at(500);
    let mixed: Vec<Event> = a
        .iter()
        .zip(b)
        .flat_map(|(x, y)| [y.clone(), x.clone()])
        .collect();
    let other = compute(&sli(EventSource::Span, vec![]), mixed).unwrap();
    assert_eq!(straight.buckets, other.buckets);
}

#[test]
fn a_span_is_bucketed_by_when_it_ended_not_when_it_started() {
    // Started in the minute before BASE, ended in the one that begins at BASE.
    let c = compute(
        &sli(EventSource::Span, vec![]),
        vec![event("a", BASE as f64 + 1.0, 100.0, "ok")],
    )
    .unwrap();
    assert_eq!(c.buckets.keys().copied().collect::<Vec<_>>(), vec![BASE]);
    // 59.999 s after the minute is still in it; 60 s after is the next.
    let edge = compute(
        &sli(EventSource::Span, vec![]),
        vec![
            event("b", BASE as f64 + 59.999, 1.0, "ok"),
            event("c", BASE as f64 + 60.0, 1.0, "ok"),
        ],
    )
    .unwrap();
    assert_eq!(
        edge.buckets.keys().copied().collect::<Vec<_>>(),
        vec![BASE, BASE + 60]
    );
}

#[test]
fn a_duplicate_does_not_count_twice() {
    let mut twice = thousand();
    twice.extend(thousand());
    twice.push(event("t:7", BASE as f64 + 999.0, 1.0, "error")); // same id, different content
    let c = compute(&sli(EventSource::Span, vec![]), twice).unwrap();
    let valid: u64 = c.buckets.values().map(|b| b.valid).sum();
    let good: u64 = c.buckets.values().map(|b| b.good).sum();
    assert_eq!((good, valid), (720, 1000));
}

#[test]
fn only_the_valid_events_are_counted() {
    let mut other_service = event("x", BASE as f64, 1.0, "ok");
    other_service.service = "cart".into();
    let mut other_name = event("y", BASE as f64, 1.0, "ok");
    other_name.name = "Refund".into();
    let mut tagged = event("z", BASE as f64, 1.0, "ok");
    tagged.attributes.insert("tier".into(), "gold".into());
    let plain = event("w", BASE as f64, 1.0, "ok");
    let only_gold = sli(
        EventSource::Span,
        vec![cond("tier", Comparison::Eq, Scalar::Text("gold".into()))],
    );
    let c = compute(&only_gold, vec![other_service, other_name, tagged, plain]).unwrap();
    let b = c.buckets.get(&BASE).unwrap();
    assert_eq!(
        (b.good, b.valid),
        (1, 1),
        "an attribute the span lacks does not match a filter"
    );
}

#[test]
fn conditions_compare_text_numbers_and_lists() {
    let mut s = sli(EventSource::Span, vec![]);
    s.good.conditions = vec![
        cond("status_code", Comparison::Neq, Scalar::Text("ERROR".into())), // case does not matter
        Condition {
            field: "http.status".into(),
            op: Comparison::NotIn,
            value: ConditionValue::Many(vec![Scalar::Number(500.0), Scalar::Number(503.0)]),
        },
        cond("duration_ms", Comparison::Lt, Scalar::Number(100.0)),
    ];
    let mut ok = event("ok", BASE as f64, 50.0, "ok");
    ok.attributes.insert("http.status".into(), 200.into());
    let mut bad_status = event("bad", BASE as f64, 50.0, "ok");
    bad_status
        .attributes
        .insert("http.status".into(), 503.into());
    let mut missing = event("missing", BASE as f64, 50.0, "ok");
    missing.attributes.clear(); // no attribute: cannot be shown to be good
    let slow = event("slow", BASE as f64, 100.0, "ok"); // not < 100
    let c = compute(&s, vec![ok, bad_status, missing, slow]).unwrap();
    let b = c.buckets.get(&BASE).unwrap();
    assert_eq!((b.good, b.valid), (1, 4));
}

#[test]
fn a_metric_sli_cannot_be_computed_from_events() {
    let err = compute(&sli(EventSource::Metric, vec![]), thousand()).unwrap_err();
    assert!(matches!(err, EngineError::MetricSource), "{err}");
}

#[test]
fn the_histogram_gives_p50_p95_p99_for_display() {
    // Durations 1 to 1,000 ms, one each.
    let events: Vec<Event> = (1..=1000)
        .map(|i| {
            event(
                &format!("h:{i}"),
                BASE as f64 + i as f64 * 0.01,
                i as f64,
                "ok",
            )
        })
        .collect();
    let c = compute(&sli(EventSource::Span, vec![]), events).unwrap();
    let p = c.percentiles().unwrap();
    let near = |got: f64, want: f64| (got - want).abs() <= want * 0.01;
    assert!(near(p.p50_ms, 500.0), "p50 {}", p.p50_ms);
    assert!(near(p.p95_ms, 950.0), "p95 {}", p.p95_ms);
    assert!(near(p.p99_ms, 990.0), "p99 {}", p.p99_ms);
    assert_eq!(p.count, 1000);
    // No valid events, no percentiles.
    assert!(
        compute(&sli(EventSource::Span, vec![]), vec![])
            .unwrap()
            .percentiles()
            .is_none()
    );
}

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

fn insert_span(c: &Connection, e: &Event, start_nano: i64, status: &str) {
    c.execute(
        "INSERT INTO spans (trace_id, span_id, parent_span_id, service, name, kind, start_unix_nano, end_unix_nano, status_code, attributes_json) \
         VALUES (?1, ?2, NULL, ?3, ?4, 'client', ?5, ?6, ?7, '{}')",
        rusqlite::params![e.id, e.id, e.service, e.name, start_nano, e.end_unix_nano, status],
    )
    .unwrap();
}

#[test]
fn spans_in_the_store_and_simulation_results_give_the_same_counts() {
    let dir = TempDir::new().unwrap();
    let conn = db(&dir);
    let spec = sli(EventSource::Span, vec![]);
    let events = thousand();
    for e in &events {
        let start = e.end_unix_nano - (e.duration_ms * 1_000_000.0) as i64;
        insert_span(&conn, e, start, &e.status_code);
    }
    // A span of another service must not be read.
    let mut other = event("other", BASE as f64, 1.0, "ok");
    other.service = "cart".into();
    insert_span(&conn, &other, other.end_unix_nano - 1_000_000, "ok");

    let from_spans = compute(&spec, events_from_spans(&conn, &spec).unwrap()).unwrap();
    let results: Vec<SimulatedRequest> = events
        .iter()
        .enumerate()
        .map(|(i, e)| SimulatedRequest {
            id: format!("sim:{i}"),
            completed_unix_nano: e.end_unix_nano,
            latency_ms: e.duration_ms,
            // Errors are answers with a 500; the rest are 200s.
            status: Some(if e.status_code == "error" { 500 } else { 200 }),
        })
        .collect();
    let from_sim = compute(&spec, events_from_simulation(&spec, &results)).unwrap();
    assert_eq!(from_spans.buckets, from_sim.buckets);
    assert_eq!(
        from_spans.buckets.values().map(|b| b.good).sum::<u64>(),
        720
    );
}

#[test]
fn a_request_that_got_no_answer_is_a_valid_event_that_is_not_good() {
    let spec = sli(EventSource::Span, vec![]);
    let results = vec![
        SimulatedRequest {
            id: "a".into(),
            completed_unix_nano: BASE * SEC,
            latency_ms: 10.0,
            status: Some(200),
        },
        SimulatedRequest {
            id: "b".into(),
            completed_unix_nano: BASE * SEC,
            latency_ms: 10.0,
            status: None,
        },
        SimulatedRequest {
            id: "c".into(),
            completed_unix_nano: BASE * SEC,
            latency_ms: 10.0,
            status: Some(404),
        },
    ];
    let c = compute(&spec, events_from_simulation(&spec, &results)).unwrap();
    let b = c.buckets.get(&BASE).unwrap();
    assert_eq!(
        (b.good, b.valid),
        (2, 3),
        "a 404 is not a server error; no answer is"
    );
}

#[test]
fn buckets_are_stored_with_their_origin_and_storing_again_replaces_them() {
    let dir = TempDir::new().unwrap();
    let mut conn = db(&dir);
    let spec = sli(EventSource::Span, vec![]);
    let c = compute(&spec, thousand()).unwrap();
    let n = store_buckets(&mut conn, &spec.id, "sim:run1", Origin::Synthetic, &c).unwrap();
    assert_eq!(n, 10);
    store_buckets(&mut conn, &spec.id, "sim:run1", Origin::Synthetic, &c).unwrap();
    store_buckets(&mut conn, &spec.id, "telemetry", Origin::Observed, &c).unwrap();
    let rows = |origin: &str| -> (i64, i64, i64) {
        conn.query_row(
            "SELECT COUNT(*), SUM(good), SUM(valid) FROM sli_buckets WHERE origin = ?1",
            [origin],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    };
    assert_eq!(
        rows("synthetic"),
        (10, 720, 1000),
        "stored twice, still one set (R18)"
    );
    assert_eq!(rows("observed"), (10, 720, 1000));
    let first: (i64, i64) = conn
        .query_row(
            "SELECT bucket_start, good FROM sli_buckets WHERE source = 'sim:run1' ORDER BY bucket_start LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(first, (BASE, 90));
}

#[test]
fn a_stored_span_that_starts_in_one_minute_and_ends_in_the_next_counts_in_the_second() {
    let dir = TempDir::new().unwrap();
    let conn = db(&dir);
    let spec = sli(EventSource::Span, vec![]);
    let e = event("long", BASE as f64 + 1.0, 31_000.0, "ok"); // 31 s long: started 30 s before BASE
    insert_span(&conn, &e, e.end_unix_nano - 31_000_000_000, "ok");
    let c = compute(&spec, events_from_spans(&conn, &spec).unwrap()).unwrap();
    assert_eq!(c.buckets.keys().copied().collect::<Vec<_>>(), vec![BASE]);
}

#[test]
fn a_span_that_ends_before_it_starts_is_valid_but_never_good() {
    let dir = TempDir::new().unwrap();
    let conn = db(&dir);
    let spec = sli(EventSource::Span, vec![]);
    let e = event("skew", BASE as f64, 0.0, "ok");
    insert_span(&conn, &e, e.end_unix_nano + 5_000_000, "ok"); // starts 5 ms after it ends
    let c = compute(&spec, events_from_spans(&conn, &spec).unwrap()).unwrap();
    let b = c.buckets.get(&BASE).unwrap();
    assert_eq!((b.good, b.valid), (0, 1));
}

#[test]
fn kind_ignores_case_text_has_no_order_and_a_missing_field_is_never_not_equal() {
    let mut s = sli(EventSource::Span, vec![]);
    s.good.conditions = vec![cond("kind", Comparison::Eq, Scalar::Text("CLIENT".into()))];
    let c = compute(&s, vec![event("a", BASE as f64, 1.0, "ok")]).unwrap();
    assert_eq!(c.buckets.get(&BASE).unwrap().good, 1);

    s.good.conditions = vec![cond("name", Comparison::Lt, Scalar::Text("Zebra".into()))];
    let c = compute(&s, vec![event("a", BASE as f64, 1.0, "ok")]).unwrap();
    assert_eq!(
        c.buckets.get(&BASE).unwrap().good,
        0,
        "text cannot be put in order"
    );

    s.good.conditions = vec![cond("tier", Comparison::Neq, Scalar::Text("gold".into()))];
    let c = compute(&s, vec![event("a", BASE as f64, 1.0, "ok")]).unwrap();
    assert_eq!(
        c.buckets.get(&BASE).unwrap().good,
        0,
        "no `tier` attribute: not shown to differ"
    );
}

#[test]
fn a_server_error_answer_in_a_simulation_is_not_good() {
    let spec = sli(EventSource::Span, vec![]);
    let results: Vec<SimulatedRequest> = [200u16, 499, 500, 503]
        .iter()
        .enumerate()
        .map(|(i, s)| SimulatedRequest {
            id: format!("r{i}"),
            completed_unix_nano: BASE * SEC,
            latency_ms: 5.0,
            status: Some(*s),
        })
        .collect();
    let c = compute(&spec, events_from_simulation(&spec, &results)).unwrap();
    let b = c.buckets.get(&BASE).unwrap();
    assert_eq!((b.good, b.valid), (2, 4));
}

/// Throughput is a rate: a second with traffic is valid, and good when it served at least the
/// threshold; a second with no traffic is not a valid event at all.
#[test]
fn a_throughput_sli_counts_seconds_with_traffic_against_a_per_second_minimum() {
    let mut s = sli(EventSource::Span, vec![]);
    s.tenet = Tenet::Throughput;
    s.good.conditions = vec![cond(
        "status_code",
        Comparison::Neq,
        Scalar::Text("ERROR".into()),
    )];
    s.threshold = Some(Threshold {
        value: 3.0,
        unit: "requests/s".into(),
    });
    let mut events = Vec::new();
    // Second 0: 3 served (good). Second 1: 2 served (bad). Second 2: no traffic (not valid).
    // Second 3: 4 requests, 2 of them errors, so 2 served (bad). Second 61: 3 served (good, minute 1).
    for (i, (sec, status)) in [
        (0.1, "OK"),
        (0.2, "OK"),
        (0.3, "OK"),
        (1.1, "OK"),
        (1.2, "OK"),
        (3.1, "OK"),
        (3.2, "OK"),
        (3.3, "ERROR"),
        (3.4, "ERROR"),
        (61.1, "OK"),
        (61.2, "OK"),
        (61.3, "OK"),
    ]
    .into_iter()
    .enumerate()
    {
        events.push(event(&format!("e{i}"), sec, 10.0, status));
    }
    let c = compute(&s, events).unwrap();
    let minute0 = c.buckets.get(&0).copied().unwrap();
    let minute1 = c.buckets.get(&60).copied().unwrap();
    assert_eq!((minute0.good, minute0.valid), (1, 3));
    assert_eq!((minute1.good, minute1.valid), (1, 1));
}
