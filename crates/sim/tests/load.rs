//! S8.3: the load generator, against real servers on loopback.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::routing::post;
use sim::load::{Allowlist, LoadConfig, LoadError, Outcome, Variable, run};
use sim::stub::{Latency, Route, Stub, StubConfig};
use tokio::net::TcpListener;

fn config(addr: SocketAddr, rate: u32, duration_ms: u64) -> LoadConfig {
    LoadConfig {
        url: format!("http://{addr}/p"),
        method: "POST".into(),
        headers: BTreeMap::new(),
        body: None,
        variables: BTreeMap::new(),
        rate_per_sec: rate,
        duration_ms,
        timeout_ms: 5_000,
        seed: 1,
    }
}

async fn fast_stub() -> Stub {
    let route = Route {
        method: "POST".into(),
        path: "/p".into(),
        status: 200,
        body: "ok".into(),
        latency: Latency::Fixed { ms: 0.0 },
        error_rate: 0.0,
        error_status: 500,
    };
    Stub::start(
        StubConfig {
            routes: vec![route],
            seed: 1,
        },
        "127.0.0.1:0".parse().unwrap(),
    )
    .await
    .unwrap()
}

/// A server that records every body, and how many requests were in flight at once.
struct Recorder {
    addr: SocketAddr,
    bodies: Arc<Mutex<Vec<String>>>,
    peak: Arc<AtomicUsize>,
}

