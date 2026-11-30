//! Provider configuration (R12). A key comes from the environment or from one the person typed
//! into Settings (stored encrypted, see [`crate::secrets`]); a typed key wins. `.env` is never
//! read. A key is held in a [`Secret`], which cannot be serialised and prints as `[redacted]`.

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
    /// A key typed by a person. `None` if it is blank. Surrounding whitespace is trimmed.
    pub fn new(value: &str) -> Option<Secret> {
        let v = value.trim();
        (!v.is_empty()).then(|| Secret(v.to_owned()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// A short identifier for this exact key: the first 12 hex digits of its SHA-256. A check
    /// result stored with it is known to belong to this key and no other, and it reveals nothing
    /// a person could use as the key.
    pub fn id(&self) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(self.0.as_bytes());
        digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
    }

    /// How the key is shown to a person: dots and its last four characters. A key too short to
    /// show any of it safely is shown as dots alone.
    pub fn hint(&self) -> String {
        let n = self.0.chars().count();
        if n < 12 {
            "\u{2022}\u{2022}\u{2022}\u{2022}".to_owned()
        } else {
            let tail: String = self.0.chars().skip(n - 4).collect();
            format!("\u{2022}\u{2022}\u{2022}\u{2022}{tail}")
        }
    }
}

/// Where a provider's key came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    /// Typed into Settings and stored.
    Stored,
    /// Read from the provider's environment variable.
    Environment,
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
                "{variable} is not set and no key was added in Settings for {}. Add one in Settings, or \
                 export {variable} in the environment the workbench runs in. Never paste a key into chat.",
                provider.name()
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

/// The configured provider keys.
#[derive(Clone)]
pub struct ProviderKeys {
    keys: Vec<(ProviderId, Secret, KeySource)>,
}

impl ProviderKeys {
    /// Read the keys through `lookup`, which is asked for exactly the variables in
    /// [`ProviderId::env_var`]. Production passes `|name| std::env::var(name).ok()`. A blank value
    /// counts as not set, and surrounding whitespace is trimmed.
    pub fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self::resolve(lookup, [])
    }

    /// The keys in use: for each provider the stored key if there is one, else the environment's.
    /// `stored` holds the plain values of the keys saved in Settings. A blank value counts as not
    /// set, and surrounding whitespace is trimmed.
    pub fn resolve(
        lookup: impl Fn(&str) -> Option<String>,
        stored: impl IntoIterator<Item = (ProviderId, String)>,
    ) -> Self {
        let stored: Vec<(ProviderId, String)> = stored.into_iter().collect();
        let clean = |v: &str| {
            let v = v.trim();
            (!v.is_empty()).then(|| v.to_owned())
        };
        let keys = ProviderId::ALL
            .into_iter()
            .filter_map(|provider| {
                let typed = stored
                    .iter()
                    .find(|(p, _)| *p == provider)
                    .and_then(|(_, v)| clean(v))
                    .map(|v| (Secret(v), KeySource::Stored));
                let (secret, source) = typed.or_else(|| {
                    lookup(provider.env_var())
                        .and_then(|v| clean(&v))
                        .map(|v| (Secret(v), KeySource::Environment))
                })?;
                Some((provider, secret, source))
            })
            .collect();
        Self { keys }
    }

    /// Where `provider`'s key came from, or `None` if it has none.
    pub fn source(&self, provider: ProviderId) -> Option<KeySource> {
        self.keys
            .iter()
            .find(|(p, _, _)| *p == provider)
            .map(|(_, _, source)| *source)
    }

    /// The key for `provider`, or an error that names the variable to set.
    pub fn key(&self, provider: ProviderId) -> Result<&Secret, ConfigError> {
        self.keys
            .iter()
            .find(|(p, _, _)| *p == provider)
            .map(|(_, secret, _)| secret)
            .ok_or(ConfigError::MissingKey {
                provider,
                variable: provider.env_var(),
            })
    }

    /// Which providers have a key. Never the keys themselves.
    pub fn configured(&self) -> Vec<ProviderId> {
        self.keys.iter().map(|(p, _, _)| *p).collect()
    }

    /// A redactor that removes these exact keys, as well as anything that looks like a secret.
    /// Use it for every log line, API response and model prompt.
    pub fn redactor(&self) -> Redactor {
        self.keys
            .iter()
            .fold(Redactor::standard(), |redactor, (_, secret, _)| {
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
