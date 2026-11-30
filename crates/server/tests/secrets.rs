//! S0.8 / R12: no secret reaches a log or an API response.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sre_core::redact::Redactor;
use tower::ServiceExt;

const OPENAI_KEY: &str = "sk-proj-FAKEFAKEFAKEFAKEFAKE1234567890abcdefXYZ";
const MISTRAL_KEY: &str = "Zq9XfAKEmistralKEY0123456789abcdEFghij";
const PEM: &str = "-----BEGIN RSA PRIVATE KEY-----\nMIIFAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKE0123456789\nabcdefFAKEFAKEFAKEFAKEFAKE9876543210\n-----END RSA PRIVATE KEY-----";

fn redactor() -> Arc<Redactor> {
    Arc::new(Redactor::standard().with_secret(MISTRAL_KEY))
}

fn assert_no_secrets(text: &str) {
    for secret in [
        OPENAI_KEY,
        MISTRAL_KEY,
        "MIIFAKE",
        "abcdefFAKE",
        "BEGIN RSA PRIVATE KEY",
    ] {
        assert!(!text.contains(secret), "`{secret}` leaked: {text}");
    }
}

// ---- the log path

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Buffer {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[test]
fn log_lines_never_contain_a_key_or_a_private_key_block() {
    let buffer = Buffer::default();
    let log = server::logging::Logger::new(redactor(), Box::new(buffer.clone()));
    log.info(format!("loaded key {OPENAI_KEY}"));
    log.warn(format!("provider rejected {MISTRAL_KEY}"));
    log.error(format!("bad config:\n{PEM}\nend"));
    let out = buffer.text();
    assert_no_secrets(&out);
    // Structured: one JSON object per line, whatever the message contained.
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "{out}");
    let levels: Vec<String> = lines
        .iter()
        .map(|l| {
            serde_json::from_str::<Value>(l).unwrap()["level"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(levels, ["info", "warn", "error"]);
    for l in lines {
        let v: Value = serde_json::from_str(l).unwrap();
        assert!(v["msg"].is_string() && v["ts"].is_number(), "{l}");
    }
}

#[test]
fn text_around_a_secret_is_kept_in_the_log() {
    let buffer = Buffer::default();
    let log = server::logging::Logger::new(redactor(), Box::new(buffer.clone()));
    log.info(format!(
        "calling provider with {MISTRAL_KEY} for stage fmea"
    ));
    let v: Value = serde_json::from_str(buffer.text().trim()).unwrap();
    let msg = v["msg"].as_str().unwrap();
    assert!(
        msg.starts_with("calling provider with ") && msg.ends_with(" for stage fmea"),
        "{msg}"
    );
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path
                .file_name()
                .is_some_and(|n| n == "tests" || n == "target" || n == "node_modules")
            {
                continue;
            }
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// All log output goes through the redacting logger: no other code prints directly.
#[test]
fn nothing_prints_to_the_console_except_through_the_logger() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates");
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    assert!(
        files.len() > 20,
        "scan found too few files: {}",
        files.len()
    );
    // `conformance.rs` is test-support code that reports timings and never handles secrets; a build
    // script must print `cargo:` directives to cargo; `generate-secret-key.rs` prints a key it has
    // just made, once, which is its whole job. The logger alone may touch stderr or the panic hook.
    let print_macros = ["println!", "eprintln!", "print!(", "eprint!(", "dbg!("];
    let channels = [
        "stdout()",
        "stderr()",
        "process::exit",
        "set_hook",
        "take_hook",
    ];
    for file in files {
        let rel = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(&file).unwrap();
        if !(rel.ends_with("graph/src/conformance.rs")
            || rel.ends_with("server/build.rs")
            || rel.ends_with("server/src/bin/generate-secret-key.rs"))
        {
            for needle in print_macros {
                assert!(
                    !text.contains(needle),
                    "{rel} prints directly with `{needle}`; use the logger"
                );
            }
        }
        if !rel.ends_with("server/src/logging.rs") {
            for needle in channels {
                assert!(
                    !text.contains(needle),
                    "{rel} uses `{needle}`; only the logger may write to the console"
                );
            }
        }
    }
}

// ---- panics

#[test]
fn a_panic_message_is_redacted_before_it_is_logged() {
    let buffer = Buffer::default();
    let log = Arc::new(server::logging::Logger::new(
        redactor(),
        Box::new(buffer.clone()),
    ));
    server::logging::install_panic_hook(log);
    let result = std::panic::catch_unwind(|| {
        panic!("exploded while using {MISTRAL_KEY}\n{PEM}");
    });
    let _ = std::panic::take_hook(); // restore the default hook for the other tests
    assert!(result.is_err());
    let out = buffer.text();
    assert_no_secrets(&out);
    let line: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(line["level"], "error");
    assert!(line["msg"].as_str().unwrap().contains("panic"), "{out}");
}

// ---- startup wiring

#[tokio::test]
async fn the_app_as_main_builds_it_knows_the_configured_keys() {
    let keys = llm::config::ProviderKeys::from_env(|name| match name {
        "MISTRAL_API_KEY" => Some(MISTRAL_KEY.to_owned()),
        _ => None,
    });
    let (status, _, body) = body_of(
        server::build_app(&keys, Arc::new(server::workspace::EmptyWorkspace)),
        &format!("/api/{MISTRAL_KEY}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_no_secrets(&body);
    // And `main` really uses it, not the key-blind `app()`.
    let main = include_str!("../src/main.rs");
    // `main` builds one redactor from the configured keys, gives it to its logger, and starts the
    // app with it; Settings then keeps it current as keys are typed.
    assert!(
        main.contains("SharedRedactor::new(keys.redactor())"),
        "main must build its redactor from the configured keys"
    );
    assert!(
        main.contains("server::startup_shared(&data_dir, shared,"),
        "main must start the app with that redactor"
    );
    assert!(
        include_str!("../src/lib.rs").contains("SharedRedactor::new(keys.redactor())"),
        "startup must build its redactor from the configured keys"
    );
    assert!(
        !main.contains("server::app("),
        "main must not use the key-blind app()"
    );
}

// ---- the API response path

async fn body_of(router: Router, uri: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    let response = router
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

fn leaky() -> Router {
    let router = Router::new()
        .route(
            "/api/leak-json",
            get(|| async {
                axum::Json(
                    json!({"error": format!("failed with {OPENAI_KEY}"), "excerpt": PEM, "ok": 1}),
                )
            }),
        )
        .route(
            "/api/leak-yaml",
            get(|| async {
                (
                    [("content-type", "application/yaml")],
                    format!("key: {MISTRAL_KEY}\n"),
                )
            }),
        )
        .route(
            "/api/binary",
            get(|| async {
                (
                    [("content-type", "application/json")],
                    vec![0xffu8, 0xfe, 0xfd],
                )
            }),
        )
        .route(
            "/not-api",
            get(|| async { ([("content-type", "text/plain")], MISTRAL_KEY) }),
        );
    server::protect(router, redactor())
}

#[tokio::test]
async fn an_api_response_that_contains_a_key_is_redacted() {
    let (status, headers, body) = body_of(leaky(), "/api/leak-json").await;
    assert_eq!(status, StatusCode::OK);
    assert_no_secrets(&body);
    let v: Value = serde_json::from_str(&body).expect("still valid JSON");
    assert_eq!(v["ok"], 1);
    assert!(
        headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("application/json")
    );
    // The declared length matches what is sent.
    if let Some(len) = headers.get("content-length") {
        assert_eq!(len.to_str().unwrap().parse::<usize>().unwrap(), body.len());
    }
    let (_, _, yaml) = body_of(leaky(), "/api/leak-yaml").await;
    assert_no_secrets(&yaml);
    assert!(yaml.starts_with("key: "), "{yaml}");
}

#[tokio::test]
async fn an_api_body_that_cannot_be_checked_is_not_sent() {
    // Fail closed: if the body is not text, it cannot be shown to be free of secrets.
    let (status, _, body) = body_of(leaky(), "/api/binary").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["code"], "unsafe_response");
}

#[tokio::test]
async fn only_api_responses_are_inspected_not_the_ui_files() {
    let (_, _, body) = body_of(leaky(), "/not-api").await;
    assert_eq!(body, MISTRAL_KEY, "the redaction layer is scoped to /api");
}

#[tokio::test]
async fn no_route_of_the_real_app_returns_a_configured_key_even_in_its_errors() {
    let app = server::app_with(redactor());
    let paths = [
        "/api/projects",
        "/api/projects/p1/stages",
        "/api/projects/p1/slis/sli1/evidence-trail",
        "/api/projects/p1/slos/slo1/export?format=openslo",
        "/api/no-such-route",
        "/",
    ];
    for path in paths {
        let (_, _, body) = body_of(app.clone(), path).await;
        assert_no_secrets(&body);
    }
    // An error message built from user-supplied text that happens to hold a key is redacted too.
    let (status, _, body) = body_of(app, &format!("/api/{MISTRAL_KEY}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_no_secrets(&body);
    let _ = ().into_response();
}
