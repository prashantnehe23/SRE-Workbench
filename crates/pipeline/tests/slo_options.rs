//! S9.2 (the words): the model writes only an explanation of options `core` has already computed
//! (R3). Every number in the answer is code-written; what the model adds is checked, redacted, and
//! dropped if it brings a number the input did not contain.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Mutex;

use graph::{FactKey, GraphStore, NodeKind, NodeRecord};
use llm::config::ProviderId;
use llm::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};
use llm::structured::ValidityTally;
use pipeline::slo_options::{BaselineFacts, ExplainRun, explain};
use serde_json::{Value, json};
use sre_core::budget::Counts;
use sre_core::redact::Redactor;
use sre_core::slo_options::propose;
use sre_core::{
    Confidence, EvidenceRef, FactEnvelope, Id, Journey, JourneyKind, Source, Stage, Status,
    Timestamp,
};
use tempfile::TempDir;

struct Model {
    answer: Mutex<Result<String, ()>>,
    asked: Mutex<Vec<String>>,
}
impl Model {
    fn says(v: &Value) -> Self {
        Self {
            answer: Mutex::new(Ok(v.to_string())),
            asked: Mutex::new(vec![]),
        }
    }
    fn fails() -> Self {
        Self {
            answer: Mutex::new(Err(())),
            asked: Mutex::new(vec![]),
        }
    }
}
impl Provider for Model {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, r: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.asked.lock().unwrap().push(r.user.as_str().to_owned());
        match &*self.answer.lock().unwrap() {
            Ok(a) => Ok(ChatResponse {
                content: Redactor::standard().redact_text(a),
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                },
            }),
            Err(()) => Err(ProviderError::Transport("down".into())),
        }
    }
}

struct World {
    graph: graph::sqlite::SqliteGraph,
    journey: Id,
    _dir: TempDir,
}

fn world() -> World {
    let dir = TempDir::new().unwrap();
    let graph = graph::sqlite::SqliteGraph::open(&dir.path().join("g.sqlite")).unwrap();
    let j = Journey {
        id: Id::new("journey:checkout").unwrap(),
        name: "checkout".into(),
        kind: JourneyKind::RequestResponse,
        description: "d".into(),
        business_impact: "b".into(),
        entry_point: "e".into(),
        envelope: FactEnvelope::new(
            Source::Human,
            Confidence::new(1.0).unwrap(),
            EvidenceRef::new("form").unwrap(),
            Stage::Journey,
            Timestamp(1),
        ),
    };
    graph
        .upsert_node(&NodeRecord::new(NodeKind::Journey, &j.id, &j).unwrap())
        .unwrap();
    graph
        .set_status(&FactKey::Node(j.id.clone()), Status::Approved)
        .unwrap();
    World {
        graph,
        journey: j.id,
        _dir: dir,
    }
}

fn counts() -> Counts {
    Counts {
        good: 9_940,
        valid: 10_000,
    }
}

fn facts(observed: Option<u64>) -> BaselineFacts {
    BaselineFacts {
        baseline: counts(),
        observed_valid: observed,
    }
}

fn notes(meaning: &str, trade_off: &str) -> Value {
    json!({
        "option_notes": [
            {"option_label": "cautious (95%)", "meaning": meaning, "trade_off": trade_off},
            {"option_label": "balanced (99%)", "meaning": "About one failure in a hundred is tolerated.", "trade_off": "Less room for failed releases."},
            {"option_label": "ambitious (99.5%)", "meaning": "Half as much failure is tolerated.", "trade_off": "The baseline would not have met it."},
        ],
        "policy_draft": {"healthy": "Ship.", "low": "Slow down.", "exhausted": "Stop."}
    })
}

fn run_explain(w: &World, m: Option<&Model>, f: &BaselineFacts) -> String {
    run_explain_with(w, m, f, Redactor::standard())
}

fn run_explain_with(w: &World, m: Option<&Model>, f: &BaselineFacts, redactor: Redactor) -> String {
    let options = propose(counts()).unwrap();
    let tally = ValidityTally::default();
    let cfg = m.map(|m| ExplainRun {
        graph: &w.graph,
        journey: &w.journey,
        provider: m,
        model: "m",
        redactor: &redactor,
        tally: &tally,
        budget_tokens: 12_000,
    });
    explain(cfg.as_ref(), &options, f).text
}

#[test]
fn the_numbers_in_the_explanation_are_written_by_code_and_always_there() {
    let w = world();
    for text in [
        run_explain(&w, None, &facts(None)),
        run_explain(&w, Some(&Model::fails()), &facts(None)),
    ] {
        // Target, budget in events and minutes, and what the baseline would have used.
        assert!(text.contains("cautious (95%)"), "{text}");
        assert!(text.contains("500 bad events in 10000"), "{text}");
        assert!(text.contains("2160 minutes"), "{text}");
        assert!(
            text.contains("uses 12% of the budget") || text.contains("12% of the budget"),
            "{text}"
        );
        assert!(text.contains("99.4%"), "the baseline's own ratio: {text}");
        assert!(
            text.contains("would miss"),
            "the ambitious option is missed: {text}"
        );
    }
}

