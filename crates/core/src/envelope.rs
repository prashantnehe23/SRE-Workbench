//! The fact envelope (R1). Every graph node and edge embeds one.
//!
//! Changing this file changes the contract every stage and the UI depend on:
//! update the schemas and `CHANGELOG.md` with it.

use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use crate::error::ValidationError;

fn non_empty(field: &'static str, value: String) -> Result<String, ValidationError> {
    if value.trim().is_empty() {
        Err(ValidationError::Empty { field })
    } else {
        Ok(value)
    }
}

/// A natural key for a node (for example `service:checkout`). Never empty (R18).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Id(String);

impl Id {
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        non_empty("id", value.into()).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Id {
    type Error = ValidationError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<Id> for String {
    fn from(id: Id) -> Self {
        id.0
    }
}

impl JsonSchema for Id {
    fn schema_name() -> Cow<'static, str> {
        "Id".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "minLength": 1,
            "description": "Natural key of a node, for example `service:checkout`."
        })
    }
}

/// Pointer to the evidence behind a fact: an Evidence node id, or a citation such as
/// `src/checkout/main.go:120-130` or `trace:<id>/span:<id>`. Never empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EvidenceRef(String);

impl EvidenceRef {
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        non_empty("evidence_ref", value.into()).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for EvidenceRef {
    type Error = ValidationError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<EvidenceRef> for String {
    fn from(r: EvidenceRef) -> Self {
        r.0
    }
}

impl JsonSchema for EvidenceRef {
    fn schema_name() -> Cow<'static, str> {
        "EvidenceRef".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "minLength": 1,
            "description": "Evidence node id or citation (file:lines, trace/span ids). Never empty."
        })
    }
}

/// How sure we are, from 0 to 1 inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Confidence(f64);

impl Confidence {
    pub fn new(value: f64) -> Result<Self, ValidationError> {
        if (0.0..=1.0).contains(&value) {
            Ok(Self(value))
        } else {
            Err(ValidationError::OutOfRange {
                field: "confidence",
                value,
                expected: "a number from 0 to 1",
            })
        }
    }

    pub fn get(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for Confidence {
    type Error = ValidationError;
    fn try_from(value: f64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<Confidence> for f64 {
    fn from(c: Confidence) -> Self {
        c.0
    }
}

impl JsonSchema for Confidence {
    fn schema_name() -> Cow<'static, str> {
        "Confidence".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({"type": "number", "minimum": 0.0, "maximum": 1.0})
    }
}

/// Unix time in milliseconds. Supplied by the caller: `core` has no clock (R13).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct Timestamp(pub i64);

/// Where a fact came from. Precedence on disagreement (R5): trace > code > manifest > doc > llm.
/// `human` records a person's edit or override.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Trace,
    Code,
    Manifest,
    Doc,
    Llm,
    Human,
}

/// Lifecycle of a fact. Model output starts `Proposed`; only the validator sets `Verified` (R2);
/// a named person sets `Approved` (R4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Proposed,
    Verified,
    Approved,
    Rejected,
}

/// The pipeline stage that produced a fact: the nine stages of the workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Journey,
    Topology,
    Code,
    ServiceView,
    Fmea,
    Sli,
    Baseline,
    Slo,
    Dashboard,
}

/// Provenance carried by every node and edge (R1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FactEnvelope {
    pub source: Source,
    pub confidence: Confidence,
    pub evidence_ref: EvidenceRef,
    /// Commit of the repository the fact was read at. Absent for facts that are not from code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub stage: Stage,
    pub status: Status,
    pub created_at: Timestamp,
}

impl FactEnvelope {
    /// A new envelope is always `Proposed` (R2). Source and evidence are required, and
    /// empty evidence is rejected when the `EvidenceRef` is built.
    pub fn new(
        source: Source,
        confidence: Confidence,
        evidence_ref: EvidenceRef,
        stage: Stage,
        created_at: Timestamp,
    ) -> Self {
        Self {
            source,
            confidence,
            evidence_ref,
            commit: None,
            stage,
            status: Status::Proposed,
            created_at,
        }
    }

    pub fn with_commit(mut self, commit: impl Into<String>) -> Self {
        self.commit = Some(commit.into());
        self
    }
}

/// Anything that carries a fact envelope: every node and edge type.
pub trait Fact {
    fn envelope(&self) -> &FactEnvelope;
}
