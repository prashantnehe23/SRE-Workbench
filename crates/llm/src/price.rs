//! Prices per model (S2.6): configuration, not code. USD per million tokens, read from JSON.
//! The bundled default is `config/model-prices.json`; a deployment can load its own file.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use serde::Deserialize;

use crate::config::ProviderId;
use crate::provider::Usage;

const BUNDLED: &str = include_str!("../../../config/model-prices.json");

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Price {
    /// USD per million input tokens.
    pub input: f64,
    /// USD per million output tokens.
    pub output: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PriceError {
    /// The file is not valid price configuration.
    Invalid(String),
    /// No price for this model.
    Unknown { provider: ProviderId, model: String },
}

impl fmt::Display for PriceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(m) => write!(f, "invalid price configuration: {m}"),
            Self::Unknown { provider, model } => write!(
                f,
                "no price configured for {}/{model}; add it to the price file so the cost cap can be enforced",
                provider.name().to_lowercase()
            ),
        }
    }
}

impl std::error::Error for PriceError {}

#[derive(Debug, Clone, PartialEq)]
pub struct PriceTable {
    models: HashMap<String, Price>,
}

#[derive(Deserialize)]
struct File {
    models: HashMap<String, Price>,
}

fn key(provider: ProviderId, model: &str) -> String {
    let p = match provider {
        ProviderId::OpenAi => "openai",
        ProviderId::Mistral => "mistral",
    };
    format!("{p}/{model}")
}

impl PriceTable {
    pub fn from_json(json: &str) -> Result<Self, PriceError> {
        let file: File =
            serde_json::from_str(json).map_err(|e| PriceError::Invalid(e.to_string()))?;
        if let Some((k, _)) = file.models.iter().find(|(_, p)| {
            !(p.input >= 0.0 && p.output >= 0.0 && p.input.is_finite() && p.output.is_finite())
        }) {
            return Err(PriceError::Invalid(format!(
                "{k}: prices must be finite and not negative"
            )));
        }
        Ok(Self {
            models: file.models,
        })
    }

    pub fn from_file(path: &Path) -> Result<Self, PriceError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| PriceError::Invalid(format!("{}: {e}", path.display())))?;
        Self::from_json(&text)
    }

    /// The prices shipped in `config/model-prices.json`.
    pub fn bundled() -> Result<Self, PriceError> {
        Self::from_json(BUNDLED)
    }

    pub fn price(&self, provider: ProviderId, model: &str) -> Result<Price, PriceError> {
        self.models
            .get(&key(provider, model))
            .copied()
            .ok_or_else(|| PriceError::Unknown {
                provider,
                model: model.to_owned(),
            })
    }

    /// Cost in USD of `usage`.
    pub fn cost(&self, provider: ProviderId, model: &str, usage: Usage) -> Result<f64, PriceError> {
        let p = self.price(provider, model)?;
        Ok((usage.input_tokens as f64 * p.input + usage.output_tokens as f64 * p.output) / 1e6)
    }
}
