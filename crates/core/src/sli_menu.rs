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

/// Why a proposed SLI is not a ratio of good events to valid events (R6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RatioError {
    /// There is no condition saying which valid events are good.
    NoGoodConditions,
    /// A condition is on a percentile (`p95`, `latency_percentile`): a percentile is a statistic of
    /// the events, not a ratio of them.
    Percentile(String),
    /// A latency SLI names no threshold.
    LatencyNeedsThreshold,
    /// A latency SLI's good events do not compare the duration with its threshold.
    LatencyConditionMismatch,
}

impl fmt::Display for RatioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoGoodConditions => f.write_str(
                "an SLI is the ratio of good events to valid events: it needs at least one condition that says which valid events are good",
            ),
            Self::Percentile(field) => write!(
                f,
                "`{field}` is a percentile, and an SLI is a ratio of good events to valid events, not a percentile: say \"the share of requests faster than a threshold\" instead"
            ),
            Self::LatencyNeedsThreshold => f.write_str(
                "a latency SLI is the share of valid events faster than a threshold, so it must name the threshold",
            ),
            Self::LatencyConditionMismatch => f.write_str(
                "a latency SLI's good events must compare the duration (`duration_ms`) with its threshold using `lt` or `lte`",
            ),
        }
    }
}

impl std::error::Error for RatioError {}

/// A field that is a percentile: `p` and two digits as a word (`p95`, `p99_latency`, `duration_p90`),
/// or the word `percentile`.
fn is_percentile(field: &str) -> bool {
    let lower = field.to_ascii_lowercase();
    if lower.contains("percentile") {
        return true;
    }
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w.len() == 3 && w.starts_with('p') && w[1..].bytes().all(|b| b.is_ascii_digit()))
}

/// Check that an SLI is a ratio of good to valid events (R6): it has good-event conditions, none is
/// on a percentile, and a latency SLI's threshold is the one its conditions compare the duration with.
pub fn validate_ratio(sli: &Sli) -> Result<(), RatioError> {
    if sli.good.conditions.is_empty() {
        return Err(RatioError::NoGoodConditions);
    }
    for c in sli.good.conditions.iter().chain(sli.valid.filters.iter()) {
        if is_percentile(&c.field) {
            return Err(RatioError::Percentile(c.field.clone()));
        }
    }
    if sli.tenet == Tenet::Latency {
        let threshold = sli
            .threshold
            .as_ref()
            .ok_or(RatioError::LatencyNeedsThreshold)?;
        let compares = sli.good.conditions.iter().any(|c| {
            matches!(c.field.as_str(), "duration_ms" | "duration" | "latency_ms")
                && matches!(c.op, crate::Comparison::Lt | crate::Comparison::Lte)
                && matches!(&c.value, crate::ConditionValue::One(crate::Scalar::Number(n)) if (*n - threshold.value).abs() < f64::EPSILON)
        });
        if !compares {
            return Err(RatioError::LatencyConditionMismatch);
        }
    }
    Ok(())
}
