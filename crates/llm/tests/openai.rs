//! S2.3: the provider trait and the OpenAI chat-completions adapter, against a loopback mock.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Mock, Reply, completion};
use llm::config::{ProviderId, ProviderKeys};
use llm::openai::{OpenAiCompatible, Profile};
use llm::provider::{ChatRequest, OutputSchema, Provider, ProviderError};

const KEY: &str = "sk-proj-FAKEFAKEFAKEFAKE1234567890";

fn keys() -> ProviderKeys {
    ProviderKeys::from_env(|n| (n == "OPENAI_API_KEY").then(|| KEY.to_owned()))
}

fn adapter(base_url: &str) -> (OpenAiCompatible, Arc<Mutex<Vec<Duration>>>) {
    let k = keys();
    let slept = Arc::new(Mutex::new(Vec::new()));
    let s2 = Arc::clone(&slept);
    let a = OpenAiCompatible::new(
        Profile::openai().with_base_url(base_url),
        k.key(ProviderId::OpenAi).unwrap().clone(),
        k.redactor(),
    )
    .with_backoff(Duration::from_millis(10), move |d| {
        s2.lock().unwrap().push(d);
    });
    (a, slept)
}

fn request(k: &ProviderKeys) -> ChatRequest {
    let r = k.redactor();
    ChatRequest::new(
        "gpt-test",
        r.redact_text("You are an SRE."),
        r.redact_text("Hello"),
    )
}

#[test]
fn a_chat_returns_content_and_token_usage() {
    let mock = Mock::start(vec![Reply::Json(200, completion("{\"ok\":true}", 11, 7))]);
    let (a, _) = adapter(&mock.base_url);
    let out = a.chat(&request(&keys())).unwrap();
    assert_eq!(out.content.as_str(), "{\"ok\":true}");
    assert_eq!(out.usage.input_tokens, 11);
    assert_eq!(out.usage.output_tokens, 7);
    let seen = &mock.requests()[0];
    assert!(seen.path.ends_with("/chat/completions"), "{}", seen.path);
    assert_eq!(
        seen.authorization.as_deref(),
        Some(&*format!("Bearer {KEY}"))
    );
    let body: serde_json::Value = serde_json::from_str(&seen.body).unwrap();
    assert_eq!(body["model"], "gpt-test");
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][1]["content"], "Hello");
}

#[test]
fn a_schema_is_sent_as_json_schema_structured_output() {
    let mock = Mock::start(vec![Reply::Json(200, completion("{}", 1, 1))]);
    let (a, _) = adapter(&mock.base_url);
    assert!(a.supports_json_schema());
    let req = request(&keys()).with_schema(OutputSchema::new(
        "answer",
        serde_json::json!({"type": "object", "properties": {"x": {"type": "integer"}}}),
    ));
    a.chat(&req).unwrap();
    let body: serde_json::Value = serde_json::from_str(&mock.requests()[0].body).unwrap();
    assert_eq!(body["response_format"]["type"], "json_schema");
    assert_eq!(body["response_format"]["json_schema"]["name"], "answer");
    assert_eq!(body["response_format"]["json_schema"]["strict"], true);
    assert_eq!(
        body["response_format"]["json_schema"]["schema"]["properties"]["x"]["type"],
        "integer"
    );
}

