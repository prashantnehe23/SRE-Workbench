//! S7.1: the SLI menu. Which tenets an SLI may measure depends on the journey's kind, so proposals
//! follow accepted practice; a proposal outside the menu is rejected by validation.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sre_core::sli_menu::{check_tenet, menu_for, validate_proposal};
use sre_core::{
    Comparison, Condition, ConditionValue, EventSource, FactEnvelope, GoodEvents, Id, JourneyKind,
    Scalar, Sli, SliScope, Source, Stage, Tenet, Timestamp, ValidEvents,
};
use sre_core::{Confidence, EvidenceRef};

#[test]
fn each_journey_kind_has_exactly_the_tenets_the_backlog_lists() {
    use Tenet::*;
    assert_eq!(
        menu_for(JourneyKind::RequestResponse),
        [Availability, Latency, Quality]
    );
    assert_eq!(
        menu_for(JourneyKind::DataPipeline),
        [Freshness, Correctness, Coverage, Throughput]
    );
    assert_eq!(
        menu_for(JourneyKind::Storage),
        [Durability, Availability, Latency]
    );
}

#[test]
fn a_tenet_outside_the_menu_for_the_kind_is_rejected_with_what_is_allowed() {
    assert!(check_tenet(JourneyKind::RequestResponse, Tenet::Latency).is_ok());
    assert!(check_tenet(JourneyKind::DataPipeline, Tenet::Freshness).is_ok());
    assert!(check_tenet(JourneyKind::Storage, Tenet::Durability).is_ok());
    let e = check_tenet(JourneyKind::RequestResponse, Tenet::Freshness).unwrap_err();
    assert_eq!(e.tenet, Tenet::Freshness);
    assert_eq!(e.kind, JourneyKind::RequestResponse);
    let text = e.to_string();
    assert!(
        text.contains("freshness")
            && text.contains("request_response")
            && text.contains("availability")
            && text.contains("latency")
            && text.contains("quality"),
        "{text}"
    );
    // Every tenet is on some menu or other, and a few are off most.
    assert!(check_tenet(JourneyKind::Storage, Tenet::Quality).is_err());
    assert!(check_tenet(JourneyKind::DataPipeline, Tenet::Latency).is_err());
}

fn sli(tenet: Tenet) -> Sli {
    let env = FactEnvelope::new(
        Source::Llm,
        Confidence::new(0.6).unwrap(),
        EvidenceRef::new("evidence:x").unwrap(),
        Stage::Sli,
        Timestamp(1),
    );
    Sli {
        id: Id::new("sli:x").unwrap(),
        name: "x".into(),
        tenet,
        scope: SliScope::Boundary,
        valid: ValidEvents {
            description: "requests".into(),
            source: EventSource::Span,
            service: "web".into(),
            name: "POST /buy".into(),
            filters: vec![],
        },
        good: GoodEvents {
            description: "answered".into(),
            conditions: vec![Condition {
                field: "status_code".into(),
                op: Comparison::Neq,
                value: ConditionValue::One(Scalar::Text("ERROR".into())),
            }],
        },
        threshold: None,
        envelope: env,
    }
}

#[test]
fn a_proposal_is_checked_against_its_journey_s_kind() {
    assert!(validate_proposal(JourneyKind::RequestResponse, &sli(Tenet::Availability)).is_ok());
    assert!(validate_proposal(JourneyKind::DataPipeline, &sli(Tenet::Availability)).is_err());
    assert!(validate_proposal(JourneyKind::Storage, &sli(Tenet::Quality)).is_err());
}

// ---- R6: an SLI is a ratio of good events to valid events, never a bare percentile ----

use sre_core::Threshold;
use sre_core::sli_menu::{RatioError, validate_ratio};

fn latency_sli(threshold: Option<f64>, cond_value: f64, field: &str, op: Comparison) -> Sli {
    let mut s = sli(Tenet::Latency);
    s.good.conditions = vec![Condition {
        field: field.into(),
        op,
        value: ConditionValue::One(Scalar::Number(cond_value)),
    }];
    s.threshold = threshold.map(|value| Threshold {
        value,
        unit: "ms".into(),
    });
    s
}

#[test]
fn a_latency_sli_is_the_share_of_valid_events_faster_than_a_threshold() {
    assert!(
        validate_ratio(&latency_sli(
            Some(300.0),
            300.0,
            "duration_ms",
            Comparison::Lte
        ))
        .is_ok()
    );
    assert!(
        validate_ratio(&latency_sli(
            Some(300.0),
            300.0,
            "duration_ms",
            Comparison::Lt
        ))
        .is_ok()
    );
    // No threshold, or the condition does not use it, or it does not compare durations.
    assert_eq!(
        validate_ratio(&latency_sli(None, 300.0, "duration_ms", Comparison::Lte)),
        Err(RatioError::LatencyNeedsThreshold)
    );
    assert_eq!(
        validate_ratio(&latency_sli(
            Some(300.0),
            250.0,
            "duration_ms",
            Comparison::Lte
        )),
        Err(RatioError::LatencyConditionMismatch)
    );
    assert_eq!(
        validate_ratio(&latency_sli(
            Some(300.0),
            300.0,
            "status_code",
            Comparison::Lte
        )),
        Err(RatioError::LatencyConditionMismatch)
    );
    assert_eq!(
        validate_ratio(&latency_sli(
            Some(300.0),
            300.0,
            "duration_ms",
            Comparison::Gte
        )),
        Err(RatioError::LatencyConditionMismatch)
    );
}

#[test]
fn a_bare_percentile_is_not_an_sli() {
    for field in [
        "p95",
        "p99_latency_ms",
        "latency_percentile",
        "P50",
        "duration_p90",
    ] {
        let mut s = sli(Tenet::Availability);
        s.good.conditions[0].field = field.into();
        assert_eq!(
            validate_ratio(&s),
            Err(RatioError::Percentile(field.to_owned())),
            "{field}"
        );
    }
    // A valid filter on a percentile is refused the same way.
    let mut s = sli(Tenet::Availability);
    s.valid.filters = vec![Condition {
        field: "p95".into(),
        op: Comparison::Lt,
        value: ConditionValue::One(Scalar::Number(1.0)),
    }];
    assert!(matches!(validate_ratio(&s), Err(RatioError::Percentile(_))));
    // An ordinary attribute that merely contains a `p` and digits is fine.
    let mut ok = sli(Tenet::Availability);
    for field in [
        "http.status_code",
        "payment.provider_status",
        "http.response.status",
        "app.page_count",
        "peer.service",
        "port",
    ] {
        ok.good.conditions[0].field = field.into();
        assert!(validate_ratio(&ok).is_ok(), "{field}");
    }
}

#[test]
fn an_sli_with_no_good_event_conditions_is_not_a_ratio() {
    let mut s = sli(Tenet::Availability);
    s.good.conditions.clear();
    assert_eq!(validate_ratio(&s), Err(RatioError::NoGoodConditions));
    assert!(
        RatioError::NoGoodConditions
            .to_string()
            .contains("good events")
    );
}
