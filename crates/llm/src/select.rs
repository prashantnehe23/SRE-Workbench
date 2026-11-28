//! Choosing a provider and model per project and per stage (S2.4).
//!
//! A project has one default choice and optional overrides by stage. A run may also ask for a
//! choice (the API's `startStage` body); that wins. Pure data: persisting a project's
//! configuration is the server's job.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sre_core::Stage;

use crate::config::{ConfigError, ProviderId, ProviderKeys};
use crate::openai::{OpenAiCompatible, Profile};
use crate::provider::Provider;

/// A provider and a model name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub provider: ProviderId,
    pub model: String,
}

impl Choice {
    pub fn new(provider: ProviderId, model: &str) -> Self {
        Self {
            provider,
            model: model.to_owned(),
        }
    }

    /// The adapter for this provider, using its key and its endpoint profile. Fails with the
    /// name of the variable to set when the key is missing.
    pub fn build(&self, keys: &ProviderKeys) -> Result<Arc<dyn Provider>, ConfigError> {
        let key = keys.key(self.provider)?.clone();
        let profile = match self.provider {
            ProviderId::OpenAi => Profile::openai(),
            ProviderId::Mistral => Profile::mistral(),
        };
        Ok(Arc::new(OpenAiCompatible::new(
            profile,
            key,
            keys.redactor(),
        )))
    }
}

/// A project's model configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelConfig {
    pub default: Choice,
    #[serde(default)]
    pub stages: HashMap<Stage, Choice>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidModelConfig(pub String);

impl fmt::Display for InvalidModelConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid model configuration: {}", self.0)
    }
}

impl std::error::Error for InvalidModelConfig {}

impl ModelConfig {
    pub fn new(default: Choice) -> Self {
        Self {
            default,
            stages: HashMap::new(),
        }
    }

    /// Parse and check: known providers and stages, no empty model names.
    pub fn from_json(json: &str) -> Result<Self, InvalidModelConfig> {
        let config: Self =
            serde_json::from_str(json).map_err(|e| InvalidModelConfig(e.to_string()))?;
        let empty = std::iter::once(&config.default)
            .chain(config.stages.values())
            .any(|c| c.model.trim().is_empty());
        if empty {
            return Err(InvalidModelConfig("a model name is empty".into()));
        }
        Ok(config)
    }

    /// The choice for `stage`: the run's own request, else the stage override, else the default.
    pub fn choice_for(&self, stage: Stage, requested: Option<Choice>) -> Choice {
        requested
            .or_else(|| self.stages.get(&stage).cloned())
            .unwrap_or_else(|| self.default.clone())
    }
}
