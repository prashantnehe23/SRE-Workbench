//! SLO, error budget and burn-rate arithmetic (R7, R13). This is the only place it is written:
//! every screen, export and alert rule gets its numbers from here.
//!
//! The window is 30 days, rolling (R7). The error budget is `1 - target`. Every figure that
//! divides by the number of valid events returns `None` for a window with no valid events: "no
//! data" is not 0% and not 100%, and nothing here pretends otherwise.
//!
//! Nothing here reads a clock: the caller says what "now" is.

use crate::Target;
use crate::sli_ratio;

/// The SLO window, in days (R7).
pub const WINDOW_DAYS: u32 = 30;
/// The SLO window in minutes: 43,200.
pub const WINDOW_MINUTES: f64 = (WINDOW_DAYS * 24 * 60) as f64;
/// The SLO window in seconds.
pub const WINDOW_SECONDS: i64 = (WINDOW_DAYS as i64) * 24 * 60 * 60;

/// Good and valid event counts of one window (R6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    pub good: u64,
    pub valid: u64,
}

impl Counts {
    /// Valid events that were not good. Never negative, even if `good` exceeds `valid`.
    pub fn bad(self) -> u64 {
        self.valid.saturating_sub(self.good)
    }
}

/// The error budget as a ratio: `1 - target`. A 99.9% target is 0.001.
pub fn error_budget(target: Target) -> f64 {
    1.0 - target.get()
}

/// The error budget as minutes of full outage in the 30-day window. 99.9% gives 43.2.
pub fn budget_minutes(target: Target) -> f64 {
    error_budget(target) * WINDOW_MINUTES
}

/// How many bad events the budget allows out of `valid` events. `None` when there are none.
pub fn budget_events(target: Target, valid: u64) -> Option<f64> {
    (valid > 0).then(|| error_budget(target) * valid as f64)
}

/// Compliance: good over valid, or `None` when there are no valid events.
pub fn compliance(c: Counts) -> Option<f64> {
    sli_ratio(c.good, c.valid)
}

/// The share of the budget the bad events have used, as a ratio where 1.0 is all of it. It can
/// exceed 1 (overspent). `None` when there are no valid events.
pub fn budget_consumed(target: Target, c: Counts) -> Option<f64> {
    burn_rate(target, c)
}

/// The share of the budget left: `1 - consumed`. At most 1; below 0 when overspent. `None` when
/// there are no valid events.
pub fn budget_remaining(target: Target, c: Counts) -> Option<f64> {
    budget_consumed(target, c).map(|used| 1.0 - used)
}

/// The burn rate of a window: its error ratio divided by the budget ratio. 1.0 uses exactly the
/// budget over the SLO window; 14.4 uses it in 1/14.4 of the window. Over the whole SLO window
/// this is the same number as [`budget_consumed`]; over a short window it says how fast the budget
/// would go if that window were typical. `None` when there are no valid events.
pub fn burn_rate(target: Target, c: Counts) -> Option<f64> {
    if c.valid == 0 {
        return None;
    }
    let error_ratio = c.bad() as f64 / c.valid as f64;
    Some(error_ratio / error_budget(target))
}

/// How long until the budget is gone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TimeToExhaustion {
    /// One of the windows has no valid events.
    NoData,
    /// The budget is already used up.
    Already,
    /// The recent burn rate is zero: at this rate it does not run out.
    Never,
    /// Minutes left at the recent burn rate.
    Minutes(f64),
}

/// Time to exhaustion: the budget still left in the SLO window (`window`) used up at the burn rate
/// of a recent, shorter window (`recent`). A full budget at 14.4 times the allowed rate lasts 3,000
/// minutes.
pub fn time_to_exhaustion(target: Target, window: Counts, recent: Counts) -> TimeToExhaustion {
    let (Some(remaining), Some(burn)) =
        (budget_remaining(target, window), burn_rate(target, recent))
    else {
        return TimeToExhaustion::NoData;
    };
    if remaining <= 0.0 {
        TimeToExhaustion::Already
    } else if burn <= 0.0 {
        TimeToExhaustion::Never
    } else {
        TimeToExhaustion::Minutes(remaining * WINDOW_MINUTES / burn)
    }
}

/// Every figure for one window, in one place.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BudgetStatus {
    pub good: u64,
    pub valid: u64,
    pub bad: u64,
    pub compliance: f64,
    /// How many bad events the budget allows at this volume.
    pub budget_events: f64,
    pub consumed: f64,
    pub remaining: f64,
    pub burn_rate: f64,
}

/// The status of a window, or `None` when it has no valid events.
pub fn status(target: Target, c: Counts) -> Option<BudgetStatus> {
    Some(BudgetStatus {
        good: c.good,
        valid: c.valid,
        bad: c.bad(),
        compliance: compliance(c)?,
        budget_events: budget_events(target, c.valid)?,
        consumed: budget_consumed(target, c)?,
        remaining: budget_remaining(target, c)?,
        burn_rate: burn_rate(target, c)?,
    })
}

/// How far back "now" looks when deciding whether a budget is burning: the last hour.
pub const RECENT_MINUTES: u32 = 60;

