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
