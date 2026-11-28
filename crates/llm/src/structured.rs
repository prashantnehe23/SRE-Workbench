//! Validated model output (S2.5, R11).
//!
//! Every answer is parsed and checked against the stage's JSON Schema before anything else sees
//! it. If it fails, one repair call repeats the task with the validation error; a second failure
//! fails the stage. Because the schema bounds what an answer may contain, text injected into a
//! prompt can only cause output the schema allows.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

use serde_json::Value;
use sre_core::Stage;
use sre_core::redact::Redactor;

use crate::provider::{ChatRequest, OutputSchema, Provider, ProviderError, Usage};

/// Most validation errors shown to the model in a repair call.
const MAX_ERRORS: usize = 8;
/// Longest error text kept, in characters.
const MAX_ERROR_CHARS: usize = 1500;

/// `llm_calls.outcome` values for the calls a structured request makes. The validity rate of a
/// stage is `OK / (OK + SCHEMA_INVALID)`: first calls only.
pub mod outcome {
    pub const OK: &str = "ok";
    pub const SCHEMA_INVALID: &str = "schema_invalid";
    pub const REPAIR_OK: &str = "repair_ok";
    pub const REPAIR_INVALID: &str = "repair_invalid";
    pub const PROVIDER_ERROR: &str = "provider_error";
}

/// One model call made for a structured request: what it cost and how it turned out. The gateway
/// (S2.6) writes one `llm_calls` row for each, on success and on failure alike.
#[derive(Debug, Clone, PartialEq)]
pub struct Attempt {
    /// One of [`outcome`].
    pub outcome: &'static str,
    pub usage: Usage,
}

/// A validated answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Structured {
    pub value: Value,
    /// Valid on the first call. This is what the schema validity rate counts (DESIGN 7).
    pub first_pass_valid: bool,
    pub repaired: bool,
    /// Tokens across every call made, including the repair.
    pub usage: Usage,
    pub attempts: Vec<Attempt>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StructuredError {
    /// The stage's schema is not a valid JSON Schema. No model call was made.
    BadSchema(String),
    /// The provider failed (timeout, rate limit, key, ...). Not a schema problem, not repaired.
    /// `attempts` holds the calls that did succeed before it (none, or the first call).
    Provider {
        error: ProviderError,
        attempts: Vec<Attempt>,
    },
    /// Both the first answer and the repaired one failed validation.
    Invalid {
        first: String,
        last: String,
        attempts: Vec<Attempt>,
    },
}

impl StructuredError {
    /// The text stored as the stage's failure reason.
    pub fn reason(&self) -> String {
        match self {
            Self::BadSchema(m) => format!("bad_schema: {m}"),
            // The exact reason the engine and the API know, so a stage can be resumed (S2.6).
            Self::Provider {
                error: ProviderError::CostCap { .. },
                ..
            } => "cost_cap".to_owned(),
            Self::Provider { error, .. } => format!("provider_error: {error}"),
            Self::Invalid { first, last, .. } => {
                format!("invalid_output: first answer: {first}; after repair: {last}")
            }
        }
    }
}

impl fmt::Display for StructuredError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason())
    }
}

impl std::error::Error for StructuredError {}

impl StructuredError {
    /// The calls that were answered before the failure, with their usage (R14).
    pub fn attempts(&self) -> &[Attempt] {
        match self {
            Self::BadSchema(_) => &[],
            Self::Provider { attempts, .. } | Self::Invalid { attempts, .. } => attempts,
        }
    }
}

/// Per stage: how many structured answers were asked for and how many were valid first time.
#[derive(Debug, Default)]
pub struct ValidityTally {
    counts: Mutex<HashMap<Stage, (u64, u64)>>,
}

impl ValidityTally {
    fn record(&self, stage: Stage, first_pass_valid: bool) {
        if let Ok(mut counts) = self.counts.lock() {
            let entry = counts.entry(stage).or_default();
            entry.0 += 1;
            entry.1 += u64::from(first_pass_valid);
        }
    }

    /// `(answers, valid first time)`, or `None` if the stage has none.
    pub fn counts(&self, stage: Stage) -> Option<(u64, u64)> {
        self.counts.lock().ok()?.get(&stage).copied()
    }

