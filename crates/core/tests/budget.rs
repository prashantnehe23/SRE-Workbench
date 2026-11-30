//! S9.1: the SLO arithmetic (R7, R13). One tested implementation, so every screen and export agrees.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sre_core::Target;
use sre_core::budget::{
    Counts, TimeToExhaustion, WINDOW_MINUTES, budget_consumed, budget_events, budget_minutes,
    budget_remaining, burn_rate, compliance, error_budget, status, time_to_exhaustion,
    window_counts,
};

fn t(v: f64) -> Target {
    Target::new(v).unwrap()
}

fn counts(good: u64, valid: u64) -> Counts {
    Counts { good, valid }
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn the_window_is_30_days_of_minutes() {
    assert_eq!(WINDOW_MINUTES, 43_200.0);
}

#[test]
fn a_99_9_percent_target_allows_43_2_minutes_of_full_outage_in_30_days() {
    assert!(
        near(budget_minutes(t(0.999)), 43.2),
        "{}",
        budget_minutes(t(0.999))
    );
    assert!(near(error_budget(t(0.999)), 0.001));
}

#[test]
fn a_full_outage_of_that_length_uses_the_whole_budget() {
    // 10 requests a minute for 30 days; 43.2 minutes of outage is 432 bad requests.
    let c = counts(432_000 - 432, 432_000);
    assert!(near(budget_consumed(t(0.999), c).unwrap(), 1.0));
    assert!(near(budget_remaining(t(0.999), c).unwrap(), 0.0));
}

#[test]
fn a_95_percent_target_leaves_5_percent_of_valid_events_as_budget() {
    assert!(near(error_budget(t(0.95)), 0.05));
    assert!(near(budget_events(t(0.95), 1000).unwrap(), 50.0));
    assert!(near(budget_events(t(0.95), 20_000).unwrap(), 1000.0));
}

#[test]
fn compliance_is_good_over_valid() {
    assert_eq!(compliance(counts(720, 1000)), Some(0.72));
}

#[test]
fn consumed_remaining_and_burn_rate_follow_from_the_bad_events() {
    // 99.9% target, 10,000 valid events, 5 bad: half the 10-event budget gone.
    let c = counts(9_995, 10_000);
    assert!(near(budget_consumed(t(0.999), c).unwrap(), 0.5));
    assert!(near(budget_remaining(t(0.999), c).unwrap(), 0.5));
    assert!(near(burn_rate(t(0.999), c).unwrap(), 0.5));
    // 14.4 times the allowed rate: 1.44% errors against a 0.1% budget.
    assert!(near(
        burn_rate(t(0.999), counts(9_856, 10_000)).unwrap(),
        14.4
    ));
    // Overspent: more than the whole budget, so remaining is below zero rather than hidden.
    assert!(budget_remaining(t(0.999), counts(9_900, 10_000)).unwrap() < 0.0);
}

#[test]
fn time_to_exhaustion_uses_the_remaining_budget_and_the_recent_burn_rate() {
    let all_good = counts(1_000_000, 1_000_000);
    // A full budget burning at 14.4x lasts 30 days / 14.4 = 3,000 minutes.
    let fast = counts(9_856, 10_000);
    match time_to_exhaustion(t(0.999), all_good, fast) {
        TimeToExhaustion::Minutes(m) => assert!(near(m, 3_000.0), "{m}"),
        other => panic!("{other:?}"),
    }
    // Burning at exactly 1x for a window that has used half: 15 days left.
    let half_used = counts(999_500, 1_000_000);
    let steady = counts(9_990, 10_000);
    match time_to_exhaustion(t(0.999), half_used, steady) {
        TimeToExhaustion::Minutes(m) => assert!(near(m, 21_600.0), "{m}"),
        other => panic!("{other:?}"),
    }
    // Nothing going wrong now: it does not run out at this rate.
    assert_eq!(
        time_to_exhaustion(t(0.999), half_used, all_good),
        TimeToExhaustion::Never
    );
    // Already past the budget.
    assert_eq!(
        time_to_exhaustion(t(0.999), counts(9_900, 10_000), fast),
        TimeToExhaustion::Already
    );
}

#[test]
fn a_window_with_no_valid_events_has_no_data_everywhere() {
    let none = counts(0, 0);
    let some = counts(10, 10);
    assert_eq!(compliance(none), None);
    assert_eq!(budget_events(t(0.99), 0), None);
    assert_eq!(budget_consumed(t(0.99), none), None);
    assert_eq!(budget_remaining(t(0.99), none), None);
    assert_eq!(burn_rate(t(0.99), none), None);
    assert_eq!(status(t(0.99), none), None);
    assert_eq!(
        time_to_exhaustion(t(0.99), none, some),
        TimeToExhaustion::NoData
    );
    assert_eq!(
        time_to_exhaustion(t(0.99), some, none),
        TimeToExhaustion::NoData
    );
}

#[test]
fn a_status_gathers_the_figures_for_one_window() {
    let s = status(t(0.999), counts(9_995, 10_000)).unwrap();
    assert_eq!((s.good, s.valid, s.bad), (9_995, 10_000, 5));
    assert!(near(s.compliance, 0.9995));
    assert!(near(s.budget_events, 10.0));
    assert!(near(s.consumed, 0.5) && near(s.remaining, 0.5));
}

/// A small fixed-seed generator, so the property test needs no extra crate and never changes.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

#[test]
fn property_remaining_is_never_above_100_percent_and_zero_valid_events_is_no_data() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for _ in 0..20_000 {
        // Targets from very loose to very tight, never 0 or 1.
        let target =
            Target::new((rng.unit() * 0.999_999 + 0.000_000_5).clamp(1e-9, 1.0 - 1e-9)).unwrap();
        let valid = match rng.next() % 4 {
            0 => 0,
            1 => rng.next() % 100,
            2 => rng.next() % 1_000_000,
            _ => rng.next() % 1_000_000_000_000,
        };
        // Good events may even exceed valid (bad input): the figures must still hold.
        let good = if rng.next().is_multiple_of(10) {
            valid.saturating_add(rng.next() % 50)
        } else {
            (rng.unit() * valid as f64) as u64
        };
        let c = counts(good, valid);
        let remaining = budget_remaining(target, c);
        assert_eq!(remaining.is_none(), valid == 0, "{target:?} {c:?}");
        if let Some(r) = remaining {
            assert!(r <= 1.0, "remaining {r} for {target:?} {c:?}");
            assert!(r.is_finite());
            let consumed = budget_consumed(target, c).unwrap();
            assert!(consumed >= 0.0 && consumed.is_finite());
            assert!(
                near(consumed + r, 1.0) || (consumed + r - 1.0).abs() < 1e-6 * consumed.max(1.0)
            );
            let comp = compliance(c).unwrap();
            assert!((0.0..=1.0).contains(&comp));
            assert!(burn_rate(target, c).unwrap() >= 0.0);
        }
    }
}

