//! S0.2: fact envelope validation (R1) and round-trip of every node and edge type.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code: the no-unwrap rule is for non-test I/O

use serde::Serialize;
use serde::de::DeserializeOwned;
use sre_core::*;
use std::fmt::Debug;

fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}

fn env() -> FactEnvelope {
    FactEnvelope::new(
        Source::Code,
        Confidence::new(0.9).unwrap(),
        EvidenceRef::new("src/checkout/main.go:120-130").unwrap(),
        Stage::Code,
        Timestamp(1_764_345_600_000),
    )
    .with_commit("abc1234")
}

/// Serialize, deserialize, compare; and check the envelope is embedded with
/// `source` and `evidence_ref` present in the JSON (R1).
fn round_trip<T: Fact + Serialize + DeserializeOwned + PartialEq + Debug>(value: T) {
    let json = serde_json::to_value(&value).unwrap();
    let envelope = json.get("envelope").expect("envelope field present");
    for key in [
        "source",
        "confidence",
        "evidence_ref",
        "stage",
        "status",
        "created_at",
    ] {
        assert!(envelope.get(key).is_some(), "envelope missing `{key}`");
    }
    let back: T = serde_json::from_value(json).unwrap();
    assert_eq!(back, value);
    assert_eq!(back.envelope(), value.envelope());
}

#[test]
fn every_node_type_round_trips() {
    round_trip(Journey {
        id: id("journey:checkout"),
        name: "Checkout".into(),
        kind: JourneyKind::RequestResponse,
        description: "shopper pays for the cart".into(),
        business_impact: "lost orders".into(),
        entry_point: "frontend /cart/checkout".into(),
        envelope: env(),
    });
    round_trip(Step {
        id: id("step:1"),
        journey_id: id("journey:checkout"),
        position: 1,
        name: "Review cart".into(),
        description: "".into(),
        envelope: env(),
    });
    round_trip(Service {
        id: id("service:checkout"),
        name: "checkout".into(),
        envelope: env(),
    });
    round_trip(Component {
        id: id("component:checkout.charge"),
        service_id: id("service:checkout"),
        name: "charge call".into(),
        kind: ComponentKind::SynchronousCall,
        envelope: env(),
    });
    round_trip(ExternalDependency {
        id: id("external:card-network"),
        name: "card network".into(),
        envelope: env(),
    });
    round_trip(FailureMode {
        id: id("fm:payment-timeout"),
        component_id: id("component:checkout.charge"),
        name: "timeout".into(),
        effect: "order fails".into(),
        cause: "slow provider".into(),
        tenet: Tenet::Latency,
        catalogue_id: Some("sync_call.timeout".into()),
        severity: Score::new(9).unwrap(),
        occurrence: Score::new(6).unwrap(),
        detection: Score::new(8).unwrap(),
        score_sources: ScoreSources {
            severity: ScoreSource::Rule,
            occurrence: ScoreSource::Rule,
            detection: ScoreSource::Model,
        },
        path_seen: true,
        rationale: Some("No timeout is configured.".into()),
        envelope: env(),
    });
    round_trip(Sli {
        id: id("sli:payment-latency"),
        name: "payment latency".into(),
        tenet: Tenet::Latency,
        scope: SliScope::Component,
        valid: ValidEvents {
            description: "payment requests".into(),
            source: EventSource::Span,
            service: "payment".into(),
            name: "charge".into(),
            filters: vec![Condition {
                field: "http.route".into(),
                op: Comparison::In,
                value: ConditionValue::Many(vec![
                    Scalar::Text("/charge".into()),
                    Scalar::Text("/pay".into()),
                ]),
            }],
        },
        good: GoodEvents {
            description: "answered without error within 300 ms".into(),
            conditions: vec![
                Condition {
                    field: "status_code".into(),
                    op: Comparison::Neq,
                    value: ConditionValue::One(Scalar::Text("ERROR".into())),
                },
                Condition {
                    field: "duration_ms".into(),
                    op: Comparison::Lte,
                    value: ConditionValue::One(Scalar::Number(300.0)),
                },
            ],
        },
        threshold: Some(Threshold {
            value: 300.0,
            unit: "ms".into(),
        }),
        envelope: env(),
    });
    round_trip(Slo {
        id: id("slo:payment-availability"),
        name: "payment availability".into(),
        target: Target::new(0.999).unwrap(),
        envelope: env(),
    });
    round_trip(Evidence {
        id: id("evidence:1"),
        locator: EvidenceLocator::Code {
            file: "src/payment/charge.go".into(),
            line_start: 10,
            line_end: 20,
            symbol: Some("Charge".into()),
        },
        envelope: env(),
    });
    round_trip(Evidence {
        id: id("evidence:2"),
        locator: EvidenceLocator::Trace {
            trace_id: "t1".into(),
            span_id: "s1".into(),
        },
        envelope: env(),
    });
}

#[test]
fn every_edge_type_round_trips() {
    macro_rules! simple {
        ($t:ident) => {
            round_trip($t {
                from: id("a"),
                to: id("b"),
                envelope: env(),
            })
        };
    }
    simple!(Traverses);
    simple!(Has);
    simple!(Affects);
    simple!(MeasuredAt);
    simple!(Detects);
    simple!(Targets);
    simple!(SupportedBy);
    round_trip(Calls {
        from: id("service:checkout"),
        to: id("service:payment"),
        protocol: "grpc".into(),
        mode: CallMode::Sync,
        call_count: Some(200),
        timeout_ms: Some(5000),
        retries: Some(2),
        envelope: env(),
    });
}

