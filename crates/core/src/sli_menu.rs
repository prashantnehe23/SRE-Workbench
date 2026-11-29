//! The SLI menu (S7.1): which reliability tenets an SLI may measure, by the kind of journey.
//!
//! A request a person waits for is measured by availability, latency and quality; a data pipeline by
//! freshness, correctness, coverage and throughput; stored data by durability, availability and
//! latency. The menu keeps proposals to accepted practice (DESIGN section 4), and a proposal outside
//! it fails [`validate_proposal`]. Whether the SLI is a ratio of good to valid events (R6) is a
//! separate check made when the SLI is built (S7.2).

use std::fmt;

use crate::{JourneyKind, Sli, Tenet};

const REQUEST_RESPONSE: [Tenet; 3] = [Tenet::Availability, Tenet::Latency, Tenet::Quality];
const DATA_PIPELINE: [Tenet; 4] = [
    Tenet::Freshness,
    Tenet::Correctness,
    Tenet::Coverage,
    Tenet::Throughput,
];
const STORAGE: [Tenet; 3] = [Tenet::Durability, Tenet::Availability, Tenet::Latency];

/// The tenets an SLI of a journey of this kind may measure, in the order they are offered.
pub fn menu_for(kind: JourneyKind) -> &'static [Tenet] {
    match kind {
        JourneyKind::RequestResponse => &REQUEST_RESPONSE,
        JourneyKind::DataPipeline => &DATA_PIPELINE,
        JourneyKind::Storage => &STORAGE,
    }
}

/// A tenet that is not on the menu for the journey's kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuError {
    pub kind: JourneyKind,
    pub tenet: Tenet,
}

fn kind_word(k: JourneyKind) -> &'static str {
    match k {
        JourneyKind::RequestResponse => "request_response",
        JourneyKind::DataPipeline => "data_pipeline",
        JourneyKind::Storage => "storage",
    }
}

fn tenet_word(t: Tenet) -> &'static str {
    match t {
        Tenet::Availability => "availability",
        Tenet::Latency => "latency",
        Tenet::Throughput => "throughput",
        Tenet::Coverage => "coverage",
        Tenet::Correctness => "correctness",
        Tenet::Quality => "quality",
        Tenet::Freshness => "freshness",
        Tenet::Durability => "durability",
    }
}

impl fmt::Display for MenuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let allowed: Vec<&str> = menu_for(self.kind).iter().map(|t| tenet_word(*t)).collect();
        write!(
            f,
            "an SLI for {} cannot measure {}: the menu for a {} journey is {}",
            kind_word(self.kind),
            tenet_word(self.tenet),
            kind_word(self.kind),
            allowed.join(", ")
        )
    }
}

impl std::error::Error for MenuError {}

/// Whether `tenet` is on the menu for `kind`.
pub fn check_tenet(kind: JourneyKind, tenet: Tenet) -> Result<(), MenuError> {
    if menu_for(kind).contains(&tenet) {
        Ok(())
    } else {
        Err(MenuError { kind, tenet })
    }
}

/// Reject a proposed SLI whose tenet is not on the menu for the journey's kind.
pub fn validate_proposal(kind: JourneyKind, sli: &Sli) -> Result<(), MenuError> {
    check_tenet(kind, sli.tenet)
}
