//! S2.10: recorded responses keyed by request hash; record only when explicitly enabled; no test
//! can make a live call.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::{Mock, Reply, completion};
use llm::config::{ProviderId, ProviderKeys};
use llm::live::{check_target, is_loopback};
use llm::openai::{OpenAiCompatible, Profile};
use llm::provider::{ChatRequest, ChatResponse, OutputSchema, Provider, ProviderError, Usage};
use llm::replay::{Mode, RECORD_VAR, REPLAY_VAR, Recording, ReplayProvider};
use llm::select::Choice;
use llm::structured::{ValidityTally, run_structured};
use sre_core::Stage;
use sre_core::redact::Redactor;
use tempfile::TempDir;

const KEY: &str = "sk-proj-FAKEFAKEFAKEFAKE1234567890";

fn req(user: &str) -> ChatRequest {
    let r = Redactor::standard();
    ChatRequest::new("gpt-4o-mini", r.redact_text("sys"), r.redact_text(user))
}

/// A stand-in "live" provider that counts its calls.
struct Live {
    calls: Mutex<u32>,
    answer: String,
}

impl Provider for Live {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        *self.calls.lock().unwrap() += 1;
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&self.answer),
            usage: Usage {
                input_tokens: 7,
                output_tokens: 3,
            },
        })
    }
}

fn live(answer: &str) -> Arc<Live> {
    Arc::new(Live {
        calls: Mutex::new(0),
        answer: answer.into(),
    })
}

