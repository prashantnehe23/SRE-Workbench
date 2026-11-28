//! S2.4: Mistral is selectable per project and per stage, and one suite passes against the
//! recorded OpenAI and the recorded Mistral responses.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use common::{Mock, Reply};
use llm::config::{ProviderId, ProviderKeys};
use llm::openai::{OpenAiCompatible, Profile};
use llm::provider::{ChatRequest, OutputSchema, Provider, ProviderError};
use llm::select::{Choice, ModelConfig};
use sre_core::Stage;

const OPENAI_KEY: &str = "sk-proj-FAKEFAKEFAKEFAKE1234567890";
const MISTRAL_KEY: &str = "Zq9XfAKEmistralKEY0123456789abcdEFghij";

fn keys() -> ProviderKeys {
    ProviderKeys::from_env(|n| match n {
        "OPENAI_API_KEY" => Some(OPENAI_KEY.into()),
        "MISTRAL_API_KEY" => Some(MISTRAL_KEY.into()),
        _ => None,
    })
}

fn recorded(vendor: &str, name: &str) -> String {
    let path = format!(
        "{}/tests/recorded/{vendor}/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

struct Vendor {
    dir: &'static str,
    id: ProviderId,
    key: &'static str,
    profile: fn() -> Profile,
    max_tokens_field: &'static str,
    unauthorized_message: &'static str,
}

const VENDORS: [Vendor; 2] = [
    Vendor {
        dir: "openai",
        id: ProviderId::OpenAi,
        key: OPENAI_KEY,
        profile: Profile::openai,
        max_tokens_field: "max_completion_tokens",
        unauthorized_message: "Incorrect API key provided.",
    },
    Vendor {
        dir: "mistral",
        id: ProviderId::Mistral,
        key: MISTRAL_KEY,
        profile: Profile::mistral,
        max_tokens_field: "max_tokens",
        unauthorized_message: "Unauthorized",
    },
];

fn adapter(v: &Vendor, base_url: &str) -> OpenAiCompatible {
    let k = keys();
    OpenAiCompatible::new(
        (v.profile)().with_base_url(base_url),
        k.key(v.id).unwrap().clone(),
        k.redactor(),
    )
    .with_backoff(Duration::from_millis(1), |_| {})
}

fn request() -> ChatRequest {
    let r = keys().redactor();
    ChatRequest::new("model-x", r.redact_text("system"), r.redact_text("user"))
        .with_schema(OutputSchema::new(
            "verdict",
            serde_json::json!({"type": "object", "properties": {"verdict": {"type": "string"}}}),
        ))
        .with_max_output_tokens(256)
}

/// The suite: run for every vendor against that vendor's recorded responses.
#[test]
fn the_same_suite_passes_for_every_recorded_vendor() {
    for v in &VENDORS {
        // 1. A recorded success gives content and usage, authenticated with this vendor's key.
        let mock = Mock::start(vec![Reply::Json(200, recorded(v.dir, "ok"))]);
        let a = adapter(v, &mock.base_url);
        assert_eq!(a.id(), v.id, "{}", v.dir);
        assert!(a.supports_json_schema(), "{}", v.dir);
        let out = a.chat(&request()).unwrap();
        assert_eq!(
            out.content.as_str(),
            r#"{"verdict":"ok","items":[1,2]}"#,
            "{}",
            v.dir
        );
        assert_eq!(
            (out.usage.input_tokens, out.usage.output_tokens),
            (120, 18),
            "{}",
            v.dir
        );
        let seen = &mock.requests()[0];
        assert_eq!(
            seen.authorization.as_deref(),
            Some(&*format!("Bearer {}", v.key))
        );
        let body: serde_json::Value = serde_json::from_str(&seen.body).unwrap();
        assert_eq!(body["response_format"]["type"], "json_schema", "{}", v.dir);
        assert_eq!(body[v.max_tokens_field], 256, "{}", v.dir);

        // 2. A recorded auth failure is a non-retried rejection that carries the message.
        let mock = Mock::start(vec![Reply::Json(401, recorded(v.dir, "unauthorized"))]);
        let err = adapter(v, &mock.base_url).chat(&request()).unwrap_err();
        let ProviderError::Rejected {
            status: 401,
            message,
        } = err
        else {
            panic!("{}: {err:?}", v.dir)
        };
        assert_eq!(message, v.unauthorized_message, "{}", v.dir);
        assert_eq!(mock.requests().len(), 1, "{}", v.dir);
    }
}

#[test]
fn mistral_defaults_to_its_own_endpoint() {
    assert_eq!(Profile::mistral().base_url, "https://api.mistral.ai/v1");
    assert_eq!(Profile::openai().base_url, "https://api.openai.com/v1");
}

#[test]
fn the_provider_is_chosen_per_project_and_per_stage() {
    let config = ModelConfig::from_json(
        r#"{"default":{"provider":"openai","model":"gpt-x"},
            "stages":{"fmea":{"provider":"mistral","model":"mistral-large-latest"}}}"#,
    )
    .unwrap();
    assert_eq!(
        config.choice_for(Stage::Journey, None),
        Choice::new(ProviderId::OpenAi, "gpt-x")
    );
    assert_eq!(
        config.choice_for(Stage::Fmea, None),
        Choice::new(ProviderId::Mistral, "mistral-large-latest")
    );
    // A per-run request (the API's startStage body) wins over both.
    let asked = Choice::new(ProviderId::Mistral, "small");
    assert_eq!(
        config.choice_for(Stage::Journey, Some(asked.clone())),
        asked
    );
    // A different project has its own configuration.
    let other = ModelConfig::new(Choice::new(ProviderId::Mistral, "m"));
    assert_eq!(
        other.choice_for(Stage::Fmea, None).provider,
        ProviderId::Mistral
    );
}

#[test]
fn a_bad_configuration_is_rejected_with_a_reason() {
    for bad in [
        r#"{"default":{"provider":"anthropic","model":"x"}}"#,
        r#"{"default":{"provider":"openai","model":""}}"#,
        r#"{"default":{"provider":"openai","model":"x"},"stages":{"nonsense":{"provider":"openai","model":"x"}}}"#,
        r#"{"stages":{}}"#,
    ] {
        assert!(ModelConfig::from_json(bad).is_err(), "{bad}");
    }
}

#[test]
fn building_a_provider_needs_its_key_and_names_the_variable() {
    let only_openai =
        ProviderKeys::from_env(|n| (n == "OPENAI_API_KEY").then(|| OPENAI_KEY.into()));
    assert!(
        Choice::new(ProviderId::OpenAi, "m")
            .build(&only_openai)
            .is_ok()
    );
    let err = Choice::new(ProviderId::Mistral, "m")
        .build(&only_openai)
        .err()
        .unwrap();
    assert!(err.to_string().contains("MISTRAL_API_KEY"), "{err}");
    let p = Choice::new(ProviderId::Mistral, "m")
        .build(&keys())
        .unwrap();
    assert_eq!(p.id(), ProviderId::Mistral);
}
