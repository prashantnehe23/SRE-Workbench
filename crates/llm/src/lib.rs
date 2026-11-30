//! Model gateway: provider configuration (S0.8), the provider trait and adapters (S2.3, S2.4),
//! structured output and repair (S2.5), metering and cost cap (S2.6), record and replay (S2.10).
//!
//! Text sent to a model is `sre_core::redact::RedactedText`, which only a `Redactor` can make
//! (R12); the provider call takes that type, never `&str`.

pub mod config;
pub mod data;
pub mod live;
pub mod meter;
pub mod openai;
pub mod price;
pub mod provider;
pub mod replay;
pub mod secrets;
pub mod select;
pub mod structured;
pub mod verify;
