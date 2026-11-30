//! S6.2 and S7.2 on the golden fixture: the OpenTelemetry demo's checkout journey, through the topology,
//! code and service view stages, then the FMEA stage.
//!
//! READ THIS BEFORE TRUSTING THE RESULT. The model's answers are AUTHORED by `AuthoredModel` below
//! (written by hand, after reading the demo's code and its answer key), and recorded into
//! `fixtures/llm/` by `REGENERATE_LLM_FIXTURES=1`. They show that the stage's machinery (rule
//! minimums, evidence checks, ranking) turns a sensible analysis into the ranking the criterion asks
//! for. They say nothing about how well a real model would analyse this code.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;

use graph::{FactKey, NodeKind, NodeRecord, StoredFact};
use ingest::manifest::{declared, parse_compose, parse_proto};
use ingest::repo::scan;
use llm::config::ProviderId;
use llm::provider::Provider;
use llm::replay::{DEFAULT_DIR, Recording, ReplayProvider};
use llm::structured::ValidityTally;
use pipeline::code_stage::run_code_stage;
use pipeline::fmea::{FmeaConfig, FmeaRun, run_fmea_stage};
use pipeline::reconcile::run_topology_stage;
use pipeline::service_view::run_stage as run_service_view;
use pipeline::sli::{SliRun, run_sli_stage};
use pipeline::stage::StageEngine;
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use pipeline::validator::GitSource;
use sre_core::priority::Band;
use sre_core::redact::Redactor;
use sre_core::{
    Confidence, EvidenceRef, FactEnvelope, FailureMode, Id, Journey, JourneyKind, Source, Stage,
    Status, Timestamp, rpn,
};
use tempfile::TempDir;

const NOW: i64 = 1_764_345_600_000;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/otel-demo")
}
fn llm_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(DEFAULT_DIR)
}

// ---- the authored models: `support/authored.rs`, shared with the S12.1 end-to-end test ----

#[path = "support/authored.rs"]
mod authored;
use authored::{AuthoredModel, AuthoredSli};

fn model() -> Arc<dyn Provider> {
    if std::env::var("REGENERATE_LLM_FIXTURES").as_deref() == Ok("1") {
        Arc::new(Recording::new(Arc::new(AuthoredModel), llm_dir()))
    } else {
        Arc::new(ReplayProvider::new(llm_dir(), ProviderId::OpenAi))
    }
}

// ---- the world ---------------------------------------------------------------------------

struct World {
    _dir: TempDir,
    engine: Arc<StageEngine>,
    repo: PathBuf,
    commit: String,
    journey: Id,
}

fn world() -> World {
    let dir = TempDir::new().unwrap();
    let conn = open_with(
        &StoreFiles {
            db: &dir.path().join("w.db"),
            graph: None,
            backup_dir: &dir.path().join("b"),
        },
        MIGRATIONS,
        "20261128T000000Z",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO projects (id, name, created_at) VALUES ('p1','demo',1)",
        [],
    )
    .unwrap();
    let graph = Arc::new(graph::sqlite::SqliteGraph::open(&dir.path().join("g.sqlite")).unwrap());
    let engine = Arc::new(StageEngine::new(conn, graph));
    engine
        .create_run("run1", "p1", "journey:checkout", 1)
        .unwrap();
    let repo = root().join("repo");
    assert!(
        repo.join("compose.yaml").exists(),
        "the demo repository is missing: run scripts/fetch-fixture.sh $(cat fixtures/otel-demo/COMMIT)"
    );
    let read = |f: &str| std::fs::read_to_string(repo.join(f)).unwrap();
    let compose = [
        parse_compose(&read("compose.yaml"), "compose.yaml").unwrap(),
        parse_compose(&read("compose.full.yaml"), "compose.full.yaml").unwrap(),
    ];
    let protos = [parse_proto(&read("pb/demo.proto"), "pb/demo.proto").unwrap()];
    let m = declared(&compose, &protos, Timestamp(NOW));
    let mut sql = rusqlite::Connection::open(dir.path().join("w.db")).unwrap();
    telemetry::import::import_file(&mut sql, &root().join("traces.otlp.json")).unwrap();
    let t = telemetry::topology::derive(&sql, Timestamp(NOW)).unwrap();
    run_topology_stage(&engine, "run1", "p1", &m, &t, NOW).unwrap();
    let git = GitSource::new(&repo);
    engine
        .validate_stage("run1", Stage::Topology, &git, NOW)
        .unwrap();
    engine.approve("run1", Stage::Topology, NOW).unwrap();
    let s = scan(&repo, &compose).unwrap();
    run_code_stage(&engine, "run1", &repo, &s, NOW).unwrap();
    engine
        .validate_stage("run1", Stage::Code, &git, NOW)
        .unwrap();
    engine.approve("run1", Stage::Code, NOW).unwrap();

    // An approved journey with the checkout entry point.
    let journey = Id::new("journey:checkout").unwrap();
    let ev = Id::new("evidence:journey:checkout").unwrap();
    let env = FactEnvelope::new(
        Source::Human,
        Confidence::new(1.0).unwrap(),
        EvidenceRef::new(ev.as_str()).unwrap(),
        Stage::Journey,
        Timestamp(NOW),
    );
    let j = Journey {
        id: journey.clone(),
        name: "Checkout and payment".into(),
        kind: JourneyKind::RequestResponse,
        description: "A shopper pays for the cart.".into(),
        business_impact: "A failed checkout is a lost order.".into(),
        entry_point: "frontend POST /api/checkout".into(),
        envelope: env,
    };
    let n = NodeRecord::new(NodeKind::Journey, &journey, &j).unwrap();
    engine.graph().upsert_node(&n).unwrap();
    engine
        .graph()
        .set_status(&FactKey::Node(journey.clone()), Status::Approved)
        .unwrap();

    // The service view, run and approved with no overrides.
    run_service_view(&engine, "run1", NOW).unwrap();
    engine.approve("run1", Stage::ServiceView, NOW).unwrap();
    World {
        _dir: dir,
        engine,
        repo,
        commit: s.commit,
        journey,
    }
}

