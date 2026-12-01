//! Node types. Each embeds a [`FactEnvelope`] (R1) in its `envelope` field.

use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use crate::envelope::{Fact, FactEnvelope, Id};
use crate::error::ValidationError;

/// Kind of journey; selects the SLI menu (S7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JourneyKind {
    RequestResponse,
    DataPipeline,
    Storage,
}

/// Reliability tenet an SLI or failure mode maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Tenet {
    Availability,
    Latency,
    Throughput,
    Coverage,
    Correctness,
    Quality,
    Freshness,
    Durability,
}

/// Component type, used to pick failure modes from the catalogue (S6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ComponentKind {
    SynchronousCall,
    Queue,
    Datastore,
    Compute,
    DataPipeline,
}

/// A user journey: what a person is trying to achieve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Journey {
    pub id: Id,
    pub name: String,
    pub kind: JourneyKind,
    pub description: String,
    pub business_impact: String,
    pub entry_point: String,
    pub envelope: FactEnvelope,
}

/// One ordered step of a journey.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub id: Id,
    pub journey_id: Id,
    /// 1-based position in the journey.
    pub position: u32,
    pub name: String,
    pub description: String,
    pub envelope: FactEnvelope,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub id: Id,
    pub name: String,
    pub envelope: FactEnvelope,
}

/// A part of a service where behaviour (calls, queues, stores) can be analysed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub id: Id,
    pub service_id: Id,
    pub name: String,
    pub kind: ComponentKind,
    pub envelope: FactEnvelope,
}

/// A system outside the workbench's scope that a service depends on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalDependency {
    pub id: Id,
    pub name: String,
    pub envelope: FactEnvelope,
}

/// A severity, occurrence or detection score: a whole number from 1 to 10, 10 being worst (most
/// severe, most likely, hardest to detect). FMEA scales as in IEC 60812.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct Score(u8);

impl Score {
    pub const MIN: u8 = 1;
    pub const MAX: u8 = 10;

    pub fn new(value: u8) -> Result<Self, ValidationError> {
        if (Self::MIN..=Self::MAX).contains(&value) {
            Ok(Self(value))
        } else {
            Err(ValidationError::OutOfRange {
                field: "score",
                value: f64::from(value),
                expected: "a whole number from 1 to 10",
            })
        }
    }

    /// `value` limited to 1..=10, for arithmetic that may leave the scale.
    pub fn clamped(value: u32) -> Self {
        let v = value.clamp(u32::from(Self::MIN), u32::from(Self::MAX));
        Self(u8::try_from(v).unwrap_or(Self::MAX))
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for Score {
    type Error = ValidationError;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<Score> for u8 {
    fn from(s: Score) -> Self {
        s.0
    }
}

impl JsonSchema for Score {
    fn schema_name() -> Cow<'static, str> {
        "Score".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({"type": "integer", "minimum": 1, "maximum": 10})
    }
}

/// Risk priority number: severity x occurrence x detection, from 1 to 1000.
pub fn rpn(severity: Score, occurrence: Score, detection: Score) -> u16 {
    u16::from(severity.get()) * u16::from(occurrence.get()) * u16::from(detection.get())
}

/// Who set a score.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScoreSource {
    /// A deterministic rule applied to evidence (R3).
    Rule,
    /// The model proposed it, with a written rationale.
    Model,
    /// A person set or edited it.
    Human,
}

/// Where each of the three scores came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScoreSources {
    pub severity: ScoreSource,
    pub occurrence: ScoreSource,
    pub detection: ScoreSource,
}

/// A way a component can fail and what it does to the journey (S6.2), scored for FMEA.
/// `rpn` is not stored: it is [`rpn`] of the three scores.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FailureMode {
    pub id: Id,
    pub component_id: Id,
    /// The catalogue entry it instantiates (`sync_call.timeout`), or none for one the model added.
    pub catalogue_id: Option<String>,
    pub name: String,
    pub effect: String,
    pub cause: String,
    pub tenet: Tenet,
    pub severity: Score,
    pub occurrence: Score,
    pub detection: Score,
    pub score_sources: ScoreSources,
    /// Whether the traces showed the path this failure would take when it was analysed. It feeds the
    /// priority band (`priority::priority_for`) and is not a score.
    pub path_seen: bool,
    /// Why the model proposed the scores it did; none when rules or people set them all.
    pub rationale: Option<String>,
    pub envelope: FactEnvelope,
}

impl FailureMode {
    /// The priority band of this failure mode, derived from its scores each time it is read.
    pub fn priority(&self) -> crate::priority::Priority {
        crate::priority::priority_for(
            self.severity,
            self.occurrence,
            self.detection,
            self.path_seen,
        )
    }
}

/// What a rule is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleKind {
    Timeout,
    Retry,
    Fallback,
    /// What happens to an error from a call: returned to the caller, logged and carried on, ignored.
    ErrorHandling,
    Business,
}

/// A behaviour of a component that matters when something fails: "an error from the charge call is
/// returned to the caller", "the email call times out after one second and the failure is only
/// logged". Extracted from code (S4.2) or proposed from it and checked against it (S4.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: Id,
    pub component_id: Id,
    pub kind: RuleKind,
    /// The rule in a sentence a reviewer can check against the cited code.
    pub statement: String,
    pub envelope: FactEnvelope,
}

