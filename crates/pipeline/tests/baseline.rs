//! S8.5: the baseline run. A real stub shaped from the stored spans, the real load generator, the
//! SLI engine, and a stored, synthetic-labelled report (R8).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use pipeline::baseline::{
    BaselineError, RunStatus, SimulationParams, fail_interrupted, fit_stub, get, has_simulations,
    prepare, run,
};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use rusqlite::{Connection, params};
use sre_core::{
    Comparison, Condition, ConditionValue, Confidence, EventSource, EvidenceRef, FactEnvelope,
    GoodEvents, Id, Scalar, Sli, SliScope, Source, Stage, Status, Tenet, Threshold, Timestamp,
    ValidEvents,
};
use tempfile::TempDir;

const NOW_MS: i64 = 1_700_000_000_000;

fn store() -> (TempDir, Connection) {
    let dir = TempDir::new().unwrap();
    let c = open_with(
        &StoreFiles {
            db: &dir.path().join("w.db"),
            graph: None,
            backup_dir: &dir.path().join("b"),
        },
        MIGRATIONS,
        "20261128T000000Z",
    )
    .unwrap();
    c.execute(
        "INSERT INTO projects (id, name, created_at) VALUES ('p1', 'Demo', 1)",
        [],
    )
    .unwrap();
    (dir, c)
}

/// `n` spans of checkout's `Charge`, each `ms` long, `errors` of them ending in error.
fn spans(c: &Connection, n: usize, ms: f64, errors: usize) {
    for i in 0..n {
        let end = 1_700_000_000_000_000_000_i64 + i as i64 * 1_000_000;
        let start = end - (ms * 1_000_000.0) as i64;
        c.execute(
            "INSERT INTO spans (trace_id, span_id, parent_span_id, service, name, kind, start_unix_nano, end_unix_nano, status_code, attributes_json) \
             VALUES (?1, ?1, NULL, 'checkout', 'Charge', 'client', ?2, ?3, ?4, '{}')",
            params![format!("t{i}"), start, end, if i < errors { "error" } else { "ok" }],
        )
        .unwrap();
    }
}

fn cond(field: &str, op: Comparison, v: Scalar) -> Condition {
    Condition {
        field: field.into(),
        op,
        value: ConditionValue::One(v),
    }
}

/// Latency SLI on `checkout` `Charge`: not an error and within `threshold_ms`. Approved.
fn sli(threshold_ms: f64) -> Sli {
    let mut s = Sli {
        id: Id::new("sli:checkout.charge.latency").unwrap(),
        name: "Charge latency".into(),
        tenet: Tenet::Latency,
        scope: SliScope::Component,
        valid: ValidEvents {
            description: "charge calls".into(),
            source: EventSource::Span,
            service: "checkout".into(),
            name: "Charge".into(),
            filters: vec![],
        },
        good: GoodEvents {
            description: "answered in time".into(),
            conditions: vec![
                cond("status_code", Comparison::Neq, Scalar::Text("ERROR".into())),
                cond("duration_ms", Comparison::Lte, Scalar::Number(threshold_ms)),
            ],
        },
        threshold: Some(Threshold {
            value: threshold_ms,
            unit: "ms".into(),
        }),
        envelope: FactEnvelope::new(
            Source::Llm,
            Confidence::new(0.6).unwrap(),
            EvidenceRef::new("evidence:x").unwrap(),
            Stage::Sli,
            Timestamp(1),
        ),
    };
    s.envelope.status = Status::Approved;
    s
}

fn params(rate: u32, secs: u64) -> SimulationParams {
    SimulationParams {
        arrival_rate_per_second: rate,
        duration_seconds: secs,
        target: None,
    }
}

async fn baseline_of(
    c: &mut Connection,
    s: &Sli,
    p: SimulationParams,
) -> pipeline::baseline::Simulation {
    let prepared = prepare(c, "p1", s, &p, "sim1", NOW_MS).unwrap();
    run(c, prepared).await
}

#[test]
fn the_stub_is_shaped_from_the_stored_spans_or_says_it_used_defaults() {
    let (_d, c) = store();
    let none = fit_stub(&c, &sli(100.0)).unwrap();
    assert!(none.basis.contains("default"), "{}", none.basis);
    spans(&c, 20, 50.0, 2);
    let fit = fit_stub(&c, &sli(100.0)).unwrap();
    assert!((fit.median_ms - 50.0).abs() < 1.0, "{}", fit.median_ms);
    assert!(
        fit.sigma < 0.05,
        "equal durations have no spread: {}",
        fit.sigma
    );
    assert!((fit.error_rate - 0.1).abs() < 1e-9, "{}", fit.error_rate);
    assert!(fit.basis.contains("20 spans"), "{}", fit.basis);
}