#[test]
fn the_fingerprint_is_stable_and_depends_on_everything_that_shapes_the_answer() {
    let base = req("hello");
    assert_eq!(base.fingerprint(), req("hello").fingerprint());
    assert_eq!(base.fingerprint().len(), 64);
    assert_ne!(base.fingerprint(), req("hello!").fingerprint());
    let mut other_model = req("hello");
    other_model.model = "other".into();
    assert_ne!(base.fingerprint(), other_model.fingerprint());
    let with_schema = req("hello").with_schema(OutputSchema::new(
        "a",
        serde_json::json!({"type": "object"}),
    ));
    let other_schema =
        req("hello").with_schema(OutputSchema::new("a", serde_json::json!({"type": "array"})));
    assert_ne!(base.fingerprint(), with_schema.fingerprint());
    assert_ne!(with_schema.fingerprint(), other_schema.fingerprint());
    // The order of keys inside a schema does not change the hash.
    let ab: serde_json::Value = serde_json::from_str(r#"{"a":1,"b":{"x":1,"y":2}}"#).unwrap();
    let ba: serde_json::Value = serde_json::from_str(r#"{"b":{"y":2,"x":1},"a":1}"#).unwrap();
    assert_eq!(
        req("hello")
            .with_schema(OutputSchema::new("s", ab))
            .fingerprint(),
        req("hello")
            .with_schema(OutputSchema::new("s", ba))
            .fingerprint()
    );
    // Pinned, with a schema as well: the canonical encoding must not drift either.
    let pinned_schema = req("hello").with_schema(OutputSchema::new(
        "a",
        serde_json::json!({"type": "object", "properties": {"x": {"type": "integer"}}, "required": ["x"]}),
    ));
    assert_eq!(
        pinned_schema.fingerprint(),
        "dfcd5c70914e7116145b1364a0e4528c3b257a51fae3f842795750e72e85bd15"
    );
    // Pinned: changing how requests are hashed invalidates every recording, so it must be a choice.
    assert_eq!(
        base.fingerprint(),
        "cb6582904478144b7950cce1e04b26ca44a803d148aef412d6b50a5e0439164e"
    );
}

#[test]
fn a_recorded_response_is_replayed_by_request_hash_with_no_live_call() {
    let dir = TempDir::new().unwrap();
    let inner = live("recorded answer");
    let rec = Recording::new(inner.clone(), dir.path());
    let first = rec.chat(&req("question")).unwrap();
    assert_eq!(*inner.calls.lock().unwrap(), 1);

    let replay = ReplayProvider::new(dir.path(), ProviderId::OpenAi);
    let again = replay.chat(&req("question")).unwrap();
    assert_eq!(again, first);
    assert_eq!(
        again.usage,
        Usage {
            input_tokens: 7,
            output_tokens: 3
        }
    );
    assert_eq!(
        *inner.calls.lock().unwrap(),
        1,
        "replay never called the live provider"
    );
}

#[test]
fn a_request_with_no_recording_fails_and_never_goes_live() {
    let dir = TempDir::new().unwrap();
    let replay = ReplayProvider::new(dir.path(), ProviderId::OpenAi);
    let err = replay.chat(&req("unrecorded")).unwrap_err();
    assert_eq!(
        err,
        ProviderError::NoRecording {
            fingerprint: req("unrecorded").fingerprint()
        }
    );
    assert!(err.to_string().contains(&req("unrecorded").fingerprint()));
}

#[test]
fn a_recording_is_a_file_named_by_the_hash_holding_only_redacted_text() {
    let dir = TempDir::new().unwrap();
    let r = Redactor::standard().with_secret(KEY);
    let request = ChatRequest::new(
        "m",
        r.redact_text(&format!("sys {KEY}")),
        r.redact_text("user"),
    );
    Recording::new(live(&format!("echo {KEY}")), dir.path())
        .chat(&request)
        .unwrap();
    let path = dir.path().join(format!("{}.json", request.fingerprint()));
    let text = std::fs::read_to_string(path).unwrap();
    assert!(!text.contains(KEY), "{text}");
    assert!(text.contains("\"fingerprint\""));
    // No temp file is left behind.
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
}

#[test]
fn a_provider_failure_records_nothing() {
    struct Down;
    impl Provider for Down {
        fn id(&self) -> ProviderId {
            ProviderId::OpenAi
        }
        fn supports_json_schema(&self) -> bool {
            true
        }
        fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, ProviderError> {
            Err(ProviderError::Timeout)
        }
    }
    let dir = TempDir::new().unwrap();
    assert!(
        Recording::new(Arc::new(Down), dir.path())
            .chat(&req("x"))
            .is_err()
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn a_corrupt_or_swapped_recording_is_an_error_not_an_answer() {
    let dir = TempDir::new().unwrap();
    let fp = req("a").fingerprint();
    std::fs::write(dir.path().join(format!("{fp}.json")), "not json").unwrap();
    let replay = ReplayProvider::new(dir.path(), ProviderId::OpenAi);
    assert!(matches!(
        replay.chat(&req("a")),
        Err(ProviderError::BadResponse(_))
    ));
    // A recording copied under another request's name is refused.
    Recording::new(live("x"), dir.path())
        .chat(&req("b"))
        .unwrap();
    let b = std::fs::read_to_string(dir.path().join(format!("{}.json", req("b").fingerprint())))
        .unwrap();
    std::fs::write(dir.path().join(format!("{fp}.json")), b).unwrap();
    assert!(matches!(
        replay.chat(&req("a")),
        Err(ProviderError::BadResponse(_))
    ));
}

#[test]
fn recording_is_off_unless_explicitly_enabled() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| (*v).to_owned())
        }
    };
    assert_eq!(Mode::from_lookup(env(&[])), Mode::Live);
    for not_enough in ["0", "true", "yes", "", "TRUE"] {
        let m = Mode::from_lookup(move |n: &str| (n == RECORD_VAR).then(|| not_enough.to_owned()));
        assert_eq!(m, Mode::Live, "{not_enough:?}");
    }
    assert!(matches!(
        Mode::from_lookup(env(&[(RECORD_VAR, "1")])),
        Mode::Record(_)
    ));
    // Replay wins over record, so setting both can never reach a live provider.
    let both = Mode::from_lookup(env(&[(RECORD_VAR, "1"), (REPLAY_VAR, "/tmp/x")]));
    assert!(matches!(both, Mode::Replay(_)));
}

#[test]
fn replay_mode_needs_no_key_and_record_mode_needs_one() {
    let dir = TempDir::new().unwrap();
    let none = ProviderKeys::from_env(|_| None);
    let choice = Choice::new(ProviderId::OpenAi, "gpt-4o-mini");
    assert!(
        choice
            .build_in_mode(&none, &Mode::Replay(dir.path().into()))
            .is_ok()
    );
    assert!(
        choice
            .build_in_mode(&none, &Mode::Record(dir.path().into()))
            .is_err()
    );
    assert!(choice.build_in_mode(&none, &Mode::Live).is_err());
}

