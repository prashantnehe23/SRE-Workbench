//! OpenAI chat-completions adapter (S2.3). The same adapter serves any compatible endpoint: the
//! base URL and a few switches live in a [`Profile`] (S2.4 adds Mistral's).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sre_core::redact::Redactor;

use crate::config::{ProviderId, Secret};
use crate::live;
use crate::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};

/// How a provider takes structured output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Structured {
    /// `response_format: {type: json_schema, ...}`.
    JsonSchema,
    /// `response_format: {type: json_object}`; the caller validates against the schema.
    JsonMode,
}

/// What differs between OpenAI-compatible providers.
#[derive(Debug, Clone)]
pub struct Profile {
    pub id: ProviderId,
    pub base_url: String,
    pub structured: Structured,
    /// The request field that caps output tokens (OpenAI: `max_completion_tokens`).
    pub max_tokens_field: &'static str,
}

impl Profile {
    pub fn openai() -> Self {
        Self {
            id: ProviderId::OpenAi,
            base_url: "https://api.openai.com/v1".into(),
            structured: Structured::JsonSchema,
            max_tokens_field: "max_completion_tokens",
        }
    }

    /// Mistral's chat-completions API: same wire format, its own endpoint, and `max_tokens`.
    pub fn mistral() -> Self {
        Self {
            id: ProviderId::Mistral,
            base_url: "https://api.mistral.ai/v1".into(),
            structured: Structured::JsonSchema,
            max_tokens_field: "max_tokens",
        }
    }

    #[must_use]
    pub fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = url.to_owned();
        self
    }

    #[must_use]
    pub fn with_structured(mut self, mode: Structured) -> Self {
        self.structured = mode;
        self
    }
}

type Sleeper = Arc<dyn Fn(Duration) + Send + Sync>;

/// A chat-completions client with timeout and retries.
pub struct OpenAiCompatible {
    profile: Profile,
    key: Secret,
    redactor: Redactor,
    timeout: Duration,
    retries: u32,
    backoff: Duration,
    sleeper: Sleeper,
    live_disabled: bool,
}

impl OpenAiCompatible {
    /// `redactor` should be `ProviderKeys::redactor()`: it removes the keys from anything a
    /// provider sends back (error text, model content).
    pub fn new(profile: Profile, key: Secret, redactor: Redactor) -> Self {
        Self {
            profile,
            key,
            redactor,
            timeout: Duration::from_secs(120),
            retries: 2,
            backoff: Duration::from_secs(1),
            sleeper: Arc::new(std::thread::sleep),
            live_disabled: live::live_calls_disabled(),
        }
    }

    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The first retry waits `base`, the second `2 * base`. `sleeper` does the waiting (tests pass
    /// one that records instead of sleeping).
    #[must_use]
    pub fn with_backoff(
        mut self,
        base: Duration,
        sleeper: impl Fn(Duration) + Send + Sync + 'static,
    ) -> Self {
        self.backoff = base;
        self.sleeper = Arc::new(sleeper);
        self
    }

    /// Refuse (or allow) targets that are not loopback. Defaults to `WORKBENCH_NO_LIVE_LLM`.
    #[must_use]
    pub fn with_live_disabled(mut self, disabled: bool) -> Self {
        self.live_disabled = disabled;
        self
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn max_retries(&self) -> u32 {
        self.retries
    }

    fn url(&self) -> String {
        format!(
            "{}/chat/completions",
            self.profile.base_url.trim_end_matches('/')
        )
    }

    fn body(&self, request: &ChatRequest) -> Value {
        let mut body = json!({
            "model": request.model,
            "messages": [
                {"role": "system", "content": request.system.as_str()},
                {"role": "user", "content": request.user.as_str()},
            ],
        });
        if let Some(schema) = &request.schema {
            body["response_format"] = match self.profile.structured {
                Structured::JsonSchema => json!({
                    "type": "json_schema",
                    "json_schema": {"name": schema.name, "schema": schema.schema, "strict": true},
                }),
                Structured::JsonMode => json!({"type": "json_object"}),
            };
        }
        if let Some(max) = request.max_output_tokens {
            body[self.profile.max_tokens_field] = json!(max);
        }
        body
    }

    /// One HTTP attempt.
    fn attempt(&self, url: &str, body: &Value) -> Result<ChatResponse, ProviderError> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(self.timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        let mut response = agent
            .post(url)
            .header("Authorization", &format!("Bearer {}", self.key.expose()))
            .send_json(body)
            .map_err(|e| match e {
                ureq::Error::Timeout(_) => ProviderError::Timeout,
                other => ProviderError::Transport(self.redactor.redact(&other.to_string())),
            })?;
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().map_err(|e| match e {
            ureq::Error::Timeout(_) => ProviderError::Timeout,
            other => ProviderError::Transport(self.redactor.redact(&other.to_string())),
        })?;
        match status {
            200..=299 => self.parse(&text),
            429 => Err(ProviderError::RateLimited),
            500..=599 => Err(ProviderError::Server { status }),
            _ => Err(ProviderError::Rejected {
                status,
                message: error_message(&self.redactor, &text),
            }),
        }
    }

    fn parse(&self, text: &str) -> Result<ChatResponse, ProviderError> {
        let bad = |m: &str| ProviderError::BadResponse(m.to_owned());
        let v: Value = serde_json::from_str(text).map_err(|_| bad("not JSON"))?;
        let content = v["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| bad("no choices[0].message.content"))?;
        // Missing counts would under-report spend to the cost cap (S2.6), so they are an error.
        let usage = Usage {
            input_tokens: v["usage"]["prompt_tokens"]
                .as_u64()
                .ok_or_else(|| bad("no usage.prompt_tokens"))?,
            output_tokens: v["usage"]["completion_tokens"]
                .as_u64()
                .ok_or_else(|| bad("no usage.completion_tokens"))?,
        };
        Ok(ChatResponse {
            content: self.redactor.redact_text(content),
            usage,
        })
    }
}

fn error_message(redactor: &Redactor, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let message = v["error"]["message"]
        .as_str()
        .or_else(|| v["error"].as_str())
        .or_else(|| v["message"].as_str())
        .unwrap_or("no message");
    redactor.redact(message).chars().take(300).collect()
}

impl Provider for OpenAiCompatible {
    fn id(&self) -> ProviderId {
        self.profile.id
    }

    fn supports_json_schema(&self) -> bool {
        self.profile.structured == Structured::JsonSchema
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let url = self.url();
        live::check_target(self.live_disabled, &url)?;
        let body = self.body(request);
        let mut last = ProviderError::Timeout;
        for attempt in 0..=self.retries {
            if attempt > 0 {
                (self.sleeper)(self.backoff * 2u32.pow(attempt - 1));
            }
            match self.attempt(&url, &body) {
                Ok(response) => return Ok(response),
                Err(
                    e @ (ProviderError::Timeout
                    | ProviderError::RateLimited
                    | ProviderError::Server { .. }),
                ) => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }
}
