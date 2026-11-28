use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

#[tokio::test]
async fn root_serves_placeholder_page() {
    let response = server::app()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response.headers()["content-type"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(content_type.starts_with("text/html"), "got {content_type}");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&body).contains("SRE Workbench"));
}

#[test]
fn default_bind_address_is_loopback_only() {
    // R19: the server binds to 127.0.0.1 only.
    assert!(server::DEFAULT_ADDR.ip().is_loopback());
}
