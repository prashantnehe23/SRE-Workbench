//! Metering and the cost cap (S2.6, R14).
//!
//! [`Metered`] wraps a provider for one stage of one run. Before each call it checks the run's
//! spend against its cap; after each call it writes one row (provider, model, stage, run, tokens,
//! latency, cost, outcome) through a [`CallLog`], whether the call worked or not.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use sre_core::Stage;

use crate::config::ProviderId;
use crate::price::PriceTable;
use crate::provider::{ChatRequest, ChatResponse, Provider, ProviderError};

/// One model call, as stored in `llm_calls`.
#[derive(Debug, Clone, PartialEq)]
pub struct CallRow {
    pub run_id: String,
    pub stage: Stage,
    pub provider: ProviderId,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub latency_ms: u64,
    pub cost_usd: f64,
    pub outcome: String,
    /// Unix milliseconds.
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LogError(pub String);

impl fmt::Display for LogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "call log: {}", self.0)
    }
}

impl std::error::Error for LogError {}

/// Where calls are recorded and spend is read from. The operational store implements it
/// (`pipeline`), so `llm` does not depend on SQLite.
pub trait CallLog: Send + Sync {
    /// Store a row; returns its id.
    fn record(&self, row: &CallRow) -> Result<i64, LogError>;
    /// Replace the outcome of a stored row.
    fn set_outcome(&self, id: i64, outcome: &str) -> Result<(), LogError>;
    /// Total cost of the run's calls so far.
    fn spent_usd(&self, run_id: &str) -> Result<f64, LogError>;
    /// The run's cost cap.
    fn cost_cap_usd(&self, run_id: &str) -> Result<f64, LogError>;
}

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

fn system_clock() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub struct Metered {
    inner: Arc<dyn Provider>,
    prices: PriceTable,
    log: Arc<dyn CallLog>,
    run_id: String,
    stage: Stage,
    clock: Clock,
    last: Mutex<Option<i64>>,
}

impl Metered {
    pub fn new(
        inner: Arc<dyn Provider>,
        prices: PriceTable,
        log: Arc<dyn CallLog>,
        run_id: &str,
        stage: Stage,
    ) -> Self {
        Self {
            inner,
            prices,
            log,
            run_id: run_id.to_owned(),
            stage,
            clock: Arc::new(system_clock),
            last: Mutex::new(None),
        }
    }

    /// Replace the clock (unix milliseconds). For tests.
    #[must_use]
    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    fn row(
        &self,
        model: &str,
        outcome: &str,
        latency_ms: u64,
        usage: crate::provider::Usage,
        cost: f64,
    ) -> CallRow {
        CallRow {
            run_id: self.run_id.clone(),
            stage: self.stage,
            provider: self.inner.id(),
            model: model.to_owned(),
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            latency_ms,
            cost_usd: cost,
            outcome: outcome.to_owned(),
            created_at: (self.clock)(),
        }
    }

    fn remember(&self, id: i64) {
        if let Ok(mut last) = self.last.lock() {
            *last = Some(id);
        }
    }
}

fn metering_error(e: &LogError) -> ProviderError {
    ProviderError::Metering(e.to_string())
}

impl Provider for Metered {
    fn id(&self) -> ProviderId {
        self.inner.id()
    }

    fn supports_json_schema(&self) -> bool {
        self.inner.supports_json_schema()
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        // Fail closed: without a price or a readable spend the cap cannot be enforced.
        self.prices
            .price(self.inner.id(), &request.model)
            .map_err(|e| ProviderError::UnknownPrice(e.to_string()))?;
        let spent = self
            .log
            .spent_usd(&self.run_id)
            .map_err(|e| metering_error(&e))?;
        let cap = self
            .log
            .cost_cap_usd(&self.run_id)
            .map_err(|e| metering_error(&e))?;
        if spent >= cap {
            return Err(ProviderError::CostCap { spent, cap });
        }

        let started = Instant::now();
        let result = self.inner.chat(request);
        let latency = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match result {
            Ok(response) => {
                let cost = self
                    .prices
                    .cost(self.inner.id(), &request.model, response.usage)
                    .map_err(|e| ProviderError::UnknownPrice(e.to_string()))?;
                let row = self.row(&request.model, "answered", latency, response.usage, cost);
                let id = self.log.record(&row).map_err(|e| metering_error(&e))?;
                self.remember(id);
                Ok(response)
            }
            Err(error) => {
                let row = self.row(
                    &request.model,
                    error.outcome(),
                    latency,
                    Default::default(),
                    0.0,
                );
                let id = self.log.record(&row).map_err(|e| metering_error(&e))?;
                self.remember(id);
                Err(error)
            }
        }
    }

    fn annotate_last_call(&self, outcome: &str) {
        let id = self.last.lock().ok().and_then(|l| *l);
        if let Some(id) = id {
            // Best effort: the call itself is already recorded.
            let _ = self.log.set_outcome(id, outcome);
        }
    }
}
