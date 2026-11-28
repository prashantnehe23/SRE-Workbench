//! Record and replay (S2.10).
//!
//! * [`ReplayProvider`] serves responses recorded in a directory, keyed by the request's hash
//!   ([`ChatRequest::fingerprint`]). A request with no recording is an error; it never reaches a
//!   live provider.
//! * [`Recording`] wraps a live provider and writes each response to the directory. It is used
//!   only when [`Mode::Record`] is chosen, which needs `WORKBENCH_RECORD_LLM=1`.
//!
//! Recordings hold the redacted request and response only (the types guarantee it), so they are
//! safe to commit under `fixtures/llm/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use sre_core::redact::Redactor;

use crate::config::{ConfigError, ProviderId, ProviderKeys};
use crate::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};
use crate::select::Choice;

/// Where recordings live by default.
pub const DEFAULT_DIR: &str = "fixtures/llm";
/// Set to `1` to record live responses. Anything else leaves recording off.
pub const RECORD_VAR: &str = "WORKBENCH_RECORD_LLM";
/// Set to a directory to serve every model call from recordings there.
pub const REPLAY_VAR: &str = "WORKBENCH_REPLAY_LLM_DIR";

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    fingerprint: String,
    provider: ProviderId,
    model: String,
    /// The redacted prompts, so a human can see what a recording answers.
    system: String,
    user: String,
    content: String,
    usage: Usage,
}

fn file(dir: &Path, fingerprint: &str) -> PathBuf {
    dir.join(format!("{fingerprint}.json"))
}

/// Serves recorded responses. Also keeps every request it was asked, so a test can check what
/// would have been sent to a model.
pub struct ReplayProvider {
    dir: PathBuf,
    id: ProviderId,
    seen: Mutex<Vec<ChatRequest>>,
}

impl ReplayProvider {
    pub fn new(dir: impl Into<PathBuf>, id: ProviderId) -> Self {
        Self {
            dir: dir.into(),
            id,
            seen: Mutex::new(vec![]),
        }
    }

    /// The requests received so far, oldest first.
    pub fn requests(&self) -> Vec<ChatRequest> {
        self.seen.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

impl Provider for ReplayProvider {
    fn id(&self) -> ProviderId {
        self.id
    }

    fn supports_json_schema(&self) -> bool {
        true
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        if let Ok(mut seen) = self.seen.lock() {
            seen.push(request.clone());
        }
        let fingerprint = request.fingerprint();
        let path = file(&self.dir, &fingerprint);
        let text = fs::read_to_string(&path).map_err(|_| ProviderError::NoRecording {
            fingerprint: fingerprint.clone(),
        })?;
        let entry: Entry = serde_json::from_str(&text).map_err(|e| {
            ProviderError::BadResponse(format!("recording {} is unreadable: {e}", path.display()))
        })?;
        if entry.fingerprint != fingerprint {
            return Err(ProviderError::BadResponse(format!(
                "recording {} belongs to another request",
                path.display()
            )));
        }
        // Recordings are redacted when written; redact again so a hand-edited file cannot leak.
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&entry.content),
            usage: entry.usage,
        })
    }
}

/// Wraps a live provider and records what it answers.
pub struct Recording {
    inner: Arc<dyn Provider>,
    dir: PathBuf,
}

impl Recording {
    pub fn new(inner: Arc<dyn Provider>, dir: impl Into<PathBuf>) -> Self {
        Self {
            inner,
            dir: dir.into(),
        }
    }
}

impl Provider for Recording {
    fn id(&self) -> ProviderId {
        self.inner.id()
    }

    fn supports_json_schema(&self) -> bool {
        self.inner.supports_json_schema()
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let response = self.inner.chat(request)?;
        let fingerprint = request.fingerprint();
        let entry = Entry {
            fingerprint: fingerprint.clone(),
            provider: self.inner.id(),
            model: request.model.clone(),
            system: request.system.as_str().to_owned(),
            user: request.user.as_str().to_owned(),
            content: response.content.as_str().to_owned(),
            usage: response.usage,
        };
        let text = serde_json::to_string_pretty(&entry)
            .map_err(|e| ProviderError::BadResponse(format!("cannot record: {e}")))?;
        fs::create_dir_all(&self.dir)
            .map_err(|e| ProviderError::BadResponse(format!("cannot record: {e}")))?;
        // Write then rename, so a crash never leaves half a recording.
        let tmp = self
            .dir
            .join(format!(".{fingerprint}.{}.tmp", std::process::id()));
        fs::write(&tmp, text)
            .and_then(|()| fs::rename(&tmp, file(&self.dir, &fingerprint)))
            .map_err(|e| ProviderError::BadResponse(format!("cannot record: {e}")))?;
        Ok(response)
    }

    fn annotate_last_call(&self, outcome: &str) {
        self.inner.annotate_last_call(outcome);
    }
}

/// How model calls are served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Real calls (the default).
    Live,
    /// Real calls, each response also written to the directory. Needs `WORKBENCH_RECORD_LLM=1`.
    Record(PathBuf),
    /// Recorded responses only; no key and no network needed.
    Replay(PathBuf),
}

impl Mode {
    /// Read the mode from the environment through `lookup`. Replay wins over record, so setting
    /// both can never reach a live provider.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        if let Some(dir) = lookup(REPLAY_VAR).filter(|d| !d.trim().is_empty()) {
            return Self::Replay(dir.into());
        }
        if lookup(RECORD_VAR).is_some_and(|v| v == "1") {
            return Self::Record(DEFAULT_DIR.into());
        }
        Self::Live
    }
}

impl Choice {
    /// The provider for this choice in `mode`. Replay needs no key.
    pub fn build_in_mode(
        &self,
        keys: &ProviderKeys,
        mode: &Mode,
    ) -> Result<Arc<dyn Provider>, ConfigError> {
        Ok(match mode {
            Mode::Replay(dir) => Arc::new(ReplayProvider::new(dir, self.provider)),
            Mode::Record(dir) => Arc::new(Recording::new(self.build(keys)?, dir)),
            Mode::Live => self.build(keys)?,
        })
    }
}