#[tokio::test]
async fn a_steady_service_inside_its_threshold_has_ratio_one_and_ordered_percentiles() {
    let (_d, mut c) = store();
    spans(&c, 30, 10.0, 0);
    let sim = baseline_of(&mut c, &sli(500.0), params(50, 2)).await;
    assert_eq!(sim.status, RunStatus::Done, "{:?}", sim.failure_reason);
    assert_eq!(sim.origin, "synthetic");
    let b = sim.baseline.unwrap();
    assert_eq!((b.good, b.valid), (100, 100));
    assert_eq!(b.ratio, Some(1.0));
    assert!(
        b.p50_ms >= 5.0 && b.p50_ms <= b.p95_ms && b.p95_ms <= b.p99_ms,
        "{b:?}"
    );
    assert_eq!(b.threshold.as_ref().unwrap().value, 500.0);
    // Stored: the row and its buckets are synthetic, one set per simulation (R8).
    let (origin, status): (String, String) = c
        .query_row(
            "SELECT origin, status FROM simulations WHERE id = 'sim1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((origin.as_str(), status.as_str()), ("synthetic", "done"));
    let (n, valid, origins): (i64, i64, String) = c
        .query_row(
            "SELECT COUNT(*), SUM(valid), GROUP_CONCAT(DISTINCT origin) FROM sli_buckets WHERE source = 'sim1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert!(n >= 1);
    assert_eq!((valid, origins.as_str()), (100, "synthetic"));
    assert!(has_simulations(&c, "p1").unwrap());
    // And it reads back the same.
    assert_eq!(get(&c, "p1", "sim1").unwrap().unwrap().baseline, Some(b));
}

#[tokio::test]
async fn a_service_that_always_errors_has_ratio_zero() {
    let (_d, mut c) = store();
    spans(&c, 30, 10.0, 30);
    let b = baseline_of(&mut c, &sli(500.0), params(50, 2))
        .await
        .baseline
        .unwrap();
    assert_eq!((b.good, b.valid, b.ratio), (0, 100, Some(0.0)));
}

#[tokio::test]
async fn the_threshold_explorer_gives_the_ratio_at_other_thresholds_from_the_same_run() {
    let (_d, mut c) = store();
    spans(&c, 30, 100.0, 0); // steady at 100 ms
    let b = baseline_of(&mut c, &sli(100.0), params(50, 2))
        .await
        .baseline
        .unwrap();
    let t: Vec<f64> = b.threshold_explorer.iter().map(|p| p.threshold).collect();
    assert_eq!(t, vec![25.0, 50.0, 75.0, 100.0, 150.0, 200.0, 300.0]);
    let at = |x: f64| {
        b.threshold_explorer
            .iter()
            .find(|p| p.threshold == x)
            .unwrap()
            .ratio
    };
    assert_eq!(at(50.0), Some(0.0), "everything takes at least 100 ms");
    assert_eq!(at(300.0), Some(1.0));
    assert_eq!(
        at(100.0),
        b.ratio,
        "the SLI's own threshold gives the baseline's own ratio"
    );
    let ratios: Vec<f64> = b
        .threshold_explorer
        .iter()
        .map(|p| p.ratio.unwrap())
        .collect();
    assert!(ratios.windows(2).all(|w| w[0] <= w[1]), "{ratios:?}");
}

#[tokio::test]
async fn an_sli_with_no_latency_threshold_has_no_explorer() {
    let (_d, mut c) = store();
    spans(&c, 30, 10.0, 0);
    let mut s = sli(100.0);
    s.threshold = None;
    s.good.conditions = vec![cond(
        "status_code",
        Comparison::Neq,
        Scalar::Text("ERROR".into()),
    )];
    let b = baseline_of(&mut c, &s, params(50, 1))
        .await
        .baseline
        .unwrap();
    assert!(b.threshold_explorer.is_empty());
    assert!(b.threshold.is_none());
}

#[tokio::test]
async fn observed_telemetry_is_shown_alongside_and_stored_as_observed() {
    let (_d, mut c) = store();
    spans(&c, 40, 10.0, 10); // 30 good of 40 at a 500 ms threshold
    let b = baseline_of(&mut c, &sli(500.0), params(20, 1))
        .await
        .baseline
        .unwrap();
    let o = b.observed.unwrap();
    assert_eq!((o.valid, o.ratio), (40, Some(0.75)));
    let origin: String = c
        .query_row(
            "SELECT origin FROM sli_buckets WHERE source = 'telemetry'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(origin, "observed");
    // With no spans there is nothing observed.
    let (_d2, mut c2) = store();
    let b2 = baseline_of(&mut c2, &sli(500.0), params(20, 1))
        .await
        .baseline
        .unwrap();
    assert!(b2.observed.is_none());
}

#[test]
fn what_cannot_be_run_is_refused_before_anything_is_started_or_stored() {
    let (_d, c) = store();
    let go = |s: &Sli, p: SimulationParams| prepare(&c, "p1", s, &p, "simX", NOW_MS).unwrap_err();

    let mut proposed = sli(100.0);
    proposed.envelope.status = Status::Proposed;
    assert!(matches!(
        go(&proposed, params(10, 1)),
        BaselineError::NotApproved
    ));

    let mut metric = sli(100.0);
    metric.valid.source = EventSource::Metric;
    assert!(matches!(
        go(&metric, params(10, 1)),
        BaselineError::Unsupported(_)
    ));

    let mut attr = sli(100.0);
    attr.good
        .conditions
        .push(cond("http.status", Comparison::Eq, Scalar::Number(200.0)));
    assert!(
        matches!(go(&attr, params(10, 1)), BaselineError::Unsupported(m) if m.contains("http.status"))
    );

    let off = SimulationParams {
        target: Some("http://192.0.2.1:80/p".into()),
        ..params(10, 1)
    };
    assert!(matches!(go(&sli(100.0), off), BaselineError::NotAllowed(_)));

    for bad in [params(0, 1), params(501, 1), params(10, 0)] {
        assert!(matches!(go(&sli(100.0), bad), BaselineError::Invalid(_)));
    }
    let rows: i64 = c
        .query_row("SELECT COUNT(*) FROM simulations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn a_target_that_never_answers_aborts_the_run_with_the_reason_and_no_baseline() {
    let (_d, mut c) = store();
    let closed = {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap()
    };
    let p = SimulationParams {
        target: Some(format!("http://{closed}/p")),
        ..params(200, 5)
    };
    let sim = baseline_of(&mut c, &sli(100.0), p).await;
    assert_eq!(sim.status, RunStatus::Aborted);
    assert!(sim.failure_reason.unwrap().contains("20"));
    assert!(sim.baseline.is_none());
}

#[test]
fn a_run_cut_short_by_a_restart_is_marked_failed() {
    let (_d, c) = store();
    prepare(&c, "p1", &sli(100.0), &params(10, 1), "sim1", NOW_MS).unwrap();
    assert_eq!(
        get(&c, "p1", "sim1").unwrap().unwrap().status,
        RunStatus::Running
    );
    assert_eq!(fail_interrupted(&c, NOW_MS + 5).unwrap(), 1);
    let s = get(&c, "p1", "sim1").unwrap().unwrap();
    assert_eq!(s.status, RunStatus::Failed);
    assert!(s.failure_reason.unwrap().contains("stopped"));
}

#[test]
fn a_second_run_of_the_same_sli_is_refused_while_one_is_running() {
    let (_d, c) = store();
    prepare(&c, "p1", &sli(100.0), &params(10, 1), "sim1", NOW_MS).unwrap();
    let again = prepare(&c, "p1", &sli(100.0), &params(10, 1), "sim2", NOW_MS).unwrap_err();
    assert!(matches!(again, BaselineError::AlreadyRunning(_)), "{again}");
    // Once the first has ended, another may start.
    fail_interrupted(&c, NOW_MS).unwrap();
    prepare(&c, "p1", &sli(100.0), &params(10, 1), "sim3", NOW_MS).unwrap();
}

#[tokio::test]
async fn a_run_against_a_target_of_the_persons_own_says_so_and_does_not_keep_the_address() {
    let (_d, mut c) = store();
    let closed = {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap()
    };
    let p = SimulationParams {
        target: Some(format!("http://user:secret@{closed}/p")),
        ..params(100, 3)
    };
    let sim = baseline_of(&mut c, &sli(100.0), p).await;
    assert!(sim.basis.contains("your own target"), "{}", sim.basis);
    assert!(!sim.basis.contains("stub shaped"), "{}", sim.basis);
    let config: String = c
        .query_row(
            "SELECT config_json FROM simulations WHERE id = 'sim1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!config.contains("secret"), "{config}");
}

#[tokio::test]
async fn the_finish_time_is_when_the_run_really_ended() {
    let (_d, mut c) = store();
    spans(&c, 10, 10.0, 0);
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    // Started "long ago" by the caller's clock, so a start-plus-duration finish would be in the past.
    let prepared = prepare(&c, "p1", &sli(500.0), &params(10, 1), "sim1", 1_000).unwrap();
    run(&mut c, prepared).await;
    let finished: i64 = c
        .query_row(
            "SELECT finished_at FROM simulations WHERE id = 'sim1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        finished >= before,
        "finished_at {finished} is before the run began ({before})"
    );
}
