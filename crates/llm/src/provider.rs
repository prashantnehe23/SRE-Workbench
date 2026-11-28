//! The provider interface (S2.3): one way to talk to a model, whatever the vendor.
//!
//! Everything sent to a model is [`RedactedText`] (R12), so a request cannot be built from raw text:
//! the only way to make one is through a [`Redactor`](sre_core::redact::Redactor).

use std::fmt;

use serde::Serialize;
use sre_core::redact::RedactedText;

use crate::config::ProviderId;

/// A JSON Schema the model's output must follow (R11), with a short name some providers require.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputSchema {
    pub name: String,
    pub schema: serde_json::Value,
}

impl OutputSchema {
    pub fn new(name: &str, schema: serde_json::Value) -> Self {
        Self {
            name: name.to_owned(),
            schema,
        }
    }
}

/// One chat call: a system prompt and a user prompt, both redacted, and optionally a schema.
#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub model: String,
    pub system: RedactedText,
    pub user: RedactedText,
    pub schema: Option<OutputSchema>,
    pub max_output_tokens: Option<u32>,
}

impl ChatRequest {
    pub fn new(model: &str, system: RedactedText, user: RedactedText) -> Self {
        Self {
            model: model.to_owned(),
            system,
            user,
            schema: None,
            max_output_tokens: None,
        }
    }

    #[must_use]
    pub fn with_schema(mut self, schema: OutputSchema) -> Self {
        self.schema = Some(schema);
        self
    }

    #[must_use]
    pub fn with_max_output_tokens(mut self, tokens: u32) -> Self {
        self.max_output_tokens = Some(tokens);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, serde::Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// What a model returned. `content` has been through the redactor, so a key a model echoes cannot
/// reach a log, a recording or the store.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatResponse {
    pub content: RedactedText,
    pub usage: Usage,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProviderError {
    /// No answer within the timeout, after retries.
    Timeout,
    /// HTTP 429 after retries.
    RateLimited,
    /// HTTP 5xx after retries.
    Server { status: u16 },
    /// Another HTTP error (bad key, bad request, unknown model). Not retried.
    Rejected { status: u16, message: String },
    /// The connection failed (refused, DNS, TLS). Not retried.
    Transport(String),
    /// The answer was not a chat completion.
    BadResponse(String),
    /// The run's spend has reached its cost cap; no call was made (S2.6).
    CostCap { spent: f64, cap: f64 },
    /// No price is configured for the model, so the cap cannot be enforced; no call was made.
    UnknownPrice(String),
    /// The call could not be recorded or the spend could not be read; no further calls are made.
    Metering(String),
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("model call timed out"),
            Self::RateLimited => f.write_str("model call was rate limited (HTTP 429)"),
            Self::Server { status } => write!(f, "model provider failed (HTTP {status})"),
            Self::Rejected { status, message } => {
                write!(
                    f,
                    "model provider rejected the call (HTTP {status}): {message}"
                )
            }
            Self::Transport(m) => write!(f, "could not reach the model provider: {m}"),
            Self::BadResponse(m) => write!(f, "unexpected model response: {m}"),
            Self::CostCap { spent, cap } => write!(
                f,
                "cost cap reached: USD {spent:.4} spent of USD {cap:.2}; raise the cap to continue"
            ),
            Self::UnknownPrice(m) | Self::Metering(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ProviderError {}

impl ProviderError {
    /// Short stable label for the `llm_calls.outcome` column.
    pub fn outcome(&self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::RateLimited => "rate_limited",
            Self::Server { .. } => "server_error",
            Self::Rejected { .. } => "rejected",
            Self::Transport(_) => "transport_error",
            Self::BadResponse(_) => "bad_response",
            Self::CostCap { .. } => "cost_cap",
            Self::UnknownPrice(_) => "unknown_price",
            Self::Metering(_) => "metering_error",
        }
    }
}

/// One interface to models, so providers can be swapped.
pub trait Provider: Send + Sync {
    fn id(&self) -> ProviderId;

    /// Whether the provider takes a JSON Schema as structured output. If not, the adapter asks
    /// for JSON mode and the caller validates (S2.5).
    fn supports_json_schema(&self) -> bool;

    /// Send one chat request; return content and token usage.
    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError>;

    /// Replace the recorded outcome of the most recent call. A metering wrapper stores it; other
    /// providers ignore it. Structured output uses it to mark a call `schema_invalid`, `repair_ok`
    /// and so on, once the answer has been checked.
    fn annotate_last_call(&self, _outcome: &str) {}
}
