//! Portable core: types, fact envelope, catalogue, SLI menu and SLO maths.
//!
//! R13: no file, network or clock access; must build for `wasm32-unknown-unknown`.
//! Because there is no clock, timestamps are always supplied by the caller.
//!
//! The library is named `sre_core` (the package is `core`) so it does not
//! shadow Rust's built-in `core` crate.

pub mod budget;
pub mod catalogue;
mod edges;
mod envelope;
mod error;
mod nodes;
pub mod priority;
pub mod ratio;
pub mod redact;
pub mod schema;
pub mod sli_menu;
pub mod slo_options;

pub use edges::{
    Affects, CallMode, Calls, Detects, Has, MeasuredAt, SupportedBy, Targets, Traverses,
};
pub use envelope::{
    Confidence, EvidenceRef, Fact, FactEnvelope, Id, Source, Stage, Status, Timestamp,
};
pub use error::ValidationError;
pub use nodes::{
    Comparison, Component, ComponentKind, Condition, ConditionValue, CriticalityLabel, EventSource,
    Evidence, EvidenceLocator, ExternalDependency, FailureMode, GoodEvents, Journey, JourneyKind,
    Override, Rule, RuleKind, Scalar, Score, ScoreSource, ScoreSources, Service, Sli, SliScope,
    Slo, Step, Target, Tenet, Threshold, ValidEvents, rpn,
};
pub use ratio::sli_ratio;
