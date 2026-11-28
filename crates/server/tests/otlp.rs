//! S3.3: the live OTLP/HTTP receiver. Same storage path and de-duplication as the file import,
//! loopback only (R19).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use rusqlite::Connection;
use serde_json::json;
use server::otlp::{
    DEFAULT_BODY_LIMIT, DEFAULT_OTLP_ADDR, DbSpanSink, otlp_app, otlp_app_with_limit,
};
use tempfile::TempDir;
use tower::ServiceExt;

const T1: &str = "0123456789abcdef0123456789abcdef";

fn open_db(dir: &TempDir) -> Connection {
    open_with(
        &StoreFiles {
            db: &dir.path().join("workbench.db"),
            graph: None,
            backup_dir: &dir.path().join("b"),
        },
        MIGRATIONS,
        "20261128T000000Z",
    )
    .unwrap()
}

fn doc(ids: &[&str]) -> Vec<u8> {
    let spans: Vec<_> = ids
        .iter()
        .map(|id| {
            json!({"traceId": T1, "spanId": id, "name": "op", "kind": 2,
                   "startTimeUnixNano": "10", "endTimeUnixNano": "20",
                   "attributes": [{"key": "rpc.system", "value": {"stringValue": "grpc"}}]})
        })
        .collect();
    json!({"resourceSpans": [{
        "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "checkout"}}]},
        "scopeSpans": [{"spans": spans}]}]})
    .to_string()
    .into_bytes()
}

struct Rig {
    dir: TempDir,
    app: axum::Router,
}

fn rig() -> Rig {
    let dir = TempDir::new().unwrap();
    drop(open_db(&dir));
    Rig {
        app: otlp_app(Arc::new(DbSpanSink::open(dir.path()).unwrap())),
        dir,
    }
}

