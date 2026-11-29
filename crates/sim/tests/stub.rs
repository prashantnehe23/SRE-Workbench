//! S8.1: the HTTP stub. Real requests over loopback; latency and error rate are measured from the
//! client's side and compared with the configuration.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::time::Instant;

use sim::stub::{Latency, Route, Stub, StubConfig, StubError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// One HTTP/1.1 request, one response: (status, body, seconds taken).
async fn get(addr: SocketAddr, path: &str) -> (u16, String, f64) {
    let started = Instant::now();
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: stub\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.unwrap();
    let secs = started.elapsed().as_secs_f64();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text.split(' ').nth(1).unwrap().parse().unwrap();
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();
    (status, body, secs)
}

fn route(path: &str, latency: Latency, error_rate: f64) -> Route {
    Route {
        method: "GET".into(),
        path: path.into(),
        status: 200,
        body: "ok".into(),
        latency,
        error_rate,
        error_status: 503,
    }
}

async fn start(routes: Vec<Route>) -> Stub {
    Stub::start(
        StubConfig { routes, seed: 7 },
        "127.0.0.1:0".parse().unwrap(),
    )
    .await
    .unwrap()
}

/// 1,000 requests, 25 at a time: (mean latency in ms, number of error responses).
async fn thousand(addr: SocketAddr, path: &'static str) -> (f64, usize) {
    let mut total = 0.0;
    let mut errors = 0;
    for _ in 0..40 {
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..25 {
            set.spawn(get(addr, path));
        }
        while let Some(r) = set.join_next().await {
            let (status, _, secs) = r.unwrap();
            total += secs * 1000.0;
            if status == 503 {
                errors += 1;
            }
        }
    }
    (total / 1000.0, errors)
}

// The latencies below are 100 ms and more because opening a connection and scheduling a request
// cost a few milliseconds in a debug build; at 100 ms that is well inside the 10% allowed, and the
// check stays strict: it is the configured value that is compared, with no allowance added.
fn within_10_percent(observed: f64, configured: f64) -> bool {
    (observed - configured).abs() <= configured * 0.10
}

#[tokio::test]
async fn serves_the_configured_status_and_body_and_404s_anything_else() {
    let stub = start(vec![Route {
        status: 201,
        body: "{\"charged\":true}".into(),
        ..route("/charge", Latency::Fixed { ms: 0.0 }, 0.0)
    }])
    .await;
    let (status, body, _) = get(stub.addr(), "/charge").await;
    assert_eq!((status, body.as_str()), (201, "{\"charged\":true}"));
    assert_eq!(get(stub.addr(), "/elsewhere").await.0, 404);
    stub.shutdown().await;
}

#[tokio::test]
async fn listens_on_loopback_only_and_refuses_any_other_address() {
    let stub = start(vec![]).await;
    assert!(stub.addr().ip().is_loopback());
    stub.shutdown().await;
    for bad in ["0.0.0.0:0", "192.168.1.10:0", "[::]:0"] {
        let r = Stub::start(StubConfig::default(), bad.parse().unwrap()).await;
        assert!(matches!(r, Err(StubError::NotLoopback(_))), "{bad}: {r:?}");
    }
}

#[tokio::test]
async fn a_fixed_latency_is_within_10_percent_over_1000_requests() {
    let stub = start(vec![route("/p", Latency::Fixed { ms: 100.0 }, 0.0)]).await;
    let (mean, _) = thousand(stub.addr(), "/p").await;
    assert!(
        within_10_percent(mean, 100.0),
        "mean {mean} ms against 100 ms"
    );
    stub.shutdown().await;
}

#[tokio::test]
async fn a_uniform_latency_is_within_10_percent_over_1000_requests() {
    let stub = start(vec![route(
        "/p",
        Latency::Uniform {
            min_ms: 80.0,
            max_ms: 160.0,
        },
        0.0,
    )])
    .await;
    let (mean, _) = thousand(stub.addr(), "/p").await;
    assert!(
        within_10_percent(mean, 120.0),
        "mean {mean} ms against 120 ms"
    );
    stub.shutdown().await;
}

#[tokio::test]
async fn a_log_normal_latency_is_within_10_percent_over_1000_requests() {
    // Median 100 ms and sigma 0.3: the mean of a log-normal is median * exp(sigma^2 / 2).
    let expected = 100.0 * (0.3_f64 * 0.3 / 2.0).exp();
    let stub = start(vec![route(
        "/p",
        Latency::LogNormal {
            median_ms: 100.0,
            sigma: 0.3,
        },
        0.0,
    )])
    .await;
    let (mean, _) = thousand(stub.addr(), "/p").await;
    assert!(
        within_10_percent(mean, expected),
        "mean {mean} ms against {expected} ms"
    );
    stub.shutdown().await;
}

#[tokio::test]
async fn the_error_rate_is_within_10_percent_over_1000_requests() {
    let stub = start(vec![route("/p", Latency::Fixed { ms: 0.0 }, 0.5)]).await;
    let (_, errors) = thousand(stub.addr(), "/p").await;
    assert!(
        within_10_percent(errors as f64, 500.0),
        "{errors} errors against 500"
    );
    stub.shutdown().await;
}

#[tokio::test]
async fn an_error_rate_of_zero_never_fails_and_of_one_always_fails() {
    let stub = start(vec![
        route("/never", Latency::Fixed { ms: 0.0 }, 0.0),
        route("/always", Latency::Fixed { ms: 0.0 }, 1.0),
    ])
    .await;
    for _ in 0..50 {
        assert_eq!(get(stub.addr(), "/never").await.0, 200);
        assert_eq!(get(stub.addr(), "/always").await.0, 503);
    }
    stub.shutdown().await;
}

#[tokio::test]
async fn the_same_seed_gives_the_same_errors() {
    let run = || async {
        let stub = start(vec![route("/p", Latency::Fixed { ms: 0.0 }, 0.5)]).await;
        let mut seen = Vec::new();
        for _ in 0..40 {
            seen.push(get(stub.addr(), "/p").await.0);
        }
        stub.shutdown().await;
        seen
    };
    assert_eq!(run().await, run().await);
}

#[tokio::test]
async fn a_configuration_that_cannot_be_served_is_refused_with_the_reason() {
    let cases = [
        (route("/p", Latency::Fixed { ms: 0.0 }, 1.5), "error_rate"),
        (route("/p", Latency::Fixed { ms: -1.0 }, 0.0), "latency"),
        (
            route(
                "/p",
                Latency::Uniform {
                    min_ms: 9.0,
                    max_ms: 3.0,
                },
                0.0,
            ),
            "uniform",
        ),
        (
            route(
                "/p",
                Latency::LogNormal {
                    median_ms: 0.0,
                    sigma: 0.3,
                },
                0.0,
            ),
            "log-normal",
        ),
        (
            Route {
                status: 99,
                ..route("/p", Latency::Fixed { ms: 0.0 }, 0.0)
            },
            "status",
        ),
        (route("no-slash", Latency::Fixed { ms: 0.0 }, 0.0), "path"),
    ];
    for (r, word) in cases {
        let err = Stub::start(
            StubConfig {
                routes: vec![r],
                seed: 1,
            },
            "127.0.0.1:0".parse().unwrap(),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&err, StubError::Invalid(m) if m.contains(word)),
            "{word}: {err}"
        );
    }
}
