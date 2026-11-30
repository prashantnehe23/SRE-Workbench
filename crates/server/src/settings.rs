//! Model settings (owner-requested; the design follows the owner's `fmea-automation` repository):
//! the provider keys a person typed into Settings, which model each stage asks, and what that costs.
//!
//! Everything is resolved afresh on each call, so a key added in Settings works at once and a
//! project's choice takes effect on its next stage. Keys are stored encrypted when
//! `WORKBENCH_SECRET_KEY` is set (see `llm::secrets`); a key is never returned, logged or put in an
//! error: a person sees dots and its last four characters.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use llm::config::{KeySource, ProviderId, ProviderKeys, Secret};
use llm::openai::Profile;
use llm::price::{CatalogueEntry, PriceTable};
use llm::secrets::{Storage, Vault};
use llm::select::{Choice, ModelConfig};
use llm::verify::{KeyStatus, live_disabled, verify_key};
use pipeline::settings as db;
use rusqlite::Connection;
use serde_json::{Value, json};
use sre_core::Stage;
use sre_core::redact::Redactor;

/// The stages that ask a model, in pipeline order.
pub const MODEL_STAGES: [Stage; 5] = [
    Stage::Journey,
    Stage::Code,
    Stage::Fmea,
    Stage::Sli,
    Stage::Slo,
];

#[derive(Debug)]
pub enum SettingsError {
    NoSuchProject(String),
    UnknownProvider(String),
    /// The request cannot be right: says which part.
    Invalid(String),
    /// The provider refused the key.
    KeyRejected(String),
    /// A choice names a provider that has no key.
    MissingKey(ProviderId),
    /// There is no key to check.
    NothingToCheck(ProviderId),
    /// No typed key to remove.
    NothingToRemove(ProviderId),
    /// Projects still choose this provider's models and nothing else would supply a key.
    InUse(ProviderId, Vec<String>),
    Storage(String),
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchProject(p) => write!(f, "project `{p}` does not exist"),
            Self::UnknownProvider(p) => write!(f, "unknown provider `{p}`; use openai or mistral"),
            Self::Invalid(m) => write!(f, "{m}"),
            Self::KeyRejected(p) => write!(f, "{p} rejected this key. Check it and try again."),
            Self::MissingKey(p) => write!(
                f,
                "no API key is set for {}. Add one first in Settings.",
                p.name()
            ),
            Self::NothingToCheck(p) => write!(f, "there is no key for {} to check", p.name()),
            Self::NothingToRemove(p) => {
                write!(f, "no key was typed in Settings for {}", p.name())
            }
            Self::InUse(p, projects) => write!(
                f,
                "{} models are still chosen by project {}. Choose other models for it first, then remove the key.",
                p.name(),
                projects.join(", ")
            ),
            Self::Storage(m) => write!(f, "settings could not be read or written: {m}"),
        }
    }
}

impl std::error::Error for SettingsError {}

fn storage(e: impl fmt::Display) -> SettingsError {
    SettingsError::Storage(e.to_string())
}

/// What a person sees of a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderView {
    pub id: ProviderId,
    pub display: &'static str,
    pub env_var: &'static str,
    pub key_set: bool,
    pub key_hint: Option<String>,
    /// `settings` or `environment`.
    pub source: Option<&'static str>,
    /// `missing`, `unchecked`, `valid`, `invalid`, `unverified` or `undecryptable`.
    pub status: String,
}

impl ProviderView {
    pub fn json(&self) -> Value {
        json!({
            "id": provider_name(self.id),
            "display": self.display,
            "env_var": self.env_var,
            "key_set": self.key_set,
            "key_hint": self.key_hint,
            "source": self.source,
            "status": self.status,
        })
    }
}

pub fn provider_name(p: ProviderId) -> &'static str {
    match p {
        ProviderId::OpenAi => "openai",
        ProviderId::Mistral => "mistral",
    }
}

pub fn parse_provider(s: &str) -> Result<ProviderId, SettingsError> {
    ProviderId::ALL
        .into_iter()
        .find(|p| provider_name(*p) == s)
        .ok_or_else(|| SettingsError::UnknownProvider(s.to_owned()))
}

fn stage_name(s: Stage) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn default_model(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::OpenAi => "gpt-4o-mini",
        ProviderId::Mistral => "mistral-small-latest",
    }
}

type Lookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Stored keys in plain form, and the providers whose stored key cannot be opened.
type Stored = (Vec<(ProviderId, String)>, Vec<ProviderId>);