#[test]
fn live_calls_are_refused_when_switched_off_and_loopback_still_works() {
    assert!(check_target(true, "https://api.openai.com/v1/chat/completions").is_err());
    assert!(check_target(true, "https://api.mistral.ai/v1/chat/completions").is_err());
    assert!(check_target(false, "https://api.openai.com/v1/chat/completions").is_ok());
    for ok in [
        "http://127.0.0.1:8080/v1",
        "http://localhost:1/v1",
        "http://[::1]:9/v1",
    ] {
        assert!(check_target(true, ok).is_ok(), "{ok}");
    }
    // Tricks that look like loopback.
    for bad in [
        "http://127.0.0.1.evil.com/v1",
        "http://localhost.evil.com/v1",
        "http://user@evil.com/v1",
        "http://evil.com/127.0.0.1",
        "http://127.0.0.1@evil.com/v1",
    ] {
        assert!(!is_loopback(bad), "{bad}");
        assert!(check_target(true, bad).is_err(), "{bad}");
    }
}

#[test]
fn a_real_adapter_pointed_at_a_real_host_makes_no_call_when_live_is_off() {
    let k = ProviderKeys::from_env(|n| (n == "OPENAI_API_KEY").then(|| KEY.to_owned()));
    let a = OpenAiCompatible::new(
        Profile::openai(),
        k.key(ProviderId::OpenAi).unwrap().clone(),
        k.redactor(),
    )
    .with_live_disabled(true);
    // Refused before any connection is opened (a connection attempt would be a Transport error).
    let err = a.chat(&req("hi")).unwrap_err();
    assert!(
        matches!(err, ProviderError::LiveCallBlocked { .. }),
        "{err:?}"
    );
    // A loopback mock is still reachable, which is how every adapter test runs.
    let mock = Mock::start(vec![Reply::Json(200, completion("ok", 1, 1))]);
    let a = OpenAiCompatible::new(
        Profile::openai().with_base_url(&mock.base_url),
        k.key(ProviderId::OpenAi).unwrap().clone(),
        k.redactor(),
    )
    .with_live_disabled(true);
    assert!(a.chat(&req("hi")).is_ok());
}

#[test]
fn under_make_the_test_process_really_has_live_calls_switched_off() {
    // `make` sets MAKELEVEL for the commands it runs. Under it the Makefile's export must have
    // reached this process, so every adapter built here refuses non-loopback targets.
    // (A bare `cargo test` is not covered: see PROGRESS.md S2.10.)
    if std::env::var("MAKELEVEL").is_ok() {
        assert!(
            llm::live::live_calls_disabled(),
            "WORKBENCH_NO_LIVE_LLM=1 did not reach the tests"
        );
    }
    let makefile =
        std::fs::read_to_string(format!("{}/../../Makefile", env!("CARGO_MANIFEST_DIR"))).unwrap();
    assert!(makefile.contains("export WORKBENCH_NO_LIVE_LLM := 1"));
}

#[test]
fn the_repair_flow_replays_too() {
    // Record a stage's two calls (invalid answer, then the repair), then replay the whole thing.
    let dir = TempDir::new().unwrap();
    let schema = OutputSchema::new(
        "a",
        serde_json::json!({"type":"object","required":["x"],"properties":{"x":{"type":"integer"}},"additionalProperties":false}),
    );
    struct Two(Mutex<Vec<String>>);
    impl Provider for Two {
        fn id(&self) -> ProviderId {
            ProviderId::OpenAi
        }
        fn supports_json_schema(&self) -> bool {
            true
        }
        fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, ProviderError> {
            let text = self.0.lock().unwrap().remove(0);
            Ok(ChatResponse {
                content: Redactor::standard().redact_text(&text),
                usage: Usage {
                    input_tokens: 5,
                    output_tokens: 2,
                },
            })
        }
    }
    let recorder = Recording::new(
        Arc::new(Two(Mutex::new(vec![
            r#"{"x":"no"}"#.into(),
            r#"{"x":2}"#.into(),
        ]))),
        dir.path(),
    );
    let recorded = run_structured(
        &recorder,
        &Redactor::standard(),
        Stage::Fmea,
        req("task"),
        &schema,
        &ValidityTally::default(),
    )
    .unwrap();
    assert!(recorded.repaired);

    let replay = ReplayProvider::new(dir.path(), ProviderId::OpenAi);
    let replayed = run_structured(
        &replay,
        &Redactor::standard(),
        Stage::Fmea,
        req("task"),
        &schema,
        &ValidityTally::default(),
    )
    .unwrap();
    assert_eq!(replayed.value, recorded.value);
    assert!(replayed.repaired);
    assert_eq!(replay.requests().len(), 2);
}
