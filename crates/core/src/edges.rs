//! Edge types. Each embeds a [`FactEnvelope`] (R1) and names its two ends by [`Id`].
//! Which node types an edge may join is enforced by the graph store, not here.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::envelope::{Fact, FactEnvelope, Id};

macro_rules! simple_edge {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            pub from: Id,
            pub to: Id,
            pub envelope: FactEnvelope,
        }

        impl Fact for $name {
            fn envelope(&self) -> &FactEnvelope {
                &self.envelope
            }
        }
    };
}

simple_edge!(
    /// Step TRAVERSES Service: the step uses the service.
    Traverses
);
simple_edge!(
    /// Journey HAS Step, or Service HAS Component.
    Has
);
simple_edge!(
    /// FailureMode AFFECTS Step: the failure is felt at that step.
    Affects
);
simple_edge!(
    /// SLI MEASURED_AT Component: where the SLI is measured.
    MeasuredAt
);
simple_edge!(
    /// SLI DETECTS FailureMode.
    Detects
);
simple_edge!(
    /// SLO TARGETS SLI.
    Targets
);
simple_edge!(
    /// Any fact SUPPORTED_BY Evidence.
    SupportedBy
);

/// Whether a call waits for its response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CallMode {
    Sync,
    Async,
}

/// Service CALLS Service (or ExternalDependency). The topology stage writes these. The code stage
/// also writes `Component CALLS Service` from an outbound call's component to the service it calls,
/// carrying the call's timeout and retries; those start at a component id, not a service id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Calls {
    pub from: Id,
    pub to: Id,
    pub protocol: String,
    pub mode: CallMode,
    /// Number of observed calls, when derived from traces.
    pub call_count: Option<u64>,
    pub timeout_ms: Option<u64>,
    pub retries: Option<u32>,
    pub envelope: FactEnvelope,
}

impl Fact for Calls {
    fn envelope(&self) -> &FactEnvelope {
        &self.envelope
    }
}