/// Reads and writes model settings.
pub struct SettingsService {
    db_path: PathBuf,
    vault: Vault,
    lookup: Lookup,
    prices: PriceTable,
    base_urls: HashMap<ProviderId, String>,
    /// The redactor the response layer and the logger share. Refreshed whenever a key changes.
    shared: Option<crate::redaction::SharedRedactor>,
}

impl SettingsService {
    /// `lookup` reads environment variables (production: `std::env::var`); tests pass a fixed map.
    pub fn new(
        db_path: &std::path::Path,
        vault: Vault,
        lookup: Lookup,
    ) -> Result<Self, SettingsError> {
        Ok(Self {
            db_path: db_path.to_path_buf(),
            vault,
            lookup,
            prices: PriceTable::bundled().map_err(storage)?,
            base_urls: HashMap::new(),
            shared: None,
        })
    }

    /// Check keys for `provider` against another address (tests; a gateway).
    #[must_use]
    pub fn with_base_url(mut self, provider: ProviderId, url: &str) -> Self {
        self.base_urls.insert(provider, url.to_owned());
        self
    }

    /// Keep `shared` up to date with the keys in use (now, and after every change).
    #[must_use]
    pub fn with_shared_redactor(mut self, shared: crate::redaction::SharedRedactor) -> Self {
        shared.set(self.redactor());
        self.shared = Some(shared);
        self
    }

    fn refresh_redactor(&self) {
        if let Some(shared) = &self.shared {
            shared.set(self.redactor());
        }
    }

    pub fn key_storage(&self) -> Storage {
        self.vault.storage()
    }

    pub fn prices(&self) -> &PriceTable {
        &self.prices
    }

    fn conn(&self) -> Result<Connection, SettingsError> {
        Connection::open(&self.db_path).map_err(storage)
    }

    fn profile(&self, p: ProviderId) -> Profile {
        let mut profile = match p {
            ProviderId::OpenAi => Profile::openai(),
            ProviderId::Mistral => Profile::mistral(),
        };
        if let Some(url) = self.base_urls.get(&p) {
            profile.base_url = url.clone();
        }
        profile
    }

    /// Stored keys in plain form, and the providers whose stored key cannot be opened.
    fn stored(&self, conn: &Connection) -> Result<Stored, SettingsError> {
        let mut plain = Vec::new();
        let mut broken = Vec::new();
        for (p, value) in db::stored_keys(conn).map_err(storage)? {
            match self.vault.decrypt(&value) {
                Ok(k) => plain.push((p, k)),
                Err(_) => broken.push(p),
            }
        }
        Ok((plain, broken))
    }

    fn resolve(&self, conn: &Connection) -> Result<(ProviderKeys, Vec<ProviderId>), SettingsError> {
        let (plain, broken) = self.stored(conn)?;
        let lookup = self.lookup.clone();
        Ok((ProviderKeys::resolve(move |n| lookup(n), plain), broken))
    }

    /// The keys in use right now: a typed key, else the environment's.
    pub fn keys(&self) -> ProviderKeys {
        self.conn()
            .and_then(|c| self.resolve(&c))
            .map(|(k, _)| k)
            .unwrap_or_else(|_| {
                let lookup = self.lookup.clone();
                ProviderKeys::from_env(move |n| lookup(n))
            })
    }

    /// A redactor that knows every key in use (R12).
    pub fn redactor(&self) -> Redactor {
        self.keys().redactor()
    }

    fn view(
        &self,
        conn: &Connection,
        keys: &ProviderKeys,
        broken: &[ProviderId],
        p: ProviderId,
    ) -> Result<ProviderView, SettingsError> {
        let key = keys.key(p).ok();
        let status = match key {
            Some(k) => match db::get_check(conn, p).map_err(storage)? {
                Some(c) if c.key_id == k.id() => c.status,
                _ => "unchecked".to_owned(),
            },
            None if broken.contains(&p) => "undecryptable".to_owned(),
            None => "missing".to_owned(),
        };
        Ok(ProviderView {
            id: p,
            display: p.name(),
            env_var: p.env_var(),
            key_set: key.is_some(),
            key_hint: key.map(Secret::hint),
            source: keys.source(p).map(|s| match s {
                KeySource::Stored => "settings",
                KeySource::Environment => "environment",
            }),
            status,
        })
    }