#[test]
fn retries_twice_with_exponential_backoff_on_429_and_5xx_then_succeeds() {
    let mock = Mock::start(vec![
        Reply::Json(429, r#"{"error":"slow down"}"#.into()),
        Reply::Json(503, r#"{"error":"down"}"#.into()),
        Reply::Json(200, completion("done", 1, 1)),
    ]);
    let (a, slept) = adapter(&mock.base_url);
    let out = a.chat(&request(&keys())).unwrap();
    assert_eq!(out.content.as_str(), "done");
    assert_eq!(mock.requests().len(), 3, "one call and two retries");
    assert_eq!(
        *slept.lock().unwrap(),
        [Duration::from_millis(10), Duration::from_millis(20)]
    );
}

#[test]
fn gives_up_after_two_retries() {
    let mock = Mock::start(vec![
        Reply::Json(500, "{}".into()),
        Reply::Json(500, "{}".into()),
        Reply::Json(500, "{}".into()),
        Reply::Json(200, completion("never", 1, 1)),
    ]);
    let (a, _) = adapter(&mock.base_url);
    let err = a.chat(&request(&keys())).unwrap_err();
    assert!(
        matches!(err, ProviderError::Server { status: 500 }),
        "{err:?}"
    );
    assert_eq!(mock.requests().len(), 3);
}

#[test]
fn a_rate_limit_that_persists_is_reported_as_such() {
    let mock = Mock::start(vec![Reply::Json(429, "{}".into()); 3]);
    let (a, _) = adapter(&mock.base_url);
    assert!(matches!(
        a.chat(&request(&keys())).unwrap_err(),
        ProviderError::RateLimited
    ));
}

#[test]
fn a_timeout_is_retried_and_then_reported() {
    let mock = Mock::start(vec![Reply::Hang(Duration::from_secs(2)); 3]);
    let (a, slept) = adapter(&mock.base_url);
    let a = a.with_timeout(Duration::from_millis(150));
    let started = Instant::now();
    let err = a.chat(&request(&keys())).unwrap_err();
    assert!(matches!(err, ProviderError::Timeout), "{err:?}");
    assert_eq!(mock.requests().len(), 3);
    assert_eq!(slept.lock().unwrap().len(), 2);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_client_error_is_not_retried() {
    let mock = Mock::start(vec![
        Reply::Json(401, r#"{"error":{"message":"bad key"}}"#.into()),
        Reply::Json(200, completion("never", 1, 1)),
    ]);
    let (a, slept) = adapter(&mock.base_url);
    let err = a.chat(&request(&keys())).unwrap_err();
    assert!(
        matches!(err, ProviderError::Rejected { status: 401, .. }),
        "{err:?}"
    );
    assert_eq!(mock.requests().len(), 1);
    assert!(slept.lock().unwrap().is_empty());
}

#[test]
fn the_default_timeout_is_120_seconds_and_two_retries() {
    let (a, _) = adapter("http://127.0.0.1:1/v1");
    assert_eq!(a.timeout(), Duration::from_secs(120));
    assert_eq!(a.max_retries(), 2);
}

#[test]
fn the_base_url_is_configurable() {
    let mock = Mock::start(vec![Reply::Json(200, completion("hi", 1, 1))]);
    let (a, _) = adapter(&format!("{}/", mock.base_url)); // a trailing slash is tolerated
    a.chat(&request(&keys())).unwrap();
    assert!(mock.requests()[0].path.ends_with("/v1/chat/completions"));
}

#[test]
fn a_malformed_body_is_an_error_not_a_panic() {
    let mock = Mock::start(vec![Reply::Json(200, r#"{"choices":[]}"#.into())]);
    let (a, _) = adapter(&mock.base_url);
    assert!(matches!(
        a.chat(&request(&keys())).unwrap_err(),
        ProviderError::BadResponse(_)
    ));
}

#[test]
fn the_key_never_appears_in_an_error_or_in_a_model_response() {
    // A provider that echoes the key in its error body, and one that echoes it in content.
    let mock = Mock::start(vec![
        Reply::Json(400, format!(r#"{{"error":"bad key {KEY}"}}"#)),
        Reply::Json(200, completion(&format!("your key is {KEY}"), 1, 1)),
    ]);
    let (a, _) = adapter(&mock.base_url);
    let err = a.chat(&request(&keys())).unwrap_err();
    assert!(!format!("{err} {err:?}").contains(KEY));
    let out = a.chat(&request(&keys())).unwrap();
    assert!(!out.content.as_str().contains(KEY));
}

#[test]
fn text_sent_to_the_model_has_the_registered_key_removed() {
    // The request type holds redacted text only, so a key in the prompt is gone before it is sent.
    let k = keys();
    let r = k.redactor();
    let req = ChatRequest::new(
        "gpt-test",
        r.redact_text(&format!("system {KEY}")),
        r.redact_text("-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkq\n-----END PRIVATE KEY-----"),
    );
    let mock = Mock::start(vec![Reply::Json(200, completion("ok", 1, 1))]);
    let (a, _) = adapter(&mock.base_url);
    a.chat(&req).unwrap();
    let body = &mock.requests()[0].body;
    assert!(!body.contains(KEY));
    assert!(!body.contains("MIIEvQIBADANBgkq"));
}

#[test]
fn a_response_without_usage_is_an_error_not_zero_tokens() {
    let mock = Mock::start(vec![Reply::Json(
        200,
        r#"{"choices":[{"message":{"content":"x"}}]}"#.into(),
    )]);
    let (a, _) = adapter(&mock.base_url);
    assert!(matches!(
        a.chat(&request(&keys())).unwrap_err(),
        ProviderError::BadResponse(_)
    ));
}

#[test]
fn a_redirect_is_not_followed() {
    // A redirect would carry the Authorization header to another host.
    let mock = Mock::start(vec![Reply::Json(302, "{}".into())]);
    let (a, _) = adapter(&mock.base_url);
    let err = a.chat(&request(&keys())).unwrap_err();
    assert!(
        matches!(err, ProviderError::Rejected { status: 302, .. }),
        "{err:?}"
    );
    assert_eq!(mock.requests().len(), 1);
}

#[test]
fn a_provider_without_schema_support_gets_json_mode() {
    use llm::openai::Structured;
    let k = keys();
    let mock = Mock::start(vec![Reply::Json(200, completion("{}", 1, 1))]);
    let a = OpenAiCompatible::new(
        Profile::openai()
            .with_base_url(&mock.base_url)
            .with_structured(Structured::JsonMode),
        k.key(ProviderId::OpenAi).unwrap().clone(),
        k.redactor(),
    );
    assert!(!a.supports_json_schema());
    let req = request(&k).with_schema(OutputSchema::new(
        "a",
        serde_json::json!({"type": "object"}),
    ));
    a.chat(&req).unwrap();
    let body: serde_json::Value = serde_json::from_str(&mock.requests()[0].body).unwrap();
    assert_eq!(
        body["response_format"],
        serde_json::json!({"type": "json_object"})
    );
}