    /// Share of answers that validated first time, or `None` if there are none.
    pub fn rate(&self, stage: Stage) -> Option<f64> {
        let (total, valid) = self.counts(stage)?;
        (total > 0).then(|| valid as f64 / total as f64)
    }
}

/// Parse `content` as JSON (tolerating one surrounding code fence) and check it against
/// `validator`. `Err` carries a short description of what is wrong.
fn check(validator: &jsonschema::Validator, content: &str) -> Result<Value, String> {
    let text = strip_fence(content.trim());
    let value: Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON ({e})"))?;
    let mut errors: Vec<String> = validator
        .iter_errors(&value)
        .map(|e| e.to_string())
        .collect();
    if errors.is_empty() {
        return Ok(value);
    }
    // Sort before cutting, so which errors are shown does not depend on validator order.
    errors.sort();
    errors.truncate(MAX_ERRORS);
    Err(truncate(errors.join("; ")))
}

fn strip_fence(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("```") else {
        return text;
    };
    let rest = rest.strip_prefix("json").unwrap_or(rest);
    rest.trim().strip_suffix("```").map_or(text, str::trim)
}

fn truncate(s: String) -> String {
    if s.chars().count() <= MAX_ERROR_CHARS {
        return s;
    }
    s.chars().take(MAX_ERROR_CHARS).collect()
}

fn add(a: Usage, b: Usage) -> Usage {
    Usage {
        input_tokens: a.input_tokens + b.input_tokens,
        output_tokens: a.output_tokens + b.output_tokens,
    }
}

/// Ask for `request`'s answer in the shape of `schema`, with one repair attempt.
///
/// `redactor` is applied to the repair prompt, which quotes the model's own invalid answer.
/// `tally` records whether the answer was valid first time, for the stage's validity rate.
pub fn run_structured(
    provider: &dyn Provider,
    redactor: &Redactor,
    stage: Stage,
    request: ChatRequest,
    schema: &OutputSchema,
    tally: &ValidityTally,
) -> Result<Structured, StructuredError> {
    let validator = jsonschema::validator_for(&schema.schema)
        .map_err(|e| StructuredError::BadSchema(e.to_string()))?;
    let request = request.with_schema(schema.clone());

    let first = provider
        .chat(&request)
        .map_err(|error| StructuredError::Provider {
            error,
            attempts: vec![],
        })?;
    let first_error = match check(&validator, first.content.as_str()) {
        Ok(value) => {
            tally.record(stage, true);
            provider.annotate_last_call(outcome::OK);
            return Ok(Structured {
                value,
                first_pass_valid: true,
                repaired: false,
                usage: first.usage,
                attempts: vec![Attempt {
                    outcome: outcome::OK,
                    usage: first.usage,
                }],
            });
        }
        Err(e) => e,
    };
    tally.record(stage, false);
    provider.annotate_last_call(outcome::SCHEMA_INVALID);
    let first_attempt = Attempt {
        outcome: outcome::SCHEMA_INVALID,
        usage: first.usage,
    };

    let mut repair = request.clone();
    repair.user = redactor.redact_text(&format!(
        "{}\n\nYour previous answer did not match the required JSON Schema and was discarded. \
         {}\n{}\n{}\nAnswer again with corrected JSON only.",
        request.user.as_str(),
        crate::data::NOTICE,
        crate::data::wrap("validation_errors", &first_error),
        crate::data::wrap("previous_answer", first.content.as_str()),
    ));
    let second = provider
        .chat(&repair)
        .map_err(|error| StructuredError::Provider {
            error,
            attempts: vec![first_attempt.clone()],
        })?;
    let usage = add(first.usage, second.usage);
    let checked = check(&validator, second.content.as_str());
    provider.annotate_last_call(if checked.is_ok() {
        outcome::REPAIR_OK
    } else {
        outcome::REPAIR_INVALID
    });
    match checked {
        Ok(value) => Ok(Structured {
            value,
            first_pass_valid: false,
            repaired: true,
            usage,
            attempts: vec![
                first_attempt,
                Attempt {
                    outcome: outcome::REPAIR_OK,
                    usage: second.usage,
                },
            ],
        }),
        Err(last) => Err(StructuredError::Invalid {
            first: first_error,
            last,
            attempts: vec![
                first_attempt,
                Attempt {
                    outcome: outcome::REPAIR_INVALID,
                    usage: second.usage,
                },
            ],
        }),
    }
}