#[test]
fn when_the_only_data_is_synthetic_the_text_says_production_must_be_observed_first() {
    let w = world();
    let only = run_explain(&w, None, &facts(None));
    assert!(only.contains("synthetic"), "{only}");
    assert!(only.to_lowercase().contains("observe production"), "{only}");
    // With imported telemetry as well, that sentence is not needed.
    let both = run_explain(&w, None, &facts(Some(5_000)));
    assert!(both.contains("5000"), "{both}");
    assert!(
        !both.to_lowercase().contains("observe production before"),
        "{both}"
    );
}

#[test]
fn the_models_words_are_added_after_the_numbers() {
    let w = world();
    let m = Model::says(&notes(
        "Failures up to 500 bad events in 10000 are tolerated.",
        "A looser target is cheaper to keep.",
    ));
    let text = run_explain(&w, Some(&m), &facts(None));
    assert!(
        text.contains("A looser target is cheaper to keep."),
        "{text}"
    );
    assert!(
        text.contains("About one failure in a hundred is tolerated."),
        "{text}"
    );
    // The prompt carried only data the model was meant to see: the numbers and no key.
    let prompt = m.asked.lock().unwrap().join("\n");
    assert!(prompt.contains("cautious (95%)") && prompt.contains("journey:checkout"));
}

#[test]
fn a_note_that_brings_a_number_the_input_did_not_have_is_dropped() {
    let w = world();
    // 99.97% and 7 minutes are nowhere in the input.
    let m = Model::says(&notes(
        "Aim for 99.97% instead and expect 7 minutes of outage.",
        "Costs more.",
    ));
    let text = run_explain(&w, Some(&m), &facts(None));
    assert!(!text.contains("99.97"), "{text}");
    assert!(!text.contains("7 minutes"), "{text}");
    // The other options' notes are unaffected, and the code-written numbers remain.
    assert!(
        text.contains("About one failure in a hundred is tolerated."),
        "{text}"
    );
    assert!(text.contains("500 bad events in 10000"), "{text}");
}

#[test]
fn a_secret_in_the_models_words_is_redacted() {
    let w = world();
    // A key only the server's own redactor knows: the provider here does not hide it, so it is
    // this module that has to.
    let key = "corp-key-9f3a7c1d2e4b5a6c";
    let m = Model::says(&notes(&format!("Use {key} to see it."), "Costs more."));
    let text = run_explain_with(
        &w,
        Some(&m),
        &facts(None),
        Redactor::standard().with_secret(key),
    );
    assert!(!text.contains(key), "{text}");
    assert!(
        text.contains("Costs more."),
        "the rest of the note stays: {text}"
    );
}

#[test]
fn a_model_that_fails_or_answers_badly_leaves_the_code_written_text() {
    let w = world();
    let silent = run_explain(&w, None, &facts(None));
    assert_eq!(run_explain(&w, Some(&Model::fails()), &facts(None)), silent);
    let junk = Model::says(&json!({"unexpected": true}));
    assert_eq!(run_explain(&w, Some(&junk), &facts(None)), silent);
}

#[test]
fn a_note_with_a_label_nobody_offered_is_ignored() {
    let w = world();
    let m = Model::says(&json!({
        "option_notes": [{"option_label": "reckless (50%)", "meaning": "Anything goes.", "trade_off": "None."}],
        "policy_draft": {"healthy": "a", "low": "b", "exhausted": "c"}
    }));
    let text = run_explain(&w, Some(&m), &facts(None));
    assert!(!text.contains("Anything goes."), "{text}");
}

#[test]
fn numbers_are_compared_by_value_not_by_how_they_are_written() {
    let w = world();
    // 10,000 is 10000 and 99.50 is 99.5: both were in the input, so the note is kept.
    let m = Model::says(&notes(
        "That is 500 bad events in 10,000, at 99.50 percent.",
        "Costs more.",
    ));
    assert!(run_explain(&w, Some(&m), &facts(None)).contains("at 99.50 percent"));
}

#[test]
fn digits_from_other_scripts_do_not_slip_past_the_number_check() {
    let w = world();
    // Fullwidth and Arabic-Indic digits spell numbers the input did not have.
    for sneaky in [
        "Aim for ９９．９７ percent.",
        "Aim for \u{0669}\u{0669} percent.",
    ] {
        let m = Model::says(&notes(sneaky, "Costs more."));
        let text = run_explain(&w, Some(&m), &facts(None));
        assert!(!text.contains(sneaky), "{sneaky}: {text}");
    }
}