fn run_fmea(w: &World) -> pipeline::fmea::FmeaReport {
    let provider = model();
    let redactor = Redactor::standard();
    let tally = ValidityTally::default();
    let git = GitSource::new(&w.repo);
    run_fmea_stage(&FmeaRun {
        engine: &w.engine,
        run_id: "run1",
        journey: &w.journey,
        provider: provider.as_ref(),
        model: "gpt-4o-mini",
        redactor: &redactor,
        code: &git,
        commit: &w.commit,
        now: NOW,
        budget_tokens: 12_000,
        tally: &tally,
        config: FmeaConfig::default(),
    })
    .unwrap()
}

fn ranked(w: &World) -> Vec<(FailureMode, Status)> {
    let mut v: Vec<(FailureMode, Status)> = [Status::Proposed, Status::Verified, Status::Approved]
        .into_iter()
        .flat_map(|s| w.engine.graph().list_by_status(s).unwrap())
        .filter_map(|f| match f {
            StoredFact::Node(n) if n.kind == NodeKind::FailureMode => {
                Some((serde_json::from_value(n.body).unwrap(), n.status))
            }
            _ => None,
        })
        .collect();
    v.sort_by(|a, b| {
        let r = |f: &FailureMode| rpn(f.severity, f.occurrence, f.detection);
        r(&b.0).cmp(&r(&a.0)).then_with(|| a.0.id.cmp(&b.0.id))
    });
    v
}

/// How each answer-key failure mode is read, strictly: the component (a component id prefix) and
/// the catalogue modes that say what the key says. `None` means any failure mode of that component.
/// `payment-charge-error` is about the payment handler's own error, for which the extractor makes no
/// component of its own that a catalogue mode fits (compute offers only saturation and crash).
const KEY: &[(&str, &str, Option<&[&str]>)] = &[
    ("payment-charge-error", "component:payment.", None),
    (
        "payment-unreachable",
        "component:checkout.call.payment.",
        Some(&["sync_call.unavailable", "sync_call.error"]),
    ),
    (
        "payment-call-has-no-deadline",
        "component:checkout.call.payment.",
        Some(&["sync_call.timeout"]),
    ),
    (
        "charged-but-not-shipped",
        "component:checkout.call.shipping.POST__ship-order",
        Some(&["sync_call.error"]),
    ),
    (
        "cart-not-cleared",
        "component:checkout.call.cart.EmptyCart",
        Some(&["sync_call.error"]),
    ),
    (
        "confirmation-email-lost",
        "component:checkout.call.email.",
        Some(&[
            "sync_call.error",
            "sync_call.timeout",
            "sync_call.unavailable",
        ]),
    ),
    (
        "order-event-not-published",
        "component:checkout.call.kafka.",
        Some(&["queue.lost"]),
    ),
];

/// How many of the key entries have a matching failure mode in the High or Critical priority band.
fn key_hits(all: &[(FailureMode, Status)]) -> (usize, Vec<&'static str>) {
    let urgent: Vec<&FailureMode> = all
        .iter()
        .map(|(f, _)| f)
        .filter(|f| f.priority().band >= Band::High)
        .collect();
    let mut missed = vec![];
    let mut hit = 0;
    for (kid, prefix, modes) in KEY {
        let found = urgent.iter().any(|f| {
            f.component_id.as_str().starts_with(prefix)
                && modes.is_none_or(|m| f.catalogue_id.as_deref().is_some_and(|c| m.contains(&c)))
        });
        if found {
            hit += 1;
        } else {
            missed.push(*kid);
        }
    }
    (hit, missed)
}

