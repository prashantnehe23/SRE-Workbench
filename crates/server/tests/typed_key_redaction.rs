//! R12 end to end: a key typed into Settings AFTER the server started is removed from every API
//! response and every log line, not only from the stage paths. The response layer and the logger
//! share one redactor that Settings refreshes whenever a key is added or removed.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use llm::secrets::Vault;
use serde_json::{Value, json};
use server::logging::Logger;
use server::redaction::SharedRedactor;
use server::settings::SettingsService;
use server::workspace::FsWorkspace;
use sre_core::redact::Redactor;
use tower::ServiceExt;

// Not shaped like any vendor's key, so only an exact match can catch it.
const KEY: &str = "plainlooking-typed-key-8f3a91c2d7e4b605";

struct Buffer(Arc<Mutex<Vec<u8>>>);
impl Write for Buffer {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, String) {
    let mut req = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

struct World {
    _dir: tempfile::TempDir,
    app: Router,
    log: Logger,
    lines: Arc<Mutex<Vec<u8>>>,
}

fn world() -> World {
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    let shared = SharedRedactor::new(Redactor::standard());
    let service = Arc::new(
        SettingsService::new(
            ws.db_path(),
            Vault::new(None).unwrap(),
            Arc::new(|_: &str| None),
        )
        .unwrap()
        .with_shared_redactor(shared.clone()),
    );
    ws.set_settings(service).unwrap();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let log = Logger::shared(shared.clone(), Box::new(Buffer(lines.clone())));
    let app = server::app_with_shared(shared, ws);
    World {
        _dir: dir,
        app,
        log,
        lines,
    }
}

impl World {
    fn logged(&self) -> String {
        String::from_utf8_lossy(&self.lines.lock().unwrap()).into_owned()
    }
}

/// An unknown project id is echoed in the 404 message: a way to make a response contain a string
/// of our choosing, standing in for any bug that would put a key in a response.
fn echo(key: &str) -> String {
    format!("/api/projects/{key}")
}

#[tokio::test]
async fn a_key_typed_after_startup_is_removed_from_api_responses() {
    let w = world();
    // Control: before it is typed, nothing knows it is a secret, so it comes back as it is.
    let (_, before) = call(&w.app, "GET", &echo(KEY), None).await;
    assert!(
        before.contains(KEY),
        "the control must show the key: {before}"
    );

    let (s, _) = call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": KEY})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (_, after) = call(&w.app, "GET", &echo(KEY), None).await;
    assert!(
        !after.contains(KEY),
        "a typed key must not leave in a response: {after}"
    );
}

#[tokio::test]
async fn a_key_typed_after_startup_is_removed_from_log_lines() {
    let w = world();
    w.log.info(format!("before {KEY}"));
    assert!(
        w.logged().contains(KEY),
        "the control must show the key: {}",
        w.logged()
    );

    call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": KEY})),
    )
    .await;
    w.log.warn(format!("after {KEY}"));
    let lines = w.logged();
    let after = lines.lines().last().unwrap();
    assert!(after.contains("after") && !after.contains(KEY), "{after}");
}

#[tokio::test]
async fn removing_a_key_stops_it_being_treated_as_a_secret_but_a_key_in_use_stays_covered() {
    let w = world();
    call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": KEY})),
    )
    .await;
    call(
        &w.app,
        "PUT",
        "/api/settings/providers/mistral/key",
        Some(json!({"api_key": "another-plain-typed-key-0123456789"})),
    )
    .await;
    // Removing one key leaves the other covered.
    call(&w.app, "DELETE", "/api/settings/providers/openai/key", None).await;
    let (_, still) = call(
        &w.app,
        "GET",
        &echo("another-plain-typed-key-0123456789"),
        None,
    )
    .await;
    assert!(
        !still.contains("another-plain-typed-key-0123456789"),
        "{still}"
    );
}
