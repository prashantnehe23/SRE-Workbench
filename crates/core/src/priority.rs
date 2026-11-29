//! The priority band of a failure mode (S6.2, S6.3b): where its risk priority number puts it, lifted
//! by severity floors so that a catastrophic failure is not buried by a low number.
//!
//! RPN alone can hide the worst failures: severity 10 with occurrence 3 and detection 3 is 90, which
//! reads as Medium. So severity is a floor under the band, as the AIAG-VDA handbook's action
//! priority does in a fuller form. The design follows the owner's `fmea-automation` repository
//! (its ADR-020), with one change for reliability: "a confirmed exploit" becomes "the failure path
//! is seen in the traces".
//!
//! The band is derived whenever it is read and never stored, so it follows the thresholds below
//! without a migration. All of it is plain arithmetic: `core` stays free of files, network and clock.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{Score, rpn};

/// An RPN above this is Critical.
pub const RPN_CRITICAL_ABOVE: u16 = 400;
/// An RPN above this is High.
pub const RPN_HIGH_ABOVE: u16 = 200;
/// A severity at or above this is never below High, and is on the watchlist.
pub const CATASTROPHIC_SEVERITY: u8 = 9;
/// Severity 10, with the failure path seen and weak detection, is Critical.
pub const CRITICAL_SEVERITY: u8 = 10;
pub const CRITICAL_MIN_DETECTION: u8 = 6;
/// A person who lowers a watchlist severity below 9 must say why, in at least this many characters.
pub const MIN_DOWNGRADE_JUSTIFICATION_CHARS: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Band {
    Medium,
    High,
    Critical,
}

impl fmt::Display for Band {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Critical => "Critical",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Priority {
    pub band: Band,
    /// Why, in a sentence a reviewer can read, including when a floor changed the band.
    pub reason: String,
}

/// The band for these scores. `path_seen` is whether the traces show the path the failure would
/// take; it matters only for the Critical lift.
pub fn priority_for(
    severity: Score,
    occurrence: Score,
    detection: Score,
    path_seen: bool,
) -> Priority {
    let number = rpn(severity, occurrence, detection);
    let (s, d) = (severity.get(), detection.get());
    let by_rpn = if number > RPN_CRITICAL_ABOVE {
        Band::Critical
    } else if number > RPN_HIGH_ABOVE {
        Band::High
    } else {
        Band::Medium
    };
    let mut band = by_rpn;
    let mut reason = format!("{by_rpn}: RPN {number}");
    if s >= CATASTROPHIC_SEVERITY && band < Band::High {
        band = Band::High;
        reason = format!("High: severity {s} floor, RPN {number} alone would be {by_rpn}");
    }
    if s >= CRITICAL_SEVERITY && path_seen && d >= CRITICAL_MIN_DETECTION && band < Band::Critical {
        band = Band::Critical;
        reason = format!(
            "Critical: severity {s} with the failure path seen in the traces and weak detection (D{d}), RPN {number} alone would be {by_rpn}"
        );
    }
    Priority { band, reason }
}

/// Whether a severity puts a failure mode on the catastrophic watchlist.
pub fn on_watchlist(severity: Score) -> bool {
    severity.get() >= CATASTROPHIC_SEVERITY
}

/// Whether changing severity from `current` to `new` takes a watchlist item off the watchlist.
pub fn lowers_watchlist_severity(current: Score, new: Score) -> bool {
    on_watchlist(current) && !on_watchlist(new)
}