fn key_ids_exist() {
    let key: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&std::fs::read_to_string(root().join("answer-key.yaml")).unwrap())
            .unwrap();
    let ids: Vec<String> = key["failure_modes"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_owned())
        .collect();
    for (kid, _, _) in KEY {
        assert!(
            ids.iter().any(|k| k == kid),
            "{kid} is not in the answer key"
        );
    }
}

/// For comparison, and so the claim in PROGRESS.md cannot drift: by RPN alone, with the same strict
/// matching, only 4 of the 7 are in the top ten. The priority band is what lifts the other two.
#[test]
fn by_rpn_alone_the_same_analysis_puts_only_four_of_the_seven_in_the_top_ten() {
    let w = world();
    run_fmea(&w);
    let all = ranked(&w);
    let top: Vec<&FailureMode> = all.iter().take(10).map(|(f, _)| f).collect();
    let hit = KEY
        .iter()
        .filter(|(_, prefix, modes)| {
            top.iter().any(|f| {
                f.component_id.as_str().starts_with(prefix)
                    && modes
                        .is_none_or(|m| f.catalogue_id.as_deref().is_some_and(|c| m.contains(&c)))
            })
        })
        .count();
    assert_eq!(hit, 4);
}

/// THE ACCEPTANCE CRITERION (amended twice on the owner's decisions: 6 of the 7 in-scope key failure
/// modes, then in the High or Critical priority band, which follows the severity floors of the owner's
/// own fmea-automation repository). Each key entry is matched strictly: the component and the
/// catalogue modes that say what the key says. The answers are AUTHORED, so this shows the machinery,
/// not a model; and the same ranking by RPN alone puts only 4 of the 7 in the top 10.
#[test]
fn on_the_fixture_at_least_six_of_the_seven_in_scope_key_failure_modes_are_high_or_critical() {
    let w = world();
    run_fmea(&w);
    key_ids_exist();
    let all = ranked(&w);
    eprintln!("failure modes by band:");
    for (f, _) in all
        .iter()
        .filter(|(f, _)| f.priority().band >= Band::High)
        .take(40)
    {
        eprintln!(
            "  {:8} {:4} {}",
            f.priority().band.to_string(),
            rpn(f.severity, f.occurrence, f.detection),
            f.id.as_str()
        );
    }
    let (hit, missed) = key_hits(&all);
    eprintln!("{hit} of {}; missed: {missed:?}", KEY.len());
    assert!(hit >= 6, "{hit} of {}; missed {missed:?}", KEY.len());
}

#[test]
fn on_the_fixture_every_failure_mode_cites_verified_evidence_and_scores_are_in_range() {
    let w = world();
    run_fmea(&w);
    let all = ranked(&w);
    assert!(all.len() >= 20, "{}", all.len());
    for (f, status) in &all {
        assert_eq!(
            *status,
            Status::Verified,
            "{} is not verified",
            f.id.as_str()
        );
        let ev = w
            .engine
            .graph()
            .get_node(&Id::new(f.envelope.evidence_ref.as_str()).unwrap())
            .unwrap()
            .unwrap();
        assert!(
            matches!(ev.status, Status::Verified | Status::Approved),
            "{}",
            f.id.as_str()
        );
        assert!((1..=10).contains(&f.severity.get()));
        assert!((1..=1000).contains(&rpn(f.severity, f.occurrence, f.detection)));
    }
    // The rules did their part: every synchronous call mode is at least 8 for severity.
    assert!(
        all.iter()
            .filter(|(f, _)| f.component_id.as_str().contains(".call.")
                && !f.component_id.as_str().contains("kafka"))
            .all(|(f, _)| f.severity.get() >= 8)
    );
    // Payment is the checkout path's no-deadline call: its timeout mode is occurrence >= 6 by rule.
    let t = all
        .iter()
        .find(|(f, _)| {
            f.id.as_str() == "failure_mode:checkout.call.payment.Charge.sync_call.timeout"
        })
        .map(|(f, _)| f)
        .expect("checkout -> payment timeout mode");
    assert!(t.occurrence.get() >= 6);
}

// ---- S7.2: SLIs from the approved FMEA ----

fn sli_model() -> Arc<dyn Provider> {
    if std::env::var("REGENERATE_LLM_FIXTURES").as_deref() == Ok("1") {
        Arc::new(Recording::new(Arc::new(AuthoredSli), llm_dir()))
    } else {
        Arc::new(ReplayProvider::new(llm_dir(), ProviderId::OpenAi))
    }
}