    pub fn providers(&self) -> Result<Vec<ProviderView>, SettingsError> {
        let conn = self.conn()?;
        let (keys, broken) = self.resolve(&conn)?;
        ProviderId::ALL
            .into_iter()
            .map(|p| self.view(&conn, &keys, &broken, p))
            .collect()
    }

    pub fn provider(&self, p: ProviderId) -> Result<ProviderView, SettingsError> {
        let conn = self.conn()?;
        let (keys, broken) = self.resolve(&conn)?;
        self.view(&conn, &keys, &broken, p)
    }

    /// Check a typed key with the provider, then keep it (encrypted when there is a secret key).
    /// A key the provider rejects is not kept.
    pub fn set_key(
        &self,
        p: ProviderId,
        typed: &str,
        now: i64,
    ) -> Result<ProviderView, SettingsError> {
        let secret = Secret::new(typed)
            .ok_or_else(|| SettingsError::Invalid("the key must not be empty".into()))?;
        let status = verify_key(&self.profile(p), &secret, live_disabled());
        if status == KeyStatus::Invalid {
            return Err(SettingsError::KeyRejected(p.name().to_owned()));
        }
        let conn = self.conn()?;
        let stored = self.vault.encrypt(secret.expose()).map_err(storage)?;
        db::put_key(&conn, p, &stored, now).map_err(storage)?;
        db::put_check(&conn, p, &secret.id(), status.as_str(), now).map_err(storage)?;
        self.refresh_redactor();
        self.provider(p)
    }

    /// Remove the key typed for `p`. A key from the environment is untouched.
    pub fn remove_key(&self, p: ProviderId) -> Result<ProviderView, SettingsError> {
        let conn = self.conn()?;
        // Without the typed key, would a project be left choosing a provider that has no key?
        let env_has_one = (self.lookup)(p.env_var()).is_some_and(|v| !v.trim().is_empty());
        if !env_has_one {
            let users: Vec<String> = db::all_model_configs(&conn)
                .map_err(storage)?
                .into_iter()
                .filter(|(_, json)| {
                    ModelConfig::from_json(json).is_ok_and(|c| {
                        std::iter::once(&c.default)
                            .chain(c.stages.values())
                            .any(|choice| choice.provider == p)
                    })
                })
                .map(|(project, _)| project)
                .collect();
            if !users.is_empty()
                && db::stored_keys(&conn)
                    .map_err(storage)?
                    .iter()
                    .any(|(q, _)| *q == p)
            {
                return Err(SettingsError::InUse(p, users));
            }
        }
        if !db::delete_key(&conn, p).map_err(storage)? {
            return Err(SettingsError::NothingToRemove(p));
        }
        self.refresh_redactor();
        self.provider(p)
    }

    /// Check the key in use for `p` again.
    pub fn verify(&self, p: ProviderId, now: i64) -> Result<ProviderView, SettingsError> {
        let conn = self.conn()?;
        let (keys, _) = self.resolve(&conn)?;
        let key = keys.key(p).map_err(|_| SettingsError::NothingToCheck(p))?;
        let status = verify_key(&self.profile(p), key, live_disabled());
        db::put_check(&conn, p, &key.id(), status.as_str(), now).map_err(storage)?;
        self.provider(p)
    }

    /// Every priced model, and whether its provider has a key.
    pub fn catalogue(&self) -> Vec<(CatalogueEntry, bool)> {
        let keys = self.keys();
        self.prices
            .catalogue()
            .into_iter()
            .map(|m| {
                let ready = keys.key(m.provider).is_ok();
                (m, ready)
            })
            .collect()
    }

    fn project_exists(&self, conn: &Connection, project: &str) -> Result<(), SettingsError> {
        let found: Option<i64> = conn
            .query_row("SELECT 1 FROM projects WHERE id = ?1", [project], |r| {
                r.get(0)
            })
            .ok();
        found
            .map(|_| ())
            .ok_or_else(|| SettingsError::NoSuchProject(project.to_owned()))
    }

    /// The default for a project that has chosen nothing: `WORKBENCH_MODEL` if it names a provider
    /// with a key, else the first provider with a key. `None` when there is no key at all.
    fn fallback_default(&self, keys: &ProviderKeys) -> Option<Choice> {
        let wanted = (self.lookup)("WORKBENCH_MODEL").and_then(|text| {
            let (p, m) = text.trim().split_once('/')?;
            let provider = ProviderId::ALL
                .into_iter()
                .find(|x| x.name().eq_ignore_ascii_case(p))?;
            let model = m.trim();
            // Priced, like any choice a person makes: an unpriced model would run outside the cost cap.
            (self.prices.has(provider, model) && keys.key(provider).is_ok())
                .then(|| Choice::new(provider, model))
        });
        if wanted.is_some() {
            return wanted;
        }
        keys.configured()
            .first()
            .map(|p| Choice::new(*p, default_model(*p)))
    }

