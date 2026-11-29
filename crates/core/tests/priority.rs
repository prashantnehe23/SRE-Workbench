//! The priority band (S6.2/S6.3b): RPN bands, with severity floors so a catastrophic failure cannot
//! be buried by a low RPN. The idea is from the owner's fmea-automation repository (its ADR-020),
//! written here for reliability: "confirmed exploit" becomes "the failure path is seen in traces".

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sre_core::priority::{Band, lowers_watchlist_severity, on_watchlist, priority_for};
use sre_core::{Score, rpn};

fn s(n: u8) -> Score {
    Score::new(n).unwrap()
}

fn band(sev: u8, occ: u8, det: u8, seen: bool) -> Band {
    priority_for(s(sev), s(occ), s(det), seen).band
}

#[test]
fn the_rpn_alone_sets_the_band_at_200_and_400_exclusive() {
    assert_eq!(rpn(s(8), s(5), s(5)), 200);
    assert_eq!(band(8, 5, 5, false), Band::Medium, "200 is not above 200");
    assert_eq!(band(7, 5, 6, false), Band::High, "210");
    assert_eq!(rpn(s(8), s(5), s(10)), 400);
    assert_eq!(band(8, 5, 10, false), Band::High, "400 is not above 400");
    assert_eq!(band(9, 9, 5, false), Band::Critical, "405");
    assert_eq!(band(1, 1, 1, false), Band::Medium);
}

#[test]
fn a_catastrophic_severity_is_never_below_high_whatever_the_rpn() {
    // S10 O3 D3 is RPN 90: Medium on RPN alone.
    assert_eq!(rpn(s(10), s(3), s(3)), 90);
    let p = priority_for(s(10), s(3), s(3), false);
    assert_eq!(p.band, Band::High);
    assert!(
        p.reason.contains("severity 10") && p.reason.contains("90") && p.reason.contains("Medium"),
        "{}",
        p.reason
    );
    assert_eq!(band(9, 1, 1, false), Band::High);
    assert_eq!(band(8, 1, 1, false), Band::Medium, "8 is not catastrophic");
}

#[test]
fn severity_10_with_a_failure_path_seen_in_traces_and_weak_detection_is_critical() {
    let p = priority_for(s(10), s(3), s(6), true);
    assert_eq!(p.band, Band::Critical);
    assert!(
        p.reason.contains("seen in the traces") && p.reason.contains("D6"),
        "{}",
        p.reason
    );
    assert_eq!(band(10, 3, 5, true), Band::High, "detection below 6");
    assert_eq!(band(10, 3, 6, false), Band::High, "path not seen");
    assert_eq!(
        band(9, 3, 9, true),
        Band::High,
        "only severity 10 is lifted"
    );
}

#[test]
fn the_watchlist_is_severity_9_and_above_and_lowering_off_it_is_noticed() {
    assert!(on_watchlist(s(9)) && on_watchlist(s(10)) && !on_watchlist(s(8)));
    assert!(lowers_watchlist_severity(s(10), s(8)));
    assert!(lowers_watchlist_severity(s(9), s(1)));
    assert!(!lowers_watchlist_severity(s(10), s(9)), "still on it");
    assert!(!lowers_watchlist_severity(s(8), s(3)), "was never on it");
}
