//! Model gateway. S0.8 adds provider configuration; the provider trait and adapters come with S2.3.
//!
//! Text sent to a model must be `sre_core::redact::RedactedText`, which only a `Redactor` can make
//! (R12). The provider call added in S2.3 must take that type, not `&str`.

pub mod config;