    fn stored_config(
        &self,
        conn: &Connection,
        project: &str,
    ) -> Result<Option<ModelConfig>, SettingsError> {
        match db::get_model_config(conn, project).map_err(storage)? {
            Some(json) => Ok(Some(ModelConfig::from_json(&json).map_err(storage)?)),
            None => Ok(None),
        }
    }

    /// The choice for `stage` of `project`: its override, else its default, else the fallback.
    /// `None` when no provider has a key.
    pub fn choice_for(
        &self,
        project: Option<&str>,
        stage: Stage,
    ) -> Result<Option<Choice>, SettingsError> {
        let conn = self.conn()?;
        let (keys, _) = self.resolve(&conn)?;
        let config = match project {
            Some(p) => self.stored_config(&conn, p)?,
            None => None,
        };
        Ok(match config {
            Some(c) => Some(c.choice_for(stage, None)),
            None => self.fallback_default(&keys),
        })
    }

    /// A project's model choice and what each model stage would really use.
    pub fn model_config(&self, project: &str) -> Result<Value, SettingsError> {
        let conn = self.conn()?;
        self.project_exists(&conn, project)?;
        let (keys, _) = self.resolve(&conn)?;
        let stored = self.stored_config(&conn, project)?;
        let configured = stored.is_some();
        let config = stored.or_else(|| self.fallback_default(&keys).map(ModelConfig::new));
        let choice_json =
            |c: &Choice| json!({"provider": provider_name(c.provider), "model": c.model});
        let Some(config) = config else {
            return Ok(
                json!({"configured": false, "default": Value::Null, "stages": {}, "effective": []}),
            );
        };
        let stages: BTreeMap<String, Value> = config
            .stages
            .iter()
            .map(|(s, c)| (stage_name(*s), choice_json(c)))
            .collect();
        let effective: Vec<Value> = MODEL_STAGES
            .iter()
            .map(|s| {
                let c = config.choice_for(*s, None);
                let price = self.prices.price(c.provider, &c.model).ok();
                json!({
                    "stage": stage_name(*s),
                    "provider": provider_name(c.provider),
                    "model": c.model,
                    "overridden": config.stages.contains_key(s),
                    "input_per_1m": price.map(|p| p.input),
                    "output_per_1m": price.map(|p| p.output),
                })
            })
            .collect();
        Ok(json!({
            "configured": configured,
            "default": choice_json(&config.default),
            "stages": stages,
            "effective": effective,
        }))
    }

    fn check_choice(
        &self,
        keys: &ProviderKeys,
        c: &Choice,
        what: &str,
    ) -> Result<(), SettingsError> {
        if c.model.trim().is_empty() {
            return Err(SettingsError::Invalid(format!("{what} has no model")));
        }
        if !self.prices.has(c.provider, &c.model) {
            return Err(SettingsError::Invalid(format!(
                "{what}: `{}` is not a model {} offers here. Choose one from the list.",
                c.model,
                c.provider.name()
            )));
        }
        if keys.key(c.provider).is_err() {
            return Err(SettingsError::MissingKey(c.provider));
        }
        Ok(())
    }

    /// Save a project's choice after checking every model is priced and every provider has a key.
    pub fn set_model_config(
        &self,
        project: &str,
        config: ModelConfig,
        now: i64,
    ) -> Result<Value, SettingsError> {
        let conn = self.conn()?;
        self.project_exists(&conn, project)?;
        if let Some(s) = config.stages.keys().find(|s| !MODEL_STAGES.contains(s)) {
            return Err(SettingsError::Invalid(format!(
                "the {} stage does not use a model, so it has no choice to make",
                stage_name(*s)
            )));
        }
        let (keys, _) = self.resolve(&conn)?;
        self.check_choice(&keys, &config.default, "the default")?;
        for (s, c) in &config.stages {
            self.check_choice(&keys, c, &format!("the {} stage", stage_name(*s)))?;
        }
        let json = serde_json::to_string(&config).map_err(storage)?;
        db::set_model_config(&conn, project, &json, now).map_err(storage)?;
        drop(conn);
        self.model_config(project)
    }
}
