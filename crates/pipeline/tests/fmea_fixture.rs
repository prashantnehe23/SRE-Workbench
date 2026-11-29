//! S6.2 on the golden fixture: the OpenTelemetry demo's checkout journey, through the topology,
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
use llm::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};
use llm::replay::{DEFAULT_DIR, Recording, ReplayProvider};
use llm::structured::ValidityTally;
use pipeline::code_stage::run_code_stage;
use pipeline::fmea::{FmeaConfig, FmeaRun, run_fmea_stage};
use pipeline::reconcile::run_topology_stage;
use pipeline::service_view::run_stage as run_service_view;
use pipeline::stage::{StageEngine, StageStatus};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use pipeline::validator::GitSource;
use serde_json::{Value, json};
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

// ---- the authored model ------------------------------------------------------------------

struct AuthoredModel;

impl Provider for AuthoredModel {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let user = request.user.as_str();
        let line = |prefix: &str| {
            user.lines()
                .find_map(|l| l.strip_prefix(prefix))
                .unwrap_or("")
                .trim()
                .to_owned()
        };
        let cid = line("component: ");
        let behaviour: String = user
            .split("extracted behaviour:\n")
            .nth(1)
            .and_then(|r| r.split("seen in traces").next())
            .unwrap_or("")
            .to_owned();
        let evidence: Vec<String> = user
            .split("evidence ids you may cite:\n")
            .nth(1)
            .unwrap_or("")
            .lines()
            .filter_map(|l| l.strip_prefix("- "))
            .take(3)
            .map(str::to_owned)
            .collect();
        let swallowed = behaviour.contains("is ignored")
            || behaviour.contains("only logged")
            || behaviour.contains("carries on");
        let no_timeout = user.contains("timeout_ms=none found");
        // What an analyst who has read the code treats as the costliest failures: taking the
        // customer's money, and what is done after it has been taken.
        let money = cid.contains("payment") || cid.contains("ship-order");
        let mut out: Vec<Value> = vec![];
        let mut add = |cat: &str,
                       name: &str,
                       cause: &str,
                       effect: &str,
                       s: u8,
                       o: u8,
                       d: u8,
                       why: &str| {
            out.push(json!({
                "component": cid, "catalogue_id": cat, "name": name, "cause": cause, "effect": effect,
                "tenet": "availability", "severity": s, "occurrence": o, "detection": d,
                "rationale": why, "evidence": evidence
            }));
        };
        let s = if money { 10 } else { 8 };
        match line("kind: ").as_str() {
            "synchronous_call" => {
                let d_err = if swallowed { 8 } else { 3 };
                add(
                    "sync_call.error",
                    "The call returns an error",
                    "The service called fails the request.",
                    if swallowed {
                        "The failure is not shown to the shopper and nothing acts on it."
                    } else {
                        "The order fails and the shopper sees an error."
                    },
                    s,
                    5,
                    d_err,
                    if swallowed {
                        "The code swallows the error, so nobody is told."
                    } else {
                        "The error is returned up to the shopper."
                    },
                );
                add(
                    "sync_call.unavailable",
                    "The service cannot be reached",
                    "The callee is down or unreachable.",
                    "The call fails at once.",
                    s,
                    3,
                    d_err,
                    "Same handling as an error from the call.",
                );
                if no_timeout {
                    add(
                        "sync_call.timeout",
                        "A slow service is waited for without limit",
                        "The callee is slow and nothing limits the wait.",
                        "The shopper's request is held open for as long as the callee takes.",
                        s,
                        6,
                        5,
                        "No deadline on the call.",
                    );
                }
            }
            "queue" => {
                add(
                    "queue.lost",
                    "The placed order is not published",
                    "Publishing to the queue fails.",
                    "The order succeeds but accounting and fraud detection never see it.",
                    7,
                    4,
                    if swallowed { 8 } else { 4 },
                    "The failure is only logged.",
                );
            }
            _ => {
                add(
                    "compute.crash",
                    "The handler crashes",
                    "An unhandled error stops the handler.",
                    "Requests to it fail until it restarts.",
                    8,
                    3,
                    3,
                    "A crash is visible in the traces.",
                );
            }
        }
        let content = json!({ "failure_modes": out }).to_string();
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&content),
            usage: Usage {
                input_tokens: 1200,
                output_tokens: 300,
            },
        })
    }
}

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

/// How I read each answer-key failure mode (S6.2 criterion, as amended: at least 6 of the 7 entries
/// about a critical component with extracted code facts). It matches if a failure mode of the same
/// component, in the availability or latency family, is among the ten highest by RPN. The component
/// is the key's `component` field read as a component id prefix. `payment-charge-error` is about the
/// payment handler's own error, which the extractor has no component for to score high.
const KEY: &[(&str, &str)] = &[
    ("payment-charge-error", "component:payment."),
    ("payment-unreachable", "component:checkout.call.payment."),
    (
        "payment-call-has-no-deadline",
        "component:checkout.call.payment.",
    ),
    (
        "charged-but-not-shipped",
        "component:checkout.call.shipping.POST__ship-order",
    ),
    ("cart-not-cleared", "component:checkout.call.cart.EmptyCart"),
    ("confirmation-email-lost", "component:checkout.call.email."),
    (
        "order-event-not-published",
        "component:checkout.call.kafka.",
    ),
];

#[test]
fn on_the_fixture_at_least_six_of_the_seven_in_scope_key_failure_modes_are_in_the_top_ten() {
    let w = world();
    let report = run_fmea(&w);
    assert_eq!(
        w.engine.status("run1", Stage::Fmea).unwrap().status,
        StageStatus::AwaitingApproval
    );
    assert!(report.components >= 10, "{report:?}");
    let all = ranked(&w);
    let top: Vec<&FailureMode> = all.iter().take(10).map(|(f, _)| f).collect();
    eprintln!("top 10 by RPN:");
    for f in &top {
        eprintln!(
            "  {:4} {} ({})",
            rpn(f.severity, f.occurrence, f.detection),
            f.id.as_str(),
            f.name
        );
    }
    // The answer key says which entries these are; the table above says where they live.
    let key: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&std::fs::read_to_string(root().join("answer-key.yaml")).unwrap())
            .unwrap();
    let key_ids: Vec<String> = key["failure_modes"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_owned())
        .collect();
    let mut hit = 0;
    for (kid, prefix) in KEY {
        assert!(
            key_ids.iter().any(|k| k == kid),
            "{kid} is not in the answer key"
        );
        let found = top.iter().any(|f| {
            f.component_id.as_str().starts_with(prefix)
                && matches!(
                    f.tenet,
                    sre_core::Tenet::Availability
                        | sre_core::Tenet::Latency
                        | sre_core::Tenet::Durability
                )
        });
        eprintln!(
            "  {kid}: {}",
            if found {
                "in the top 10"
            } else {
                "NOT in the top 10"
            }
        );
        hit += usize::from(found);
    }
    assert!(hit >= 6, "{hit} of {} in the top 10", KEY.len());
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