#[test]
fn the_rolling_window_counts_the_buckets_of_the_last_30_days_and_no_others() {
    let now = 1_700_000_000_i64;
    let window = 30 * 24 * 60 * 60;
    let buckets = [
        (now - window, 5, 5),       // exactly 30 days ago: just outside
        (now - window + 60, 7, 10), // the oldest minute still inside
        (now - 3_600, 90, 100),     // an hour ago
        (now, 40, 50),              // this minute
        (now + 60, 1_000, 1_000),   // the future is not counted
    ];
    let c = window_counts(buckets, now);
    assert_eq!(c, counts(7 + 90 + 40, 10 + 100 + 50));
    assert_eq!(
        window_counts(std::iter::empty::<(i64, u64, u64)>(), now),
        counts(0, 0)
    );
    // It is a rolling window: a minute later the oldest bucket drops out.
    assert_eq!(
        window_counts(buckets, now + 60),
        counts(90 + 40 + 1_000, 100 + 50 + 1_000),
        "the minute at now + 60 is now inside and the oldest one has left"
    );
}

#[test]
fn the_burn_rate_alerts_are_the_three_standard_windows_and_each_uses_its_budget_share() {
    use sre_core::budget::{BURN_ALERTS, Severity};
    // 14.4x over 1 hour with a 5 minute check; 6x over 6 hours with 30 minutes; 1x over 3 days with 6 hours.
    let got: Vec<(f64, u32, u32)> = BURN_ALERTS
        .iter()
        .map(|a| (a.burn_rate, a.long_window_minutes, a.short_window_minutes))
        .collect();
    assert_eq!(got, vec![(14.4, 60, 5), (6.0, 360, 30), (1.0, 4_320, 360)]);
    assert_eq!(
        BURN_ALERTS.map(|a| a.severity),
        [Severity::Page, Severity::Page, Severity::Ticket]
    );
    // The share of the whole 30-day budget each one spends before it fires: 2%, 5% and 10%.
    let shares: Vec<f64> = BURN_ALERTS.iter().map(|a| a.budget_share()).collect();
    for (got, want) in shares.iter().zip([0.02, 0.05, 0.10]) {
        assert!((got - want).abs() < 1e-9, "{got} vs {want}");
    }
}