/// How an SLO is doing, for a marker or a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetState {
    /// Within budget and not being spent faster than allowed.
    Healthy,
    /// Budget left, but the last hour is spending it faster than allowed.
    Burning,
    /// The budget is used up.
    Exhausted,
    /// No valid events in the window: nothing can be said (never 100%).
    NoData,
}

/// The state from the 30-day window and the recent hour. Exhausted wins; then burning (a recent
/// burn rate above 1); a recent hour with no events does not make a budget burn.
pub fn state(target: Target, window: Counts, recent: Counts) -> BudgetState {
    match budget_remaining(target, window) {
        None => BudgetState::NoData,
        // A budget spent to the last event is exhausted; the tolerance absorbs float error
        // (1 - 0.99 is 0.010000000000000009).
        Some(r) if r <= 1e-9 => BudgetState::Exhausted,
        Some(_) => match burn_rate(target, recent) {
            Some(b) if b > 1.0 => BudgetState::Burning,
            _ => BudgetState::Healthy,
        },
    }
}

/// When the budget runs out, in unix milliseconds, if it is being spent: `now` is unix seconds.
/// `None` for no data, an already spent budget, or a recent burn rate of zero.
pub fn exhaustion_at_ms(now: i64, t: TimeToExhaustion) -> Option<i64> {
    match t {
        TimeToExhaustion::Minutes(m) if m.is_finite() && m >= 0.0 => {
            Some((now as f64 * 1000.0 + m * 60_000.0) as i64)
        }
        _ => None,
    }
}

/// Bad events still allowed in the window at its volume: negative when overspent. `None` when the
/// window has no valid events. Rounded to a whole event.
pub fn budget_remaining_events(target: Target, c: Counts) -> Option<i64> {
    let allowed = budget_events(target, c.valid)?;
    Some((allowed - c.bad() as f64).round() as i64)
}

/// Add up the buckets `(start in unix seconds, good, valid)` of the last `minutes` minutes ending
/// at `now`, with the same edges as [`window_counts`].
pub fn recent_counts(
    buckets: impl IntoIterator<Item = (i64, u64, u64)>,
    now: i64,
    minutes: u32,
) -> Counts {
    let from = now.saturating_sub(i64::from(minutes) * 60);
    buckets
        .into_iter()
        .filter(|(start, _, _)| *start > from && *start <= now)
        .fold(Counts::default(), |acc, (_, good, valid)| Counts {
            good: acc.good.saturating_add(good),
            valid: acc.valid.saturating_add(valid),
        })
}

/// Add up the 1-minute buckets `(start in unix seconds, good, valid)` that fall in the 30 days
/// ending at `now`: those that start after `now - 30 days` and no later than `now`. A bucket
/// exactly 30 days old has left the window; one in the future is not counted yet.
pub fn window_counts(buckets: impl IntoIterator<Item = (i64, u64, u64)>, now: i64) -> Counts {
    let from = now.saturating_sub(WINDOW_SECONDS);
    buckets
        .into_iter()
        .filter(|(start, _, _)| *start > from && *start <= now)
        .fold(Counts::default(), |acc, (_, good, valid)| Counts {
            good: acc.good.saturating_add(good),
            valid: acc.valid.saturating_add(valid),
        })
}

/// How loudly a burn-rate alert speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Wake someone: the budget is going fast.
    Page,
    /// Raise a ticket: the budget is going steadily.
    Ticket,
}

/// One multi-window burn-rate alert: it fires when the burn rate is at or above `burn_rate` over
/// BOTH the long window and the short one. The short window stops it firing on a spike that has
/// already ended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BurnAlert {
    pub burn_rate: f64,
    pub long_window_minutes: u32,
    pub short_window_minutes: u32,
    pub severity: Severity,
}

impl BurnAlert {
    /// The share of the whole 30-day budget spent by the time this alert fires: the burn rate over
    /// the long window, as a fraction of the SLO window. 14.4x for an hour is 2%.
    pub fn budget_share(&self) -> f64 {
        self.burn_rate * f64::from(self.long_window_minutes) / WINDOW_MINUTES
    }

    /// The error ratio (bad over valid events) above which this alert fires for `target`: the burn
    /// rate times the error budget. 14.4x on a 99.5% target fires above 7.2% bad events.
    pub fn error_ratio_threshold(&self, target: Target) -> f64 {
        self.burn_rate * error_budget(target)
    }
}

/// The three standard alerts (the Google SRE Workbook pattern): 14.4x over 1 hour, 6x over 6 hours,
/// 1x over 3 days, each confirmed by a shorter window.
pub const BURN_ALERTS: [BurnAlert; 3] = [
    BurnAlert {
        burn_rate: 14.4,
        long_window_minutes: 60,
        short_window_minutes: 5,
        severity: Severity::Page,
    },
    BurnAlert {
        burn_rate: 6.0,
        long_window_minutes: 360,
        short_window_minutes: 30,
        severity: Severity::Page,
    },
    BurnAlert {
        burn_rate: 1.0,
        long_window_minutes: 4_320,
        short_window_minutes: 360,
        severity: Severity::Ticket,
    },
];
