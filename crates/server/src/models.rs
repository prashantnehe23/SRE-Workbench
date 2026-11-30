//! How the server gets a model (S1.1): one trait, so a stage handler never builds a provider
//! itself and tests can inject a scripted one.
//!
//! * [`EnvModels`] is what `main` uses: keys come from the environment only (R12, S0.8); the model is
//!   `WORKBENCH_MODEL` (`openai/<model>` or `mistral/<model>`) or, failing that, a default for the
//!   first provider that has a key. Every provider it hands out is [`Metered`] for one stage of one
//!   run (R14), so the run's cost cap is enforced (S2.6).
//! * With no key configured, [`Workspace::models`](crate::workspace::Workspace::models) is `None` and
//!   the endpoints that need a model answer 503 `model_not_configured`.

use std::fmt;
use std::sync::Arc;

use llm::config::{ProviderId, ProviderKeys};
use llm::meter::Metered;
use llm::price::PriceTable;
use llm::provider::Provider;
use llm::select::{Choice, ModelConfig};
use pipeline::stage::StageEngine;
use sre_core::Stage;
use sre_core::redact::Redactor;

#[derive(Debug)]
pub struct ModelsError(pub String);

impl fmt::Display for ModelsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ModelsError {}

/// A provider for one stage of one run, and the model name to ask for.
pub struct StageModel {
    pub provider: Arc<dyn Provider>,
    pub model: String,
}

pub trait Models: Send + Sync {
    /// A metered provider for `stage` of `run_id`.
    fn for_stage(
        &self,
        engine: &Arc<StageEngine>,
        run_id: &str,
        stage: Stage,
    ) -> Result<StageModel, ModelsError>;

    /// A redactor that knows the configured keys (R12).
    fn redactor(&self) -> Redactor;
}

/// Keys from the environment, one default choice, bundled prices.
pub struct EnvModels {
    keys: ProviderKeys,
    config: ModelConfig,
    prices: PriceTable,
}

fn default_model(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::OpenAi => "gpt-4o-mini",
        ProviderId::Mistral => "mistral-small-latest",
    }
}

impl EnvModels {
    /// `None` when no provider has a key. `setting` is the value of `WORKBENCH_MODEL`, if set
    /// (`openai/gpt-4o`); a setting that is not `provider/model` is an error, not ignored.
    pub fn new(keys: ProviderKeys, setting: Option<&str>) -> Result<Option<Self>, ModelsError> {
        let configured = keys.configured();
        let choice = match setting.map(str::trim).filter(|s| !s.is_empty()) {
            Some(text) => {
                let (provider, model) = text.split_once('/').ok_or_else(|| {
                    ModelsError(format!(
                        "WORKBENCH_MODEL `{text}` must look like `openai/gpt-4o-mini`"
                    ))
                })?;
                let provider = ProviderId::ALL
                    .into_iter()
                    .find(|p| p.name().eq_ignore_ascii_case(provider))
                    .ok_or_else(|| {
                        ModelsError(format!(
                            "WORKBENCH_MODEL names an unknown provider `{provider}`"
                        ))
                    })?;
                if model.trim().is_empty() {
                    return Err(ModelsError("WORKBENCH_MODEL has no model name".into()));
                }
                Choice::new(provider, model.trim())
            }
            None => match configured.first() {
                Some(p) => Choice::new(*p, default_model(*p)),
                None => return Ok(None),
            },
        };
        let prices = PriceTable::bundled().map_err(|e| ModelsError(e.to_string()))?;
        Ok(Some(Self {
            keys,
            config: ModelConfig::new(choice),
            prices,
        }))
    }
}

impl EnvModels {
    /// The provider and model used when nothing asks for another.
    pub fn default_choice(&self) -> &Choice {
        &self.config.default
    }
}

impl Models for EnvModels {
    fn for_stage(
        &self,
        engine: &Arc<StageEngine>,
        run_id: &str,
        stage: Stage,
    ) -> Result<StageModel, ModelsError> {
        let choice = self.config.choice_for(stage, None);
        let inner = choice
            .build(&self.keys)
            .map_err(|e| ModelsError(e.to_string()))?;
        Ok(StageModel {
            provider: Arc::new(Metered::new(
                inner,
                self.prices.clone(),
                engine.clone(),
                run_id,
                stage,
            )),
            model: choice.model,
        })
    }

    fn redactor(&self) -> Redactor {
        self.keys.redactor()
    }
}

/// One fixed provider and model, unmetered. For tests and replay-only use.
pub struct FixedModels {
    pub provider: Arc<dyn Provider>,
    pub model: String,
}

impl Models for FixedModels {
    fn for_stage(
        &self,
        _engine: &Arc<StageEngine>,
        _run_id: &str,
        _stage: Stage,
    ) -> Result<StageModel, ModelsError> {
        Ok(StageModel {
            provider: self.provider.clone(),
            model: self.model.clone(),
        })
    }

    fn redactor(&self) -> Redactor {
        Redactor::standard()
    }
}

/// What `main` uses: keys and each project's model choice come from Settings (and, for keys, the
/// environment), resolved on every call, so a key added or a model changed applies at once. Every
/// provider handed out is [`Metered`] for one stage of one run (R14).
pub struct StoredModels {
    settings: Arc<crate::settings::SettingsService>,
}

impl StoredModels {
    pub fn new(settings: Arc<crate::settings::SettingsService>) -> Self {
        Self { settings }
    }
}

impl Models for StoredModels {
    fn for_stage(
        &self,
        engine: &Arc<StageEngine>,
        run_id: &str,
        stage: Stage,
    ) -> Result<StageModel, ModelsError> {
        let choice = self
            .settings
            .choice_for(engine.project_id(), stage)
            .map_err(|e| ModelsError(e.to_string()))?
            .ok_or_else(|| {
                ModelsError(
                    "no model is configured: add an API key in Settings, or set OPENAI_API_KEY or \
                     MISTRAL_API_KEY and restart the server"
                        .into(),
                )
            })?;
        let inner = choice
            .build(&self.settings.keys())
            .map_err(|e| ModelsError(e.to_string()))?;
        Ok(StageModel {
            provider: Arc::new(Metered::new(
                inner,
                self.settings.prices().clone(),
                engine.clone(),
                run_id,
                stage,
            )),
            model: choice.model,
        })
    }

    fn redactor(&self) -> Redactor {
        self.settings.redactor()
    }
}