#[test]
fn an_alert_fires_at_its_burn_rate_times_the_error_budget() {
    use sre_core::budget::BURN_ALERTS;
    let t = Target::new(0.995).unwrap();
    let want = [0.072, 0.03, 0.005];
    for (a, w) in BURN_ALERTS.iter().zip(want) {
        assert!((a.error_ratio_threshold(t) - w).abs() < 1e-12, "{a:?}");
    }
}

mod dashboard_state {
    use super::*;
    use sre_core::budget::{
        BudgetState, RECENT_MINUTES, budget_remaining_events, recent_counts, state,
    };

    #[test]
    fn no_valid_events_is_no_data_never_healthy() {
        assert_eq!(
            state(t(0.99), counts(0, 0), counts(5, 10)),
            BudgetState::NoData
        );
    }

    #[test]
    fn a_spent_budget_is_exhausted_even_when_the_last_hour_is_clean() {
        // 99%: 100 events allow 1 bad. 5 bad is overspent.
        assert_eq!(
            state(t(0.99), counts(95, 100), counts(10, 10)),
            BudgetState::Exhausted
        );
        // Exactly spent counts as exhausted: nothing is left.
        assert_eq!(
            state(t(0.99), counts(99, 100), counts(10, 10)),
            BudgetState::Exhausted
        );
    }

    #[test]
    fn budget_left_but_spent_faster_than_allowed_in_the_last_hour_is_burning() {
        // Window 1000 events with 5 bad is half the budget at 99%. The last hour: 2 bad of 100 is 2x.
        assert_eq!(
            state(t(0.99), counts(995, 1000), counts(98, 100)),
            BudgetState::Burning
        );
    }

    #[test]
    fn a_burn_rate_of_exactly_one_is_not_burning_and_a_quiet_hour_is_healthy() {
        assert_eq!(
            state(t(0.99), counts(995, 1000), counts(99, 100)),
            BudgetState::Healthy
        );
        assert_eq!(
            state(t(0.99), counts(995, 1000), counts(0, 0)),
            BudgetState::Healthy
        );
    }

    #[test]
    fn remaining_events_are_whole_and_negative_when_overspent() {
        assert_eq!(budget_remaining_events(t(0.99), counts(995, 1000)), Some(5));
        assert_eq!(budget_remaining_events(t(0.99), counts(95, 100)), Some(-4));
        assert_eq!(budget_remaining_events(t(0.99), counts(0, 0)), None);
    }

    #[test]
    fn the_recent_hour_has_the_same_edges_as_the_window() {
        let now = 100_000;
        let hour = i64::from(RECENT_MINUTES) * 60;
        let b = [
            (now - hour, 1, 1),      // exactly an hour old: out
            (now - hour + 60, 2, 3), // in
            (now, 4, 5),             // in
            (now + 60, 8, 9),        // the future: out
        ];
        assert_eq!(recent_counts(b, now, RECENT_MINUTES), counts(6, 8));
    }
}

#[test]
fn exhaustion_time_is_now_plus_the_minutes_and_absent_otherwise() {
    use sre_core::budget::exhaustion_at_ms;
    assert_eq!(
        exhaustion_at_ms(1_000, TimeToExhaustion::Minutes(2.0)),
        Some(1_000_000 + 120_000)
    );
    for t in [
        TimeToExhaustion::NoData,
        TimeToExhaustion::Already,
        TimeToExhaustion::Never,
        TimeToExhaustion::Minutes(f64::INFINITY),
    ] {
        assert_eq!(exhaustion_at_ms(1_000, t), None, "{t:?}");
    }
}
