//! S0.5: UI assets are embedded in the binary.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

async fn get(uri: &str) -> (StatusCode, String, Vec<u8>) {
    let response = server::app()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    (
        status,
        content_type,
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
}

#[test]
fn index_html_is_embedded() {
    let index = server::ui::asset("index.html").expect("index.html is embedded in the binary");
    assert!(String::from_utf8_lossy(&index.bytes).contains("SRE Workbench"));
}

#[tokio::test]
async fn root_serves_the_embedded_index_with_a_html_content_type() {
    let (status, content_type, body) = get("/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/html"), "{content_type}");
    assert_eq!(body, server::ui::asset("index.html").unwrap().bytes);
}

#[tokio::test]
async fn built_ui_assets_are_served_with_their_content_type() {
    // Needs `npm run build`; `make check` builds the UI first. Skipped on a bare `cargo test`.
    let Some(js) = server::ui::asset_paths()
        .into_iter()
        .find(|p| p.ends_with(".js"))
    else {
        eprintln!("ui not built: skipping");
        return;
    };
    let (status, content_type, _) = get(&format!("/{js}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.contains("javascript"), "{content_type}");
}

#[tokio::test]
async fn unknown_ui_path_gets_the_standard_error_shape() {
    let (status, content_type, body) = get("/no/such/file.js").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(content_type.starts_with("application/json"));
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["code"], "not_found");
}