/// The label of a service on a journey: whether its failure hurts the journey enough to analyse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CriticalityLabel {
    Critical,
    NotCritical,
}

/// A person's decision that a service is, or is not, critical, whatever its criticality score says
/// (S5.3). One per service: its id is built from the service's id, so deciding again replaces it.
/// Always `source = human`; the score it overrides is never changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Override {
    pub id: Id,
    pub service_id: Id,
    pub label: CriticalityLabel,
    /// Why, in the person's words. Required: an override with no reason is not accepted.
    pub reason: String,
    /// What the criticality score said when the person decided, so an approved override can be read
    /// against what the approver saw even if later traces move the score.
    pub computed_label: CriticalityLabel,
    pub score_at_decision: f64,
    /// Who decided, as the person typed it (there is no authentication in the demo build).
    pub actor: String,
    pub envelope: FactEnvelope,
}

/// A numeric threshold with its unit, for example 300 ms.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Threshold {
    pub value: f64,
    pub unit: String,
}

impl Threshold {
    /// A rate per second (`20 requests/s`): on a throughput SLI it makes each second with traffic
    /// one valid event, good when it served at least `value` requests.
    pub fn is_rate(&self) -> bool {
        self.value.is_finite()
            && self.value > 0.0
            && matches!(
                self.unit.trim().to_ascii_lowercase().as_str(),
                "requests/s" | "req/s" | "rps" | "requests per second" | "requests/second"
            )
    }
}

/// Whether an SLI measures at the user-facing boundary or at one component (R9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SliScope {
    Boundary,
    Component,
}

/// How a field is compared with a value in a [`Condition`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    Eq,
    Neq,
    Lt,
    Lte,
    Gt,
    Gte,
    In,
    NotIn,
}

/// A single value in a condition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Scalar {
    Bool(bool),
    Number(f64),
    Text(String),
}

/// The value a field is compared with: one scalar, or a list for `in` and `not_in`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ConditionValue {
    One(Scalar),
    Many(Vec<Scalar>),
}

/// `field op value`, for example `duration_ms lte 300` or `status_code neq ERROR`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    /// A span or metric attribute, or a built-in such as `duration_ms` or `status_code`.
    pub field: String,
    pub op: Comparison,
    pub value: ConditionValue,
}

/// Where valid events are read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventSource {
    Span,
    Metric,
}

/// Which events count (the denominator of the SLI).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ValidEvents {
    /// Plain-language definition, for people.
    pub description: String,
    pub source: EventSource,
    pub service: String,
    /// Span name or metric name.
    pub name: String,
    /// Narrow the events further; all must hold. Empty means every event of that name.
    pub filters: Vec<Condition>,
}

/// Which valid events were good (the numerator of the SLI).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoodEvents {
    /// Plain-language definition, for people.
    pub description: String,
    /// All must hold for a valid event to be good. At least one is required, so an SLI is always
    /// a ratio of good to valid events (R6) and never a bare percentile.
    #[schemars(length(min = 1))]
    pub conditions: Vec<Condition>,
}

/// A service level indicator: good events over valid events (R6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Sli {
    pub id: Id,
    pub name: String,
    pub tenet: Tenet,
    /// Boundary SLIs come first; component SLIs are limited (R9).
    pub scope: SliScope,
    pub valid: ValidEvents,
    pub good: GoodEvents,
    /// The threshold the good-event conditions use, kept for display and the threshold explorer.
    pub threshold: Option<Threshold>,
    pub envelope: FactEnvelope,
}

/// SLO target as a ratio strictly between 0 and 1 (for example 0.999).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Target(f64);

impl Target {
    pub fn new(value: f64) -> Result<Self, ValidationError> {
        if value > 0.0 && value < 1.0 {
            Ok(Self(value))
        } else {
            Err(ValidationError::OutOfRange {
                field: "target",
                value,
                expected: "a number above 0 and below 1",
            })
        }
    }

    pub fn get(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for Target {
    type Error = ValidationError;
    fn try_from(value: f64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<Target> for f64 {
    fn from(t: Target) -> Self {
        t.0
    }
}

impl JsonSchema for Target {
    fn schema_name() -> Cow<'static, str> {
        "Target".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({"type": "number", "exclusiveMinimum": 0.0, "exclusiveMaximum": 1.0})
    }
}

/// A service level objective. The window is always 30 days rolling (R7), so it is not a field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Slo {
    pub id: Id,
    pub name: String,
    pub target: Target,
    pub envelope: FactEnvelope,
}

/// Where evidence is found.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum EvidenceLocator {
    Code {
        file: String,
        line_start: u32,
        line_end: u32,
        symbol: Option<String>,
    },
    Trace {
        trace_id: String,
        span_id: String,
    },
    Manifest {
        file: String,
        key: String,
    },
    Doc {
        reference: String,
    },
}

/// A checkable pointer to source material that supports facts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub id: Id,
    pub locator: EvidenceLocator,
    pub envelope: FactEnvelope,
}

macro_rules! impl_fact {
    ($($t:ty),* $(,)?) => {
        $(impl Fact for $t {
            fn envelope(&self) -> &FactEnvelope {
                &self.envelope
            }
        })*
    };
}

impl_fact!(
    Journey,
    Step,
    Service,
    Component,
    ExternalDependency,
    FailureMode,
    Rule,
    Override,
    Sli,
    Slo,
    Evidence
);
