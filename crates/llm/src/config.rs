//! Provider configuration (R12): API keys come from environment variables only.
//!
//! There is no file, flag or setting that carries a key, and `.env` is never read. A key is held
//! in a [`Secret`], which cannot be serialised and prints as `[redacted]`.

use std::fmt;

use serde::{Deserialize, Serialize};
use sre_core::redact::Redactor;

/// The model providers the workbench can talk to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ProviderId {
    #[serde(rename = "openai")]
    OpenAi,
    #[serde(rename = "mistral")]
    Mistral,
}

impl ProviderId {
    pub const ALL: [ProviderId; 2] = [ProviderId::OpenAi, ProviderId::Mistral];

    /// The environment variable that holds this provider's key.
    pub fn env_var(self) -> &'static str {
        match self {
            Self::OpenAi => "OPENAI_API_KEY",
            Self::Mistral => "MISTRAL_API_KEY",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI",
            Self::Mistral => "Mistral",
        }
    }
}

/// An API key. No `Serialize`, no `Display`, and a redacted `Debug`, so it cannot be returned by an
/// endpoint, written to a log or put in an error by accident. The one way to read it is
/// [`Secret::expose`], used by the code that makes the HTTP call.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([redacted])")
    }
}

/// A key that is needed but not configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    MissingKey {
        provider: ProviderId,
        variable: &'static str,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingKey { provider, variable } => write!(
                f,
                "{variable} is not set. Export it in the environment the workbench runs in, for example \
                 `export {variable}=...`, to use {}. Keys are read only from the environment, never from \
                 a file, the browser or chat.",
                provider.name()
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

/// The configured provider keys.
#[derive(Clone)]
pub struct ProviderKeys {
    keys: Vec<(ProviderId, Secret)>,
}

impl ProviderKeys {
    /// Read the keys through `lookup`, which is asked for exactly the variables in
    /// [`ProviderId::env_var`]. Production passes `|name| std::env::var(name).ok()`. A blank value
    /// counts as not set, and surrounding whitespace is trimmed.
    pub fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let keys = ProviderId::ALL
            .into_iter()
            .filter_map(|provider| {
                let value = lookup(provider.env_var())?;
                let value = value.trim();
                (!value.is_empty()).then(|| (provider, Secret(value.to_owned())))
            })
            .collect();
        Self { keys }
    }

    /// The key for `provider`, or an error that names the variable to set.
    pub fn key(&self, provider: ProviderId) -> Result<&Secret, ConfigError> {
        self.keys
            .iter()
            .find(|(p, _)| *p == provider)
            .map(|(_, secret)| secret)
            .ok_or(ConfigError::MissingKey {
                provider,
                variable: provider.env_var(),
            })
    }

    /// Which providers have a key. Never the keys themselves.
    pub fn configured(&self) -> Vec<ProviderId> {
        self.keys.iter().map(|(p, _)| *p).collect()
    }

    /// A redactor that removes these exact keys, as well as anything that looks like a secret.
    /// Use it for every log line, API response and model prompt.
    pub fn redactor(&self) -> Redactor {
        self.keys
            .iter()
            .fold(Redactor::standard(), |redactor, (_, secret)| {
                redactor.with_secret(secret.expose())
            })
    }
}

impl fmt::Debug for ProviderKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderKeys")
            .field("configured", &self.configured())
            .finish()
    }
}
