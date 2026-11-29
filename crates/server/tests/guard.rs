//! Browser-facing protections for a loopback-only server with no authentication: a web page on
//! another origin, or a DNS-rebinding attacker, must not be able to use the API.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn send(
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, axum::http::HeaderMap, serde_json::Value) {
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let response = server::app()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, headers, json)
}

const API: &str = "/api/projects/p1/stages";

#[tokio::test]
async fn loopback_host_names_are_accepted() {
    for host in [
        "127.0.0.1:7878",
        "127.0.0.1",
        "localhost:7878",
        "LOCALHOST:7878",
        "[::1]:7878",
        "[::1]",
    ] {
        let (status, _, _) = send("GET", API, &[("host", host)]).await;
        assert_eq!(
            status,
            StatusCode::NOT_IMPLEMENTED,
            "Host {host} was refused"
        );
    }
}

#[tokio::test]
async fn other_host_names_are_refused_on_api_and_ui_paths() {
    // DNS rebinding: the attacker's page reaches us under the attacker's own name.
    for host in [
        "evil.example",
        "evil.example:7878",
        "localhost.evil.example",
        "127.0.0.1.evil.example:7878",
        "192.168.1.20:7878",
        "[::ffff:192.168.1.20]:7878",
    ] {
        for path in [API, "/"] {
            let (status, _, json) = send("GET", path, &[("host", host)]).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "Host {host} on {path}");
            assert_eq!(json["code"], "forbidden_host");
            assert_eq!(json["detail"], serde_json::Value::Null);
            assert!(json["message"].as_str().unwrap().contains("loopback"));
        }
    }
}

#[tokio::test]
async fn requests_without_a_host_header_are_not_browser_requests_and_are_allowed() {
    let (status, _, _) = send("GET", API, &[]).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
}

#[tokio::test]
async fn cross_origin_requests_are_refused_even_without_a_preflight() {
    // A bodiless POST is a "simple" request: the browser sends it without asking first.
    let start = "/api/projects/p1/stages/topology/start";
    for origin in [
        "https://evil.example",
        "http://localhost:3000",
        "null",
        "http://127.0.0.1.evil.example:7878",
    ] {
        let (status, _, json) = send(
            "POST",
            start,
            &[("host", "127.0.0.1:7878"), ("origin", origin)],
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "Origin {origin}");
        assert_eq!(json["code"], "forbidden_origin", "Origin {origin}");
    }
}

#[tokio::test]
async fn the_ui_origin_itself_is_accepted() {
    let start = "/api/projects/p1/stages/topology/start";
    for (host, origin) in [
        ("127.0.0.1:7878", "http://127.0.0.1:7878"),
        ("localhost:7878", "http://localhost:7878"),
        ("[::1]:7878", "http://[::1]:7878"),
    ] {
        let (status, _, _) = send("POST", start, &[("host", host), ("origin", origin)]).await;
        assert_eq!(
            status,
            StatusCode::NOT_IMPLEMENTED,
            "Origin {origin} with Host {host}"
        );
    }
}

#[tokio::test]
async fn every_response_forbids_framing_and_sniffing() {
    for (path, host) in [
        (API, "127.0.0.1:7878"),
        ("/", "127.0.0.1:7878"),
        ("/api/nope", "127.0.0.1:7878"),
        (API, "evil.example"),
    ] {
        let (_, headers, _) = send("GET", path, &[("host", host)]).await;
        let h = |name: &str| headers.get(name).map(|v| v.to_str().unwrap().to_owned());
        assert_eq!(
            h("x-content-type-options").as_deref(),
            Some("nosniff"),
            "{path} {host}"
        );
        assert_eq!(
            h("x-frame-options").as_deref(),
            Some("DENY"),
            "{path} {host}"
        );
        assert_eq!(
            h("content-security-policy").as_deref(),
            Some("frame-ancestors 'none'"),
            "{path} {host}"
        );
        assert_eq!(
            h("referrer-policy").as_deref(),
            Some("no-referrer"),
            "{path} {host}"
        );
    }
}

async fn send_request(req: Request<Body>) -> (StatusCode, serde_json::Value) {
    let response = server::app().oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test]
async fn a_host_header_that_is_not_text_is_refused_not_ignored() {
    let req = Request::builder()
        .uri(API)
        .header(
            "host",
            axum::http::HeaderValue::from_bytes(&[0xff, 0xfe]).unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let (status, json) = send_request(req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(json["code"], "forbidden_host");
}

#[tokio::test]
async fn more_than_one_host_or_origin_header_is_refused() {
    let two_hosts = Request::builder()
        .uri(API)
        .header("host", "127.0.0.1:7878")
        .header("host", "evil.example")
        .body(Body::empty())
        .unwrap();
    let (status, json) = send_request(two_hosts).await;
    assert_eq!(
        (status, json["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("forbidden_host"))
    );

    let two_origins = Request::builder()
        .method("POST")
        .uri("/api/projects/p1/stages/topology/start")
        .header("host", "127.0.0.1:7878")
        .header("origin", "http://127.0.0.1:7878")
        .header("origin", "https://evil.example")
        .body(Body::empty())
        .unwrap();
    let (status, json) = send_request(two_origins).await;
    assert_eq!(
        (status, json["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("forbidden_origin"))
    );
}

#[tokio::test]
async fn an_absolute_form_or_http2_authority_is_checked_like_a_host_header() {
    // HTTP/2 carries the host as :authority, which the server sees as the URI's authority and not
    // as a Host header; HTTP/1.1 clients may also send an absolute-form request line.
    for (uri, expected) in [
        ("http://evil.example/api/projects", StatusCode::FORBIDDEN),
        ("http://evil.example:7878/", StatusCode::FORBIDDEN),
        (
            "http://127.0.0.1:7878/api/projects/p1/stages",
            StatusCode::NOT_IMPLEMENTED,
        ),
        (
            "http://localhost/api/projects/p1/stages",
            StatusCode::NOT_IMPLEMENTED,
        ),
    ] {
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let (status, json) = send_request(req).await;
        assert_eq!(status, expected, "{uri}");
        if expected == StatusCode::FORBIDDEN {
            assert_eq!(json["code"], "forbidden_host", "{uri}");
        }
    }
    // The authority also stands in for a missing Host when an Origin is compared with it.
    let req = Request::builder()
        .method("POST")
        .uri("http://127.0.0.1:7878/api/projects/p1/stages/topology/start")
        .header("origin", "http://127.0.0.1:9999")
        .body(Body::empty())
        .unwrap();
    let (status, json) = send_request(req).await;
    assert_eq!(
        (status, json["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("forbidden_origin"))
    );
}

#[tokio::test]
async fn trailing_dot_and_userinfo_tricks_are_refused() {
    for host in [
        "localhost.",
        "127.0.0.1@evil.example",
        "evil.example:80@127.0.0.1",
        "[0:0:0:0:0:0:0:1]",
    ] {
        let (status, _, json) = send("GET", API, &[("host", host)]).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "Host {host}");
        assert_eq!(json["code"], "forbidden_host");
    }
}