#[test]
fn new_envelope_starts_proposed() {
    // R2: nothing is born verified.
    assert_eq!(env().status, Status::Proposed);
}

#[test]
fn envelope_without_source_fails_validation() {
    let mut json = serde_json::to_value(env()).unwrap();
    json.as_object_mut().unwrap().remove("source");
    assert!(serde_json::from_value::<FactEnvelope>(json).is_err());
}

#[test]
fn envelope_without_evidence_ref_fails_validation() {
    let mut json = serde_json::to_value(env()).unwrap();
    json.as_object_mut().unwrap().remove("evidence_ref");
    assert!(serde_json::from_value::<FactEnvelope>(json).is_err());
}

#[test]
fn empty_evidence_ref_is_rejected() {
    assert!(EvidenceRef::new("").is_err());
    assert!(EvidenceRef::new("   ").is_err());
    let mut json = serde_json::to_value(env()).unwrap();
    json["evidence_ref"] = "".into();
    assert!(serde_json::from_value::<FactEnvelope>(json).is_err());
}

#[test]
fn confidence_must_be_between_zero_and_one() {
    assert!(Confidence::new(0.0).is_ok());
    assert!(Confidence::new(1.0).is_ok());
    for bad in [-0.1, 1.1, f64::NAN, f64::INFINITY] {
        assert!(Confidence::new(bad).is_err(), "{bad} accepted");
    }
    let mut json = serde_json::to_value(env()).unwrap();
    json["confidence"] = 1.5.into();
    assert!(serde_json::from_value::<FactEnvelope>(json).is_err());
}

#[test]
fn ids_must_be_non_empty() {
    assert!(Id::new("").is_err());
    assert!(serde_json::from_str::<Id>("\"\"").is_err());
}

#[test]
fn slo_target_must_be_strictly_between_zero_and_one() {
    for bad in [0.0, 1.0, -0.5, 1.5, f64::NAN] {
        assert!(Target::new(bad).is_err(), "{bad} accepted");
    }
    assert!(Target::new(0.95).is_ok());
}

#[test]
fn journey_kind_has_exactly_three_snake_case_values() {
    for (kind, text) in [
        (JourneyKind::RequestResponse, "request_response"),
        (JourneyKind::DataPipeline, "data_pipeline"),
        (JourneyKind::Storage, "storage"),
    ] {
        assert_eq!(serde_json::to_value(kind).unwrap(), text);
    }
    assert!(serde_json::from_str::<JourneyKind>("\"batch\"").is_err());
}

#[test]
fn source_and_status_use_the_values_in_r1() {
    for (s, text) in [
        (Source::Trace, "trace"),
        (Source::Code, "code"),
        (Source::Manifest, "manifest"),
        (Source::Doc, "doc"),
        (Source::Llm, "llm"),
        (Source::Human, "human"),
    ] {
        assert_eq!(serde_json::to_value(s).unwrap(), text);
    }
    for (s, text) in [
        (Status::Proposed, "proposed"),
        (Status::Verified, "verified"),
        (Status::Approved, "approved"),
        (Status::Rejected, "rejected"),
    ] {
        assert_eq!(serde_json::to_value(s).unwrap(), text);
    }
}

#[test]
fn the_sli_schema_requires_at_least_one_good_event_condition() {
    // R6: good events over valid events. This checks the schema text; that an SLI with none is
    // actually rejected is tested against the API schema in crates/server/tests/api_contract.rs.
    let all = sre_core::schema::all();
    let (_, sli) = all.iter().find(|(n, _)| *n == "Sli").unwrap();
    let json = serde_json::to_value(sli).unwrap();
    assert_eq!(
        json["$defs"]["GoodEvents"]["properties"]["conditions"]["minItems"],
        1
    );
}

#[test]
fn condition_values_accept_one_scalar_or_a_list() {
    let one: ConditionValue = serde_json::from_str("300").unwrap();
    assert_eq!(one, ConditionValue::One(Scalar::Number(300.0)));
    let text: ConditionValue = serde_json::from_str("\"ERROR\"").unwrap();
    assert_eq!(text, ConditionValue::One(Scalar::Text("ERROR".into())));
    let many: ConditionValue = serde_json::from_str("[1, 2]").unwrap();
    assert_eq!(
        many,
        ConditionValue::Many(vec![Scalar::Number(1.0), Scalar::Number(2.0)])
    );
    assert!(
        serde_json::from_str::<Comparison>("\"p99\"").is_err(),
        "percentile operators are not allowed"
    );
}

#[test]
fn scores_are_whole_numbers_from_1_to_10_and_the_rpn_is_their_product() {
    use sre_core::{Score, rpn};
    assert!(Score::new(0).is_err() && Score::new(11).is_err());
    assert_eq!(Score::new(1).unwrap().get(), 1);
    assert_eq!(Score::new(10).unwrap().get(), 10);
    assert_eq!(Score::clamped(0).get(), 1);
    assert_eq!(Score::clamped(99).get(), 10);
    assert!(serde_json::from_str::<Score>("0").is_err());
    assert!(serde_json::from_str::<Score>("11").is_err());
    assert!(serde_json::from_str::<Score>("-1").is_err());
    assert_eq!(serde_json::from_str::<Score>("7").unwrap().get(), 7);
    let s = |n| Score::new(n).unwrap();
    assert_eq!(rpn(s(9), s(6), s(8)), 432);
    assert_eq!(rpn(s(1), s(1), s(1)), 1);
    assert_eq!(rpn(s(10), s(10), s(10)), 1000);
}
