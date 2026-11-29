//! JSON Schema for every type. Committed under `schemas/`; a test fails if they drift.

use schemars::{Schema, schema_for};

/// `(type name, schema)` for the envelope, every node and every edge.
pub fn all() -> Vec<(&'static str, Schema)> {
    use crate::*;
    vec![
        ("FactEnvelope", schema_for!(FactEnvelope)),
        ("Journey", schema_for!(Journey)),
        ("Step", schema_for!(Step)),
        ("Service", schema_for!(Service)),
        ("Component", schema_for!(Component)),
        ("ExternalDependency", schema_for!(ExternalDependency)),
        ("FailureMode", schema_for!(FailureMode)),
        ("Rule", schema_for!(Rule)),
        ("Override", schema_for!(Override)),
        ("Sli", schema_for!(Sli)),
        ("Slo", schema_for!(Slo)),
        ("Evidence", schema_for!(Evidence)),
        ("Traverses", schema_for!(Traverses)),
        ("Calls", schema_for!(Calls)),
        ("Has", schema_for!(Has)),
        ("Affects", schema_for!(Affects)),
        ("MeasuredAt", schema_for!(MeasuredAt)),
        ("Detects", schema_for!(Detects)),
        ("Targets", schema_for!(Targets)),
        ("SupportedBy", schema_for!(SupportedBy)),
    ]
}
