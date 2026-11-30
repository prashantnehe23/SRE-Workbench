//! Candidate SLO targets from a baseline (S9.2, R3, R13). Three targets, cautious, balanced and
//! ambitious, are worked out here from the baseline's good and valid counts. A model may later
//! word an explanation of them; it never chooses or changes a number.
//!
//! Targets come from a ladder of familiar values (90%, 95%, 99%, 99.5%, 99.9%, 99.95%, 99.99%),
//! so a team is offered numbers it recognises rather than one like 99.43%:
//!
//! * **balanced**: the highest rung the baseline still meets, that is, the baseline uses no more
//!   than all of that rung's budget;
//! * **cautious**: the highest rung the baseline meets using half the budget or less, so there is
//!   room for a bad day;
//! * **ambitious**: the next rung above balanced, which the baseline would miss.
//!
//! A baseline with no bad event proves less than it seems, so it is treated as having at least
//! one: a short run of perfect results cannot justify the top of the ladder.

use crate::Target;
use crate::budget::{Counts, budget_consumed, budget_events, budget_minutes, compliance};

/// The targets on offer, loosest to strictest.
pub const LADDER: [f64; 7] = [0.90, 0.95, 0.99, 0.995, 0.999, 0.9995, 0.9999];

/// A rung is within the cautious limit when the baseline uses at most this share of its budget.
const CAUTIOUS_LIMIT: f64 = 0.5;
/// Rounding slack for comparing a burn rate with a limit (`1 - 0.99` is not exact).
const EPSILON: f64 = 1e-9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionName {
    Cautious,
    Balanced,
    Ambitious,
}

impl OptionName {
    pub fn as_str(self) -> &'static str {
        match self {
            OptionName::Cautious => "cautious",
            OptionName::Balanced => "balanced",
            OptionName::Ambitious => "ambitious",
        }
    }
}

/// One candidate target and what it would have meant for the baseline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SloOption {
    pub name: OptionName,
    pub target: Target,
    /// Bad events the target allows at the baseline's volume, rounded to a whole number.
    pub budget_events: u64,
    /// The same budget as minutes of full outage over the 30-day window.
    pub budget_minutes: f64,
    pub baseline_ratio: f64,
    /// Whether the baseline would have met this target.
    pub baseline_met: bool,
    /// The share of the budget the baseline would have used; above 1 means exhausted.
    pub consumed: f64,
}

/// The three options for a baseline, or `None` when it has no valid events.
pub fn propose(baseline: Counts) -> Option<[SloOption; 3]> {
    let ratio = compliance(baseline)?;
    // At least one bad event, so a short perfect run does not look flawless.
    let error = baseline.bad().max(1) as f64 / baseline.valid as f64;
    let burn = |i: usize| error / (1.0 - LADDER[i]);
    let highest = |limit: f64| {
        (0..LADDER.len())
            .rev()
            .find(|&i| burn(i) <= limit + EPSILON)
    };
    let top = LADDER.len() - 1;

    let mut b = highest(1.0).unwrap_or(0);
    let mut c = highest(CAUTIOUS_LIMIT).unwrap_or(0);
    // Three different rungs, in order: cautious below balanced below ambitious.
    if b == 0 {
        b = 1;
    }
    c = c.min(b - 1);
    let mut a = b + 1;
    if a > top {
        // No room above: slide all three down so the top rung is ambitious.
        a = top;
        b = top - 1;
        c = c.min(b - 1);
    }

    let build = |name, i: usize| -> Option<SloOption> {
        let target = Target::new(LADDER[i]).ok()?;
        Some(SloOption {
            name,
            target,
            budget_events: budget_events(target, baseline.valid)?.round() as u64,
            budget_minutes: budget_minutes(target),
            baseline_ratio: ratio,
            baseline_met: ratio + EPSILON >= target.get(),
            consumed: budget_consumed(target, baseline)?,
        })
    };
    Some([
        build(OptionName::Cautious, c)?,
        build(OptionName::Balanced, b)?,
        build(OptionName::Ambitious, a)?,
    ])
}

/// What one chosen target would have meant for the baseline (S13.9's fine-tune control): the same
/// figures as an option, for any target. `None` when the baseline has no valid events.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TargetFigures {
    pub target: Target,
    pub budget_events: u64,
    pub budget_minutes: f64,
    pub baseline_ratio: f64,
    pub baseline_met: bool,
    pub consumed: f64,
}

pub fn evaluate(target: Target, baseline: Counts) -> Option<TargetFigures> {
    let ratio = compliance(baseline)?;
    Some(TargetFigures {
        target,
        budget_events: budget_events(target, baseline.valid)?.round() as u64,
        budget_minutes: budget_minutes(target),
        baseline_ratio: ratio,
        baseline_met: ratio + EPSILON >= target.get(),
        consumed: budget_consumed(target, baseline)?,
    })
}