async fn recorder(delay: Duration) -> Recorder {
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let live = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (b, l, p) = (bodies.clone(), live.clone(), peak.clone());
    let app = Router::new().route(
        "/p",
        post(move |body: Bytes| {
            let (b, l, p) = (b.clone(), l.clone(), p.clone());
            async move {
                let now = l.fetch_add(1, Ordering::SeqCst) + 1;
                p.fetch_max(now, Ordering::SeqCst);
                b.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&body).into_owned());
                tokio::time::sleep(delay).await;
                l.fetch_sub(1, Ordering::SeqCst);
                "ok"
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    Recorder { addr, bodies, peak }
}

#[tokio::test]
async fn a_target_not_on_the_allowlist_is_refused_before_any_packet_is_sent() {
    // A real listener on 127.0.0.1 that counts connections; the allowlist holds another address.
    let witness = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = witness.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let seen = accepted.clone();
    tokio::spawn(async move {
        while witness.accept().await.is_ok() {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    });
    let only_elsewhere = Allowlist::only(["127.0.0.5"]);
    let err = run(config(addr, 100, 500), &only_elsewhere)
        .await
        .unwrap_err();
    assert!(matches!(err, LoadError::NotAllowed(_)), "{err}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        0,
        "a connection reached the target"
    );
}

#[tokio::test]
async fn the_default_allowlist_is_loopback_and_nothing_else_gets_in() {
    let loopback = Allowlist::loopback();
    for ok in [
        "http://127.0.0.1:8080/p",
        "http://127.0.0.2/p",
        "http://localhost:3000/p",
        "http://[::1]:9/p",
        "http://LOCALHOST:3000/p",
    ] {
        assert!(loopback.check(ok).is_ok(), "{ok}");
    }
    for bad in [
        "http://192.0.2.1/p",
        "http://10.0.0.5:80/p",
        "http://example.com/p",
        "http://127.0.0.1.evil.example/p",
        "http://127.0.0.1@evil.example/p",
        "http://[::1]@evil.example/p",
        "http://[::ffff:127.0.0.1]/p",
        "https://127.0.0.1/p", // no TLS here: refused with its own reason
        "not a url",
    ] {
        assert!(loopback.check(bad).is_err(), "{bad}");
    }
    let named = Allowlist::loopback().allow("stub.internal");
    assert!(named.check("http://stub.internal/p").is_ok());
    assert!(named.check("http://other.internal/p").is_err());
}

#[tokio::test]
async fn sustains_500_requests_a_second_for_3_seconds() {
    let stub = fast_stub().await;
    let started = Instant::now();
    let report = run(config(stub.addr(), 500, 3_000), &Allowlist::loopback())
        .await
        .unwrap();
    let took = started.elapsed().as_secs_f64();
    assert_eq!(report.planned, 1_500);
    assert_eq!(report.sent, 1_500);
    assert_eq!(report.samples.len(), 1_500);
    assert!(report.aborted.is_none());
    let ok = report
        .samples
        .iter()
        .filter(|s| s.outcome == Outcome::Status(200))
        .count();
    assert_eq!(ok, 1_500, "every request got its answer");
    assert!((3.0..3.6).contains(&took), "took {took} s for a 3 s plan");
    assert_eq!(report.origin, "synthetic");
    stub.shutdown().await;
}

/// The full criterion: 500 requests a second for 60 s. Slow, so run it by hand:
/// `cargo test -p sim --test load -- --ignored`.
#[tokio::test]
#[ignore = "takes 60 s; run by hand"]
async fn sustains_500_requests_a_second_for_60_seconds() {
    let stub = fast_stub().await;
    let started = Instant::now();
    let report = run(config(stub.addr(), 500, 60_000), &Allowlist::loopback())
        .await
        .unwrap();
    let took = started.elapsed().as_secs_f64();
    let ok = report
        .samples
        .iter()
        .filter(|s| s.outcome == Outcome::Status(200))
        .count();
    println!("sent {} ok {ok} in {took:.2} s", report.sent);
    assert_eq!(report.sent, 30_000);
    assert_eq!(ok, 30_000);
    assert!((60.0..63.0).contains(&took), "took {took} s");
    stub.shutdown().await;
}

#[tokio::test]
async fn it_is_open_loop_so_a_slow_target_does_not_slow_the_arrivals() {
    // Every answer takes 400 ms. A generator that waited for answers would send a handful of
    // requests in a second; an open-loop one sends all 100 on schedule.
    let slow = recorder(Duration::from_millis(400)).await;
    let started = Instant::now();
    let report = run(config(slow.addr, 100, 1_000), &Allowlist::loopback())
        .await
        .unwrap();
    assert_eq!(report.sent, 100);
    assert!(started.elapsed().as_secs_f64() < 2.0);
    assert!(
        slow.peak.load(Ordering::SeqCst) >= 20,
        "only {} requests were ever in flight together",
        slow.peak.load(Ordering::SeqCst)
    );
    assert!(report.samples.iter().all(|s| s.latency_ms >= 390.0));
}

/// A task on the generator's own runtime blocks the thread for 300 ms, 200 ms into the run, so the
/// generator is late for the requests due in that window. Their latency must still count from
/// when they were due, which a measurement from the actual send time would hide.
#[test]
fn latency_is_measured_from_the_scheduled_start_not_from_when_it_was_sent() {
    // The server lives on its own thread and runtime, so it is not stalled with the generator.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let stub = fast_stub().await;
            tx.send(stub.addr()).unwrap();
            std::future::pending::<()>().await;
        });
    });
    let addr = rx.recv().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let report = rt.block_on(async {
        let cfg = config(addr, 100, 1_000);
        let job = tokio::spawn(async move { run(cfg, &Allowlist::loopback()).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        std::thread::sleep(Duration::from_millis(300)); // not an await: nothing else can run
        job.await.unwrap().unwrap()
    });
    // Every request due inside the stall (it ran from about 200 to 500 ms) was sent late, and each
    // must show at least the time it was overdue. Measured from the send time they would all be
    // a few milliseconds.
    let in_stall: Vec<_> = report
        .samples
        .iter()
        .filter(|s| (230.0..=450.0).contains(&s.scheduled_ms))
        .collect();
    assert!(
        in_stall.len() >= 15,
        "only {} requests were due in the stall",
        in_stall.len()
    );
    for s in in_stall {
        let overdue = 480.0 - s.scheduled_ms; // sent no earlier than about 480 ms, with margin
        assert!(
            s.latency_ms >= overdue,
            "request {} due at {} ms shows only {} ms",
            s.seq,
            s.scheduled_ms,
            s.latency_ms
        );
    }
    // Requests due after the stall are on time again.
    let last = report.samples.iter().max_by_key(|s| s.seq).unwrap();
    assert!(last.latency_ms < 100.0, "{} ms", last.latency_ms);
}

#[tokio::test]
async fn the_payload_template_fills_in_its_variables() {
    let rec = recorder(Duration::ZERO).await;
    let mut cfg = config(rec.addr, 50, 400);
    cfg.body = Some(r#"{"order":{{seq}},"user":"{{user}}","n":{{qty}},"cur":"{{cur}}"}"#.into());
    cfg.variables.insert(
        "user".into(),
        Variable::OneOf {
            values: vec!["ana".into(), "bo".into()],
        },
    );
    cfg.variables
        .insert("qty".into(), Variable::RandomInt { min: 1, max: 5 });
    cfg.variables.insert(
        "cur".into(),
        Variable::Fixed {
            value: "GBP".into(),
        },
    );
    let report = run(cfg, &Allowlist::loopback()).await.unwrap();
    assert_eq!(report.sent, 20);
    let mut bodies = rec.bodies.lock().unwrap().clone();
    bodies.sort_by_key(|b| {
        let v: serde_json::Value = serde_json::from_str(b).unwrap();
        v["order"].as_u64().unwrap()
    });
    for (i, b) in bodies.iter().enumerate() {
        let v: serde_json::Value = serde_json::from_str(b).unwrap();
        assert_eq!(v["order"], i as u64, "{b}");
        assert!(["ana", "bo"].contains(&v["user"].as_str().unwrap()), "{b}");
        assert!((1..=5).contains(&v["n"].as_i64().unwrap()), "{b}");
        assert_eq!(v["cur"], "GBP");
    }
}

#[tokio::test]
async fn a_template_with_an_unknown_variable_is_refused_before_anything_is_sent() {
    let rec = recorder(Duration::ZERO).await;
    let mut cfg = config(rec.addr, 50, 400);
    cfg.body = Some("{\"a\":\"{{nope}}\"}".into());
    let err = run(cfg, &Allowlist::loopback()).await.unwrap_err();
    assert!(
        matches!(&err, LoadError::Invalid(m) if m.contains("nope")),
        "{err}"
    );
    assert!(rec.bodies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_plan_that_makes_no_sense_is_refused_with_the_reason() {
    let addr: SocketAddr = "127.0.0.1:9".parse().unwrap();
    for (mut cfg, word) in [
        (config(addr, 0, 1_000), "rate"),
        (config(addr, 500, 0), "duration"),
        (config(addr, 500, u64::MAX), "duration"),
        (config(addr, 100_000, 1_000), "rate"),
        (config(addr, 100, 1_000), "method"),
    ] {
        if word == "method" {
            cfg.method = "FETCH IT".into();
        }
        let err = run(cfg, &Allowlist::loopback()).await.unwrap_err();
        assert!(
            matches!(&err, LoadError::Invalid(m) if m.contains(word)),
            "{word}: {err}"
        );
    }
}

#[tokio::test]
async fn it_aborts_after_20_consecutive_connection_failures() {
    // A port that was open a moment ago and is now closed: every connection is refused.
    let closed = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap()
    };
    let report = run(config(closed, 500, 10_000), &Allowlist::loopback())
        .await
        .unwrap();
    let reason = report.aborted.clone().expect("the run should have aborted");
    assert!(reason.contains("20"), "{reason}");
    assert!(
        (20..=80).contains(&report.sent),
        "sent {} requests before stopping",
        report.sent
    );
    assert!(
        report
            .samples
            .iter()
            .all(|s| matches!(s.outcome, Outcome::ConnectionFailed(_)))
    );
    assert!(report.samples.len() >= 20);
}