#[test]
fn on_the_fixture_a_latency_and_an_availability_sli_are_proposed_at_the_payment_call() {
    let w = world();
    run_fmea(&w);
    // A person approves the FMEA: its failure modes become `approved`, and the SLI stage may start.
    w.engine.approve("run1", Stage::Fmea, NOW).unwrap();
    let provider = sli_model();
    let redactor = Redactor::standard();
    let tally = ValidityTally::default();
    let git = GitSource::new(&w.repo);
    let report = run_sli_stage(&SliRun {
        engine: &w.engine,
        run_id: "run1",
        journey: &w.journey,
        provider: provider.as_ref(),
        model: "gpt-4o-mini",
        redactor: &redactor,
        code: &git,
        commit: &w.commit,
        now: NOW,
        budget_tokens: 12_000,
        tally: &tally,
    })
    .unwrap();
    eprintln!("{report:?}");
    assert_eq!(
        (report.boundary, report.component),
        (2, 3),
        "{:?}",
        report.rejected
    );
    assert!(report.rejected.is_empty(), "{:?}", report.rejected);

    let slis: Vec<(sre_core::Sli, Status)> = [Status::Proposed, Status::Verified, Status::Approved]
        .into_iter()
        .flat_map(|s| w.engine.graph().list_by_status(s).unwrap())
        .filter_map(|f| match f {
            StoredFact::Node(n) if n.kind == NodeKind::Sli => {
                Some((serde_json::from_value(n.body).unwrap(), n.status))
            }
            _ => None,
        })
        .collect();
    // Boundary SLIs first (R9): at most 2, then at most 3 component SLIs.
    assert_eq!(
        slis.iter()
            .filter(|(s, _)| s.scope == sre_core::SliScope::Boundary)
            .count(),
        2
    );
    assert_eq!(
        slis.iter()
            .filter(|(s, _)| s.scope == sre_core::SliScope::Component)
            .count(),
        3
    );
    // The criterion: a latency SLI and an availability SLI at the payment call.
    let at_payment = |tenet: sre_core::Tenet| {
        slis.iter().any(|(s, _)| {
            s.tenet == tenet
                && s.scope == sre_core::SliScope::Component
                && w.engine
                    .graph()
                    .neighbours(
                        &s.id,
                        graph::Direction::Outgoing,
                        Some(graph::EdgeKind::MeasuredAt),
                    )
                    .unwrap()
                    .iter()
                    .any(|n| n.node.id.as_str() == "component:checkout.call.payment.Charge")
        })
    };
    assert!(
        at_payment(sre_core::Tenet::Latency),
        "a latency SLI at the payment call"
    );
    assert!(
        at_payment(sre_core::Tenet::Availability),
        "an availability SLI at the payment call"
    );
    // Every SLI is a ratio (R6), linked to failure modes, and verified through what it cites (R2).
    for (s, status) in &slis {
        sre_core::sli_menu::validate_ratio(s).unwrap();
        sre_core::sli_menu::validate_proposal(JourneyKind::RequestResponse, s).unwrap();
        assert_eq!(*status, Status::Verified, "{}", s.id.as_str());
        let links = w
            .engine
            .graph()
            .neighbours(
                &s.id,
                graph::Direction::Outgoing,
                Some(graph::EdgeKind::Detects),
            )
            .unwrap();
        assert!(!links.is_empty(), "{} links no failure mode", s.id.as_str());
    }

    // S7.3: the instrumentation plan, worked out from the spans in the store.
    let plans = pipeline::instrumentation::plan_all(&w.engine, &redactor).unwrap();
    assert_eq!(plans.len(), 5);
    let conn = rusqlite::Connection::open(w._dir.path().join("w.db")).unwrap();
    for (id, p) in &plans {
        eprintln!(
            "{}: existing {} spans {:?} add {:?}",
            id.as_str(),
            p.existing,
            p.existing_spans,
            p.to_add.iter().map(|a| &a.name).collect::<Vec<_>>()
        );
        // Every span named as existing is in the store.
        for span in &p.existing_spans {
            let n: i64 = conn
                .query_row("SELECT COUNT(*) FROM spans WHERE name = ?1", [span], |r| {
                    r.get(0)
                })
                .unwrap();
            assert!(n > 0, "{span} is claimed to exist");
        }
    }
    for want in [
        "sli:component.checkout.call.payment.Charge.availability",
        "sli:component.checkout.call.payment.Charge.latency",
    ] {
        let (_, p) = plans
            .iter()
            .find(|(id, _)| id.as_str() == want)
            .unwrap_or_else(|| panic!("no plan for {want}"));
        assert!(p.existing, "{want}: {p:?}");
        assert_eq!(p.existing_spans, ["oteldemo.PaymentService/Charge"]);
        assert!(p.to_add.is_empty());
    }
}