impl Rig {
    fn count(&self) -> i64 {
        Connection::open(self.dir.path().join("workbench.db"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM spans", [], |r| r.get(0))
            .unwrap()
    }

    async fn post(
        &self,
        content_type: &str,
        extra: &[(&str, &str)],
        body: Vec<u8>,
    ) -> (StatusCode, String) {
        let mut req = Request::builder()
            .method("POST")
            .uri("/v1/traces")
            .header(header::CONTENT_TYPE, content_type);
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        let resp = self
            .app
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }
}

#[tokio::test]
async fn spans_posted_as_otlp_json_are_stored() {
    let r = rig();
    let (status, body) = r
        .post(
            "application/json",
            &[],
            doc(&["1111111111111111", "2222222222222222"]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, r#"{"partialSuccess":{}}"#);
    assert_eq!(r.count(), 2);
    // A charset parameter is fine.
    let (status, _) = r
        .post(
            "application/json; charset=utf-8",
            &[],
            doc(&["3333333333333333"]),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(r.count(), 3);
}

#[tokio::test]
async fn the_same_batch_twice_changes_nothing() {
    let r = rig();
    let batch = doc(&["1111111111111111", "2222222222222222"]);
    r.post("application/json", &[], batch.clone()).await;
    let (status, _) = r.post("application/json", &[], batch).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(r.count(), 2);
}

#[tokio::test]
async fn a_request_is_stored_exactly_as_the_file_import_would_store_it() {
    let r = rig();
    let batch = doc(&["1111111111111111", "2222222222222222"]);
    r.post("application/json", &[], batch.clone()).await;
    // The reference: the S3.2 importer on a second database.
    let dir = TempDir::new().unwrap();
    let mut c = open_db(&dir);
    telemetry::import::import_bytes(&mut c, &batch, "f.json").unwrap();
    let dump = |c: &Connection| -> Vec<String> {
        let mut st = c.prepare("SELECT trace_id||span_id||service||name||kind||start_unix_nano||end_unix_nano||attributes_json||links_json FROM spans ORDER BY 1").unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let live = Connection::open(r.dir.path().join("workbench.db")).unwrap();
    assert_eq!(dump(&live), dump(&c));
}

#[tokio::test]
async fn a_malformed_batch_is_a_400_that_names_the_record_and_stores_nothing() {
    let r = rig();
    let mut bad: serde_json::Value =
        serde_json::from_slice(&doc(&["1111111111111111", "2222222222222222"])).unwrap();
    bad["resourceSpans"][0]["scopeSpans"][0]["spans"][1]["traceId"] = json!("nope");
    let (status, body) = r
        .post("application/json", &[], bad.to_string().into_bytes())
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body.contains("spans[1]") && body.contains("traceId"),
        "{body}"
    );
    assert_eq!(r.count(), 0);
    let (status, body) = r
        .post("application/json", &[], b"{ not json".to_vec())
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn protobuf_and_compressed_bodies_are_refused_with_a_hint() {
    let r = rig();
    let (status, body) = r.post("application/x-protobuf", &[], vec![1, 2, 3]).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(body.contains("json"), "{body}");
    let (status, body) = r
        .post(
            "application/json",
            &[("content-encoding", "gzip")],
            doc(&["1111111111111111"]),
        )
        .await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(body.contains("compression"), "{body}");
    assert_eq!(r.count(), 0);
}

#[tokio::test]
async fn an_oversized_body_is_refused() {
    let dir = TempDir::new().unwrap();
    drop(open_db(&dir));
    let app = otlp_app_with_limit(Arc::new(DbSpanSink::open(dir.path()).unwrap()), 200);
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/traces")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(doc(&["1111111111111111"])))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(DEFAULT_BODY_LIMIT, 16 * 1024 * 1024);
}

#[tokio::test]
async fn only_post_to_the_traces_path_is_served() {
    let r = rig();
    for (method, uri, want) in [
        ("GET", "/v1/traces", StatusCode::METHOD_NOT_ALLOWED),
        ("POST", "/v1/metrics", StatusCode::NOT_FOUND),
        ("GET", "/", StatusCode::NOT_FOUND),
    ] {
        let resp = r
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), want, "{method} {uri}");
    }
}

#[tokio::test]
async fn a_browser_page_cannot_post_telemetry() {
    // The same Host and Origin checks as the API.
    let r = rig();
    for headers in [
        vec![("host", "evil.example.com")],
        vec![("origin", "https://evil.example.com")],
    ] {
        let (status, _) = r
            .post("application/json", &headers, doc(&["1111111111111111"]))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{headers:?}");
    }
    assert_eq!(r.count(), 0);
    let (status, _) = r
        .post(
            "application/json",
            &[("host", "localhost:4318")],
            doc(&["1111111111111111"]),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn the_receiver_listens_on_4318_and_only_on_loopback() {
    assert_eq!(
        DEFAULT_OTLP_ADDR,
        "127.0.0.1:4318".parse::<SocketAddr>().unwrap()
    );
    let r = rig();
    for bad in ["0.0.0.0:0", "192.168.1.20:0", "[::]:0"] {
        let sink = Arc::new(DbSpanSink::open(r.dir.path()).unwrap());
        let err = server::otlp::serve_otlp(bad.parse().unwrap(), sink)
            .await
            .unwrap_err();
        assert!(
            matches!(err, server::ServerError::NotLoopback { .. }),
            "{bad}: {err}"
        );
    }
}

#[tokio::test]
async fn a_real_socket_round_trip_works() {
    let r = rig();
    let listener = server::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = r.app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let body = doc(&["1111111111111111"]);
    let out = tokio::task::spawn_blocking(move || {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        let head = format!(
            "POST /v1/traces HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(&body).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    })
    .await
    .unwrap();
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    assert_eq!(r.count(), 1);
}

#[tokio::test]
async fn a_chunked_body_with_no_length_is_cut_off_at_the_limit() {
    let dir = TempDir::new().unwrap();
    drop(open_db(&dir));
    let app = otlp_app_with_limit(Arc::new(DbSpanSink::open(dir.path()).unwrap()), 1000);
    let listener = server::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let out = tokio::task::spawn_blocking(move || {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        let head = format!(
            "POST /v1/traces HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        );
        let _ = s.write_all(head.as_bytes());
        for _ in 0..50 {
            // The server may answer and close before we finish: a write error is then expected.
            if s.write_all(format!("64\r\n{}\r\n", " ".repeat(100)).as_bytes()).is_err() {
                break;
            }
        }
        let _ = s.write_all(b"0\r\n\r\n");
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    })
    .await
    .unwrap();
    assert!(out.starts_with("HTTP/1.1 413"), "{out}");
}

#[tokio::test]
async fn an_error_never_echoes_attribute_values() {
    let r = rig();
    let mut bad: serde_json::Value = serde_json::from_slice(&doc(&["1111111111111111"])).unwrap();
    bad["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["attributes"] = json!([{"key": "http.request.header.authorization", "value": {"stringValue": "Bearer SECRETTOKEN123"}}]);
    bad["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["name"] = json!(7);
    let (status, body) = r
        .post("application/json", &[], bad.to_string().into_bytes())
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!body.contains("SECRETTOKEN123"), "{body}");
    // A long bad id is cut short in the message.
    let mut bad_id: serde_json::Value =
        serde_json::from_slice(&doc(&["1111111111111111"])).unwrap();
    bad_id["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["traceId"] =
        json!("SECRETTOKEN123SECRETTOKEN123SECRETTOKEN123");
    let (_, body) = r
        .post("application/json", &[], bad_id.to_string().into_bytes())
        .await;
    assert!(!body.contains("SECRETTOKEN123SECRET"), "{body}");
}
