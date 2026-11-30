//! S9.2 (the numbers): three candidate targets from a baseline, computed in `core` (R3, R13). The
//! model never sees a choice to make here: it only words what these tests pin down.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sre_core::budget::Counts;
use sre_core::slo_options::{LADDER, OptionName, propose};

fn counts(good: u64, valid: u64) -> Counts {
    Counts { good, valid }
}

fn pct(t: f64) -> String {
    format!("{:.2}", t * 100.0)
}

#[test]
fn a_baseline_of_99_4_percent_gets_95_99_and_99_5() {
    // 60 bad of 10,000: the baseline uses 12% of a 95% budget, 60% of a 99% budget and 120% of a
    // 99.5% budget. Cautious is the highest target it meets within half the budget (95%), balanced
    // the highest it meets at all (99%), ambitious the next one up, which it would miss.
    let o = propose(counts(9_940, 10_000)).unwrap();
    let targets: Vec<String> = o.iter().map(|x| pct(x.target.get())).collect();
    assert_eq!(targets, ["95.00", "99.00", "99.50"]);
    assert_eq!(
        o.iter().map(|x| x.name).collect::<Vec<_>>(),
        [
            OptionName::Cautious,
            OptionName::Balanced,
            OptionName::Ambitious
        ]
    );
    // What each would have meant for the baseline.
    assert!(o[0].baseline_met && o[1].baseline_met && !o[2].baseline_met);
    assert!((o[0].consumed - 0.12).abs() < 1e-9, "{}", o[0].consumed);
    assert!((o[1].consumed - 0.6).abs() < 1e-9);
    assert!((o[2].consumed - 1.2).abs() < 1e-9);
    // The budget at the baseline's volume, as whole events, and over 30 days as minutes.
    assert_eq!(
        o.iter().map(|x| x.budget_events).collect::<Vec<_>>(),
        [500, 100, 50]
    );
    assert!((o[1].budget_minutes - 432.0).abs() < 1e-9);
    assert!((o[2].budget_minutes - 216.0).abs() < 1e-9);
    assert!((o[0].baseline_ratio - 0.994).abs() < 1e-12);
}

#[test]
fn a_perfect_baseline_does_not_justify_absurd_targets() {
    // No bad event in 10,000 is treated as one bad event: the target stays on the ladder's top.
    let o = propose(counts(10_000, 10_000)).unwrap();
    let targets: Vec<String> = o.iter().map(|x| pct(x.target.get())).collect();
    assert_eq!(targets, ["99.90", "99.95", "99.99"]);
    assert!(o.iter().all(|x| x.target.get() <= 0.9999));
    // A tiny run proves less: one bad event is a larger share of 100.
    let small = propose(counts(100, 100)).unwrap();
    assert!(small[1].target.get() < o[1].target.get());
}

#[test]
fn a_baseline_that_misses_everything_still_gets_three_different_targets() {
    let o = propose(counts(5_000, 10_000)).unwrap();
    let targets: Vec<String> = o.iter().map(|x| pct(x.target.get())).collect();
    assert_eq!(targets, ["90.00", "95.00", "99.00"]);
    assert!(o.iter().all(|x| !x.baseline_met));
}

#[test]
fn there_is_nothing_to_propose_from_a_baseline_with_no_valid_events() {
    assert!(propose(counts(0, 0)).is_none());
}

#[test]
fn whatever_the_baseline_the_targets_rise_stay_on_the_ladder_and_the_budget_shrinks() {
    for valid in [1u64, 2, 10, 99, 1_000, 10_000, 1_234_567] {
        let step = (valid / 50).max(1);
        let mut good = 0;
        while good <= valid {
            let o = propose(counts(good, valid)).unwrap();
            let t: Vec<f64> = o.iter().map(|x| x.target.get()).collect();
            assert!(t[0] < t[1] && t[1] < t[2], "{good}/{valid}: {t:?}");
            assert!(
                t.iter().all(|x| LADDER.contains(x)),
                "{good}/{valid}: {t:?}"
            );
            let m: Vec<f64> = o.iter().map(|x| x.budget_minutes).collect();
            assert!(m[0] > m[1] && m[1] > m[2]);
            let c: Vec<f64> = o.iter().map(|x| x.consumed).collect();
            assert!(
                c[0] <= c[1] && c[1] <= c[2],
                "a stricter target uses at least as much of the baseline"
            );
            // `met` agrees with the budget: met exactly when no more than all of it is used.
            for x in &o {
                assert_eq!(x.baseline_met, x.baseline_ratio + 1e-9 >= x.target.get());
            }
            good += step;
        }
        // And the very ends.
        propose(counts(valid, valid)).unwrap();
        propose(counts(0, valid)).unwrap();
    }
}

#[test]
fn the_budget_in_events_is_a_whole_number_rounded_in_core() {
    // 1,234 events at 99.9% allow 1.234 bad events: 1 whole event.
    let o = propose(counts(1_233, 1_234)).unwrap();
    let x = o
        .iter()
        .find(|x| (x.target.get() - 0.999).abs() < 1e-12)
        .expect("99.9% is one of the three");
    assert_eq!(x.budget_events, 1);
    // A million events at 95%, 99% and 99.5% allow 50,000, 10,000 and 5,000.
    let big = propose(counts(990_000, 1_000_000)).unwrap();
    assert_eq!(
        big.iter().map(|x| x.budget_events).collect::<Vec<_>>(),
        [50_000, 10_000, 5_000]
    );
}

#[test]
fn a_baseline_exactly_on_a_rung_meets_it_and_balanced_is_that_rung() {
    // 990 good of 1,000 is exactly 99%: balanced is 99%, it is met, and it uses all the budget.
    let o = propose(counts(990, 1_000)).unwrap();
    assert_eq!(pct(o[1].target.get()), "99.00");
    assert!(o[1].baseline_met);
    assert!((o[1].consumed - 1.0).abs() < 1e-9, "{}", o[1].consumed);
    assert!(!o[2].baseline_met);
}
