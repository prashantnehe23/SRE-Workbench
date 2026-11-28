//! S4.3: business-rule enrichment.
//!
//! The model's answers for the fixture are *authored*, not captured from a live model: the
//! `AuthoredModel` below writes them, and `REGENERATE_LLM_FIXTURES=1` records them into
//! `fixtures/llm/`. Normal runs only replay, so no test calls a model (see fixtures/llm/README.md).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;

use graph::{EdgeKind, EdgeRecord, FactKey, NodeKind, NodeRecord, StoredFact};
use ingest::manifest::{declared, parse_compose, parse_proto};
use ingest::repo::scan;
use llm::config::ProviderId;
use llm::meter::Metered;
use llm::price::PriceTable;
use llm::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};
use llm::replay::{DEFAULT_DIR, Recording, ReplayProvider};
use pipeline::enrich::{CodeStageReport, run_code_stage_with_enrichment};
use pipeline::reconcile::run_topology_stage;
use pipeline::stage::{StageEngine, StageStatus};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use serde_json::{Value, json};
use sre_core::redact::Redactor;
use sre_core::{
    Confidence, Evidence, EvidenceRef, FactEnvelope, Has, Id, Journey, JourneyKind, Rule, Source,
    Stage, Status, Step, Timestamp, Traverses,
};
use tempfile::TempDir;

const NOW: i64 = 1_800_000_000;
const MODEL: &str = "gpt-4o-mini";

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}
fn llm_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(DEFAULT_DIR)
}
fn id(s: &str) -> Id {
    Id::new(s).unwrap()
}
fn env_for(stage: Stage) -> FactEnvelope {
    FactEnvelope::new(
        Source::Manifest,
        Confidence::new(1.0).unwrap(),
        EvidenceRef::new("compose.yaml:1").unwrap(),
        stage,
        Timestamp(NOW),
    )
}

struct World {
    dir: TempDir,
    engine: Arc<StageEngine>,
    repo: PathBuf,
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

    let root = fixtures().join("otel-demo");
    let repo = root.join("repo");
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
    telemetry::import::import_file(&mut sql, &root.join("traces.otlp.json")).unwrap();
    let t = telemetry::topology::derive(&sql, Timestamp(NOW)).unwrap();
    run_topology_stage(&engine, "run1", "p1", &m, &t, NOW).unwrap();
    engine.approve("run1", Stage::Topology, NOW).unwrap();

    // An approved journey that traverses the services of the answer key.
    let g = engine.graph();
    let put = |n: NodeRecord| {
        g.upsert_node(&n).unwrap();
        g.set_status(&FactKey::Node(n.id.clone()), Status::Approved)
            .unwrap();
    };
    let link = |kind: EdgeKind, from: &Id, to: &Id| {
        let e = match kind {
            EdgeKind::Has => EdgeRecord::new(
                kind,
                from,
                to,
                &Has {
                    from: from.clone(),
                    to: to.clone(),
                    envelope: env_for(Stage::Journey),
                },
            ),
            _ => EdgeRecord::new(
                kind,
                from,
                to,
                &Traverses {
                    from: from.clone(),
                    to: to.clone(),
                    envelope: env_for(Stage::Journey),
                },
            ),
        }
        .unwrap();
        g.upsert_edge(&e).unwrap();
        g.set_status(&FactKey::Edge(e.key()), Status::Approved)
            .unwrap();
    };
    let j = Journey {
        id: id("journey:checkout"),
        name: "checkout".into(),
        kind: JourneyKind::RequestResponse,
        description: "d".into(),
        business_impact: "b".into(),
        entry_point: "frontend".into(),
        envelope: env_for(Stage::Journey),
    };
    put(NodeRecord::new(NodeKind::Journey, &j.id, &j).unwrap());
    let s = Step {
        id: id("step:checkout"),
        journey_id: j.id.clone(),
        position: 1,
        name: "checkout".into(),
        description: "d".into(),
        envelope: env_for(Stage::Journey),
    };
    put(NodeRecord::new(NodeKind::Step, &s.id, &s).unwrap());
    link(EdgeKind::Has, &j.id, &s.id);
    for name in [
        "frontend",
        "checkout",
        "cart",
        "currency",
        "product-catalog",
        "shipping",
        "quote",
        "email",
        "payment",
        "accounting",
        "fraud-detection",
    ] {
        let sid = id(&format!("service:{name}"));
        assert!(
            g.get_node(&sid).unwrap().is_some(),
            "service {name} is not in the graph"
        );
        link(EdgeKind::Traverses, &s.id, &sid);
    }
    World {
        dir,
        engine,
        repo,
        journey: j.id,
    }
}

// -- The authored model ---------------------------------------------------------------------

/// A symbol that occurs on lines `a..=b` of `file` as the prompt showed them: the first
/// identifier of five or more characters that is not plain syntax, preferring one that is about
/// the failure handling.
fn symbol_on(user: &str, file: &str, a: u32, b: u32) -> Option<String> {
    let mut in_file = false;
    let mut words: Vec<String> = vec![];
    for line in user.lines() {
        if let Some(head) = line.strip_prefix("--- ") {
            in_file = head.starts_with(&format!("{file} lines "));
            continue;
        }
        if !in_file {
            continue;
        }
        let Some((n, text)) = line.split_once(": ") else {
            continue;
        };
        let Ok(n) = n.parse::<u32>() else { continue };
        if n < a || n > b {
            continue;
        }
        words.extend(
            text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .filter(|w| w.len() >= 5 && !matches!(*w, "return" | "func" | "range" | "const"))
                .map(str::to_owned),
        );
    }
    let about = |w: &&String| {
        let l = w.to_lowercase();
        l.contains("timeout") || l.contains("retry") || l.contains("err")
    };
    words.iter().find(about).or_else(|| words.first()).cloned()
}

/// Writes the answers recorded under `fixtures/llm/`. It reads the prompt, so each answer is
/// about the component asked about and cites lines the prompt showed.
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
        let cid = user
            .split("component: component:")
            .nth(1)
            .and_then(|r| r.lines().next())
            .map(|r| format!("component:{}", r.trim()))
            .unwrap_or_default();
        let mut findings: Vec<Value> = vec![];
        let mut first_cite: Option<(String, u32, u32)> = None;
        for line in user.lines() {
            let Some(rest) = line.strip_prefix("- [") else {
                continue;
            };
            let Some((kind, rest)) = rest.split_once("] ") else {
                continue;
            };
            let Some((statement, cited)) = rest.rsplit_once(" (cited ") else {
                continue;
            };
            let cited = cited.trim_end_matches(')');
            let Some((file, range)) = cited.rsplit_once(':') else {
                continue;
            };
            let Some((a, b)) = range.split_once('-') else {
                continue;
            };
            let (Ok(a), Ok(b)) = (a.parse::<u32>(), b.parse::<u32>()) else {
                continue;
            };
            if findings.len() >= 3 {
                break;
            }
            first_cite.get_or_insert((file.to_owned(), a, b));
            let kind = match kind {
                "timeout" | "retry" | "fallback" => kind,
                _ => "business_rule",
            };
            let symbol = symbol_on(user, file, a, b);
            findings.push(json!({
                "component": cid,
                "kind": kind,
                "summary": format!("The code handles this call as follows: {statement}"),
                "on_failure": if kind == "timeout" { "propagates" } else { "unknown" },
                "confidence": 0.8,
                "file": file,
                "line_start": a,
                "line_end": b,
                "symbol": symbol,
            }));
        }
        // One answer cites shown lines but names a symbol that is not on them: the validator must
        // leave it unverified, and it must stay visible.
        if let (true, Some((file, a, b))) =
            (cid.contains("payment") && cid.contains("call"), first_cite)
        {
            findings.push(json!({
                "component": cid,
                "kind": "fallback",
                "summary": "If payment fails the order is placed anyway and charged later.",
                "on_failure": "degrades",
                "confidence": 0.6,
                "file": file,
                "line_start": a,
                "line_end": b,
                "symbol": "ghostSymbolNotInTheCode",
            }));
        }
        let content = json!({ "findings": findings }).to_string();
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&content),
            usage: Usage {
                input_tokens: 900,
                output_tokens: 250,
            },
        })
    }
}

/// Replays `fixtures/llm/`; with `REGENERATE_LLM_FIXTURES=1` the authored model writes it first.
fn model() -> Arc<dyn Provider> {
    if std::env::var("REGENERATE_LLM_FIXTURES").as_deref() == Ok("1") {
        Arc::new(Recording::new(Arc::new(AuthoredModel), llm_dir()))
    } else {
        Arc::new(ReplayProvider::new(llm_dir(), ProviderId::OpenAi))
    }
}

fn run_with(
    w: &World,
    provider: &dyn Provider,
) -> Result<CodeStageReport, pipeline::enrich::EnrichError> {
    run_with_secrets(w, provider, vec![])
}

fn run_with_secrets(
    w: &World,
    provider: &dyn Provider,
    extra: Vec<ingest::repo::SecretLocation>,
) -> Result<CodeStageReport, pipeline::enrich::EnrichError> {
    let read = |f: &str| std::fs::read_to_string(w.repo.join(f)).unwrap();
    let compose = [
        parse_compose(&read("compose.yaml"), "compose.yaml").unwrap(),
        parse_compose(&read("compose.full.yaml"), "compose.full.yaml").unwrap(),
    ];
    let mut s = scan(&w.repo, &compose).unwrap();
    s.secrets.extend(extra);
    run_code_stage_with_enrichment(
        &w.engine,
        "run1",
        &w.repo,
        &s,
        &w.journey,
        provider,
        MODEL,
        &Redactor::standard(),
        12_000,
        NOW,
    )
}

fn metered(w: &World, inner: Arc<dyn Provider>) -> Metered {
    Metered::new(
        inner,
        PriceTable::bundled().unwrap(),
        w.engine.clone(),
        "run1",
        Stage::Code,
    )
    .with_clock(|| 1_800_000_000_000)
}

fn rule_nodes(w: &World) -> Vec<NodeRecord> {
    [
        Status::Proposed,
        Status::Verified,
        Status::Approved,
        Status::Rejected,
    ]
    .into_iter()
    .flat_map(|s| w.engine.graph().list_by_status(s).unwrap())
    .filter_map(|f| match f {
        StoredFact::Node(n) if n.kind == NodeKind::Rule => Some(n),
        _ => None,
    })
    .collect()
}

fn llm_rules(w: &World) -> Vec<(NodeRecord, Rule)> {
    rule_nodes(w)
        .into_iter()
        .filter(|n| n.id.as_str().starts_with("rule:llm:"))
        .map(|n| {
            let r: Rule = serde_json::from_value(n.body.clone()).unwrap();
            (n, r)
        })
        .collect()
}

// -- Tests ----------------------------------------------------------------------------------

#[test]
fn evidence_coverage_on_the_fixture_is_at_least_ninety_percent() {
    let w = world();
    let p = metered(&w, model());
    let r = run_with(&w, &p).unwrap();
    assert!(
        r.enrichment.components > 0 && r.enrichment.proposed > 0,
        "{:?}",
        r.enrichment
    );
    let ratio = r.coverage.ratio().unwrap();
    assert!(ratio >= 0.9, "coverage {ratio}: {:?}", r.coverage);
    // The all-facts ratio includes the extractor's facts; the model's own rules are held to the
    // same bar, counted on their own.
    assert!(r.coverage.llm_total >= 20, "{:?}", r.coverage);
    let llm = r.coverage.llm_ratio().unwrap();
    assert!(llm >= 0.9, "model-only coverage {llm}: {:?}", r.coverage);
    assert!(r.enrichment.failed.is_empty(), "{:?}", r.enrichment.failed);
    let status = w.engine.status("run1", Stage::Code).unwrap().status;
    assert_eq!(status, StageStatus::AwaitingApproval);
}

#[test]
fn every_model_rule_is_llm_sourced_cites_code_and_is_checked_by_the_validator() {
    let w = world();
    let p = metered(&w, model());
    run_with(&w, &p).unwrap();
    let rules = llm_rules(&w);
    assert!(!rules.is_empty());
    for (n, r) in &rules {
        assert_eq!(r.envelope.source, Source::Llm, "{:?}", n.id);
        assert_eq!(r.envelope.stage, Stage::Code);
        assert!(r.envelope.commit.is_some(), "{:?}", n.id);
        let ev = w
            .engine
            .graph()
            .get_node(&id(r.envelope.evidence_ref.as_str()))
            .unwrap()
            .unwrap();
        let ev: Evidence = serde_json::from_value(ev.body).unwrap();
        assert!(matches!(ev.locator, sre_core::EvidenceLocator::Code { .. }));
        // Only the validator sets verified (R2): the status is whatever it decided, never proposed
        // by accident of a bypass; unverified ones are asserted separately below.
        assert!(
            matches!(n.status, Status::Verified | Status::Proposed),
            "{:?}",
            n.status
        );
    }
}

#[test]
fn a_fabricated_citation_is_shown_as_unverified_not_hidden() {
    let w = world();
    let p = metered(&w, model());
    let r = run_with(&w, &p).unwrap();
    let ghost: Vec<_> = llm_rules(&w)
        .into_iter()
        .filter(|(_, r)| r.statement.contains("charged later"))
        .collect();
    assert_eq!(
        ghost.len(),
        1,
        "the fabricated rule must still be in the graph"
    );
    assert_eq!(ghost[0].0.status, Status::Proposed);
    let key = format!("node {}", ghost[0].0.id.as_str());
    assert!(
        r.unverified.iter().any(|(fact, _)| *fact == key),
        "{:?}",
        r.unverified
    );
    // Only the fabricated rule (its node, evidence and edge) is unverified; every other model
    // rule held up.
    let rid = ghost[0].0.id.as_str();
    assert!(
        r.unverified.iter().all(|(fact, _)| fact.contains(rid)),
        "{:?}",
        r.unverified
    );
    let reason = &r.unverified.iter().find(|(f, _)| *f == key).unwrap().1;
    assert!(reason.contains("ghostSymbolNotInTheCode"), "{reason}");
}

#[test]
fn the_calls_are_metered_and_none_is_live() {
    let w = world();
    let p = metered(&w, model());
    let r = run_with(&w, &p).unwrap();
    let sql = rusqlite::Connection::open(w.dir.path().join("w.db")).unwrap();
    let rows: i64 = sql
        .query_row(
            "SELECT count(*) FROM llm_calls WHERE run_id='run1' AND stage='code'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows as usize, r.enrichment.components);
    // The provider under the meter is the replay provider, which cannot reach a network.
}

#[test]
fn an_unusable_answer_fails_the_stage_and_leaves_nothing_live_and_never_goes_live() {
    let w = world();
    let empty = TempDir::new().unwrap();
    let replay = ReplayProvider::new(empty.path(), ProviderId::OpenAi);
    let err = run_with(&w, &replay).unwrap_err();
    assert!(
        matches!(err, pipeline::enrich::EnrichError::InvalidOutput(_)),
        "{err}"
    );
    let state = w.engine.status("run1", Stage::Code).unwrap();
    assert_eq!(state.status, StageStatus::Failed);
    assert!(
        state
            .failure_reason
            .unwrap()
            .starts_with("enrichment_failed")
    );
    assert!(code_facts(&w).iter().all(|(_, s)| *s == Status::Rejected));
    assert!(llm_rules(&w).is_empty());
}

/// `(id, status)` of every fact the code stage wrote.
fn code_facts(w: &World) -> Vec<(String, Status)> {
    let mut out = vec![];
    for st in [
        Status::Proposed,
        Status::Verified,
        Status::Approved,
        Status::Rejected,
    ] {
        for f in w.engine.graph().list_by_status(st).unwrap() {
            let (id, body) = match f {
                StoredFact::Node(n) => (n.id.as_str().to_owned(), n.body),
                StoredFact::Edge(e) => (format!("{:?}", e.key()), e.body),
            };
            if body["envelope"]["stage"] == "code" {
                out.push((id, st));
            }
        }
    }
    out
}

/// Always answers the same thing, whatever it is asked.
struct Fixed(String);
impl Provider for Fixed {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&self.0),
            usage: Usage {
                input_tokens: 10,
                output_tokens: 10,
            },
        })
    }
}

#[test]
fn a_finding_about_another_component_is_rejected_not_written() {
    let w = world();
    let about_someone_else = json!({"findings": [{
        "component": "component:somewhere.else",
        "kind": "timeout",
        "summary": "x",
        "on_failure": "unknown",
        "confidence": 0.5,
        "file": "src/a.go",
        "line_start": 1,
        "line_end": 2,
        "symbol": null
    }]})
    .to_string();
    let r = run_with(&w, &Fixed(about_someone_else)).unwrap();
    assert_eq!(r.enrichment.proposed, 0);
    assert_eq!(r.enrichment.rejected.len(), r.enrichment.components);
    assert!(llm_rules(&w).is_empty());
}

#[test]
fn a_real_cost_cap_fails_the_stage_with_cost_cap_leaves_nothing_live_and_resumes_after_raising_it()
{
    let w = world();
    // A cap so low that the first answer spends it.
    let sql = rusqlite::Connection::open(w.dir.path().join("w.db")).unwrap();
    sql.execute(
        "UPDATE runs SET cost_cap_usd = 0.0001 WHERE id = 'run1'",
        [],
    )
    .unwrap();
    let p = metered(&w, model());
    let err = run_with(&w, &p).unwrap_err();
    assert!(
        matches!(err, pipeline::enrich::EnrichError::CostCap),
        "{err}"
    );
    let state = w.engine.status("run1", Stage::Code).unwrap();
    assert_eq!(state.status, StageStatus::Failed);
    assert_eq!(state.failure_reason.as_deref(), Some("cost_cap"));
    let facts = code_facts(&w);
    assert!(!facts.is_empty());
    assert!(
        facts.iter().all(|(_, st)| *st == Status::Rejected),
        "{facts:?}"
    );
    assert!(w.engine.spent("run1").unwrap() > 0.0);
    // Lifting the cap lets the same stage run again to the end.
    w.engine.raise_cost_cap("run1", 50.0, "pat", NOW).unwrap();
    let p = metered(&w, model());
    let r = run_with(&w, &p).unwrap();
    assert!(r.coverage.llm_ratio().unwrap() >= 0.9);
    assert_eq!(
        w.engine.status("run1", Stage::Code).unwrap().status,
        StageStatus::AwaitingApproval
    );
}

/// Answers like the authored model but records what it was asked.
struct Spy(std::sync::Mutex<Vec<String>>);
impl Provider for Spy {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.0
            .lock()
            .unwrap()
            .push(request.user.as_str().to_owned());
        AuthoredModel.chat(request)
    }
}

/// Cites a file that was never shown, with a symbol that is really in it.
struct Outside;
impl Provider for Outside {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let cid = request
            .user
            .as_str()
            .split("component: component:")
            .nth(1)
            .and_then(|r| r.lines().next())
            .map(|r| format!("component:{}", r.trim()))
            .unwrap_or_default();
        let content = json!({"findings": [{
            "component": cid, "kind": "fallback",
            "summary": "Payment falls back to cash.", "on_failure": "degrades",
            "confidence": 0.9, "file": "src/shipping/main.go",
            "line_start": 1, "line_end": 3, "symbol": "package"
        }]})
        .to_string();
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&content),
            usage: Usage {
                input_tokens: 10,
                output_tokens: 10,
            },
        })
    }
}

#[test]
fn a_citation_outside_the_code_that_was_shown_is_rejected_not_written() {
    let w = world();
    let r = run_with(&w, &Outside).unwrap();
    assert_eq!(r.enrichment.proposed, 0);
    assert_eq!(r.enrichment.rejected.len(), r.enrichment.components);
    assert!(
        r.enrichment.rejected[0]
            .reason
            .contains("not within the code shown")
    );
    assert!(llm_rules(&w).is_empty());
}

#[test]
fn lines_the_scan_flagged_as_secrets_are_withheld_from_the_prompt() {
    // First run: find a cited line with enough text to recognise.
    let first = Spy(Default::default());
    let w = world();
    run_with(&w, &first).unwrap();
    let asked = first.0.lock().unwrap().clone();
    let mut target: Option<(String, u32, String)> = None;
    'o: for user in &asked {
        let mut file = String::new();
        for line in user.lines() {
            if let Some(h) = line.strip_prefix("--- ") {
                file = h.split(" lines ").next().unwrap_or("").to_owned();
            } else if let Some((Ok(n), text)) =
                line.split_once(": ").map(|(n, t)| (n.parse::<u32>(), t))
                && text.trim().len() >= 25
                && !file.is_empty()
            {
                target = Some((file.clone(), n, line.to_owned()));
                break 'o;
            }
        }
    }
    let (file, n, rendered) = target.expect("a cited line to withhold");
    assert!(asked.iter().any(|u| u.contains(&rendered)));

    // Second run, with that line flagged.
    let second = Spy(Default::default());
    let w2 = world();
    run_with_secrets(
        &w2,
        &second,
        vec![ingest::repo::SecretLocation {
            file,
            line: n as usize,
            end_line: n as usize,
            kind: "token",
        }],
    )
    .unwrap();
    let asked = second.0.lock().unwrap().clone();
    assert!(
        asked.iter().all(|u| !u.contains(&rendered)),
        "a flagged line reached a prompt"
    );
    assert!(asked.iter().any(|u| u.contains("line withheld")));
}

#[test]
fn the_prompt_carries_the_code_in_delimited_data() {
    let w = world();
    let replay = Arc::new(ReplayProvider::new(llm_dir(), ProviderId::OpenAi));
    run_with(&w, replay.as_ref()).unwrap();
    let seen = replay.requests();
    assert!(!seen.is_empty());
    for q in &seen {
        let u = q.user.as_str();
        assert!(
            u.contains("code_excerpt") && u.contains("component:"),
            "{u}"
        );
        assert!(!u.contains("sk-"));
    }
}

// -- The gates on what the model says -----------------------------------------------------------

type Make = Box<dyn Fn(&str, &str, u32, u32) -> Vec<Value> + Send + Sync>;

/// Answers each component with findings built from the first code range its prompt showed. Records
/// that range per component.
struct Gen {
    make: Make,
    seen: std::sync::Mutex<std::collections::BTreeMap<String, (String, u32, u32)>>,
}

impl Gen {
    fn new(make: Make) -> Self {
        Self {
            make,
            seen: Default::default(),
        }
    }
}

impl Provider for Gen {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let user = request.user.as_str();
        let cid = user
            .split("component: component:")
            .nth(1)
            .and_then(|r| r.lines().next())
            .map(|r| format!("component:{}", r.trim()))
            .unwrap_or_default();
        let header = user.lines().find_map(|l| {
            let h = l.strip_prefix("--- ")?.strip_suffix(" ---")?;
            let (file, range) = h.split_once(" lines ")?;
            let (a, b) = range.split_once('-')?;
            Some((
                file.to_owned(),
                a.parse::<u32>().ok()?,
                b.parse::<u32>().ok()?,
            ))
        });
        let findings = match header {
            Some((file, a, b)) => {
                self.seen
                    .lock()
                    .unwrap()
                    .insert(cid.clone(), (file.clone(), a, b));
                (self.make)(&cid, &file, a, b)
            }
            None => vec![],
        };
        let content = json!({ "findings": findings }).to_string();
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&content),
            usage: Usage {
                input_tokens: 10,
                output_tokens: 10,
            },
        })
    }
}

fn finding(cid: &str, file: &str, a: u32, b: u32, summary: &str) -> Value {
    json!({
        "component": cid, "kind": "retry", "summary": summary, "on_failure": "unknown",
        "confidence": 0.7, "file": file, "line_start": a, "line_end": b, "symbol": "package"
    })
}

/// Run only the model's part, on a world whose extraction has been written and validated.
fn propose_with(
    w: &World,
    provider: &dyn Provider,
    secret_lines: &[(String, u32, u32)],
    max_excerpt_lines: usize,
) -> (graph::Batch, pipeline::enrich::EnrichReport) {
    let read = |f: &str| std::fs::read_to_string(w.repo.join(f)).unwrap();
    let compose = [
        parse_compose(&read("compose.yaml"), "compose.yaml").unwrap(),
        parse_compose(&read("compose.full.yaml"), "compose.full.yaml").unwrap(),
    ];
    let s = scan(&w.repo, &compose).unwrap();
    let git = pipeline::validator::GitSource::new(&w.repo);
    let tally = llm::structured::ValidityTally::default();
    pipeline::enrich::propose(&pipeline::enrich::EnrichConfig {
        engine: &w.engine,
        journey: &w.journey,
        provider,
        model: MODEL,
        redactor: &Redactor::standard(),
        code: &git,
        commit: &s.commit,
        now: NOW,
        budget_tokens: 12_000,
        tally: &tally,
        secret_lines,
        max_excerpt_lines,
    })
    .unwrap()
}

fn rule_texts(b: &graph::Batch) -> Vec<Rule> {
    b.nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Rule)
        .map(|n| serde_json::from_value(n.body.clone()).unwrap())
        .collect()
}

#[test]
fn what_the_model_says_is_gated_deduplicated_and_capped() {
    let w = world();
    // The extraction is written and validated first, as the real stage does.
    run_with(&w, &Fixed(json!({"findings": []}).to_string())).unwrap();

    // Learn what each component is shown.
    let probe = Gen::new(Box::new(|_, _, _, _| vec![]));
    propose_with(&w, &probe, &[], 160);
    let shown = probe.seen.lock().unwrap().clone();
    let n = shown.len();
    assert!(n >= 5, "{n} components were shown code");

    // The same finding twice: one written, one rejected, per component.
    let g = Gen::new(Box::new(|c, f, a, b| {
        vec![finding(c, f, a, b, "x"), finding(c, f, a, b, "x")]
    }));
    let (batch, r) = propose_with(&w, &g, &[], 160);
    assert_eq!((r.proposed, r.rejected.len()), (n, n), "{:?}", r.rejected);
    assert!(r.rejected.iter().all(|x| x.reason.contains("twice")));
    // Every id is unique, though all components cite alike.
    let ids: std::collections::BTreeSet<_> =
        rule_texts(&batch).iter().map(|x| x.id.clone()).collect();
    assert_eq!(ids.len(), n);

    // Findings that differ only in summary are different findings.
    let g = Gen::new(Box::new(|c, f, a, b| {
        vec![finding(c, f, a, b, "one"), finding(c, f, a, b, "two")]
    }));
    let (_, r) = propose_with(&w, &g, &[], 160);
    assert_eq!((r.proposed, r.rejected.len()), (2 * n, 0));

    // Only the first 20 of a flood are taken; the rest are listed as rejected.
    let g = Gen::new(Box::new(|c, f, a, b| {
        (0..21)
            .map(|i| finding(c, f, a, b, &format!("finding {i}")))
            .collect()
    }));
    let (_, r) = propose_with(&w, &g, &[], 160);
    assert_eq!((r.proposed, r.rejected.len()), (20 * n, n));

    // A very long summary is cut.
    let g = Gen::new(Box::new(|c, f, a, b| {
        vec![finding(c, f, a, b, &"long ".repeat(1000))]
    }));
    let (batch, r) = propose_with(&w, &g, &[], 160);
    assert_eq!(r.proposed, n);
    assert!(
        rule_texts(&batch)
            .iter()
            .all(|x| x.statement.chars().count() < 500)
    );

    // An end before the start is refused.
    let g = Gen::new(Box::new(|c, f, a, b| {
        vec![finding(c, f, b, a, "backwards")]
    }));
    let (_, r) = propose_with(&w, &g, &[], 160);
    assert_eq!((r.proposed, r.rejected.len()), (0, n));

    // A citation on a line that was withheld as a secret is refused: the model never saw it.
    let flagged: Vec<(String, u32, u32)> = shown
        .values()
        .map(|(f, a, _)| (f.clone(), *a, *a))
        .collect();
    let by = shown.clone();
    let g = Gen::new(Box::new(move |c, _, _, _| {
        by.get(c)
            .map(|(f, a, _)| vec![finding(c, f, *a, *a, "secret line")])
            .unwrap_or_default()
    }));
    let (_, r) = propose_with(&w, &g, &flagged, 160);
    assert_eq!(r.proposed, 0, "{:?}", r.rejected);
    assert!(!r.rejected.is_empty());

    // Lines past the size limit were not shown, so they cannot be cited.
    let by = shown.clone();
    let g = Gen::new(Box::new(move |c, _, _, _| {
        by.get(c)
            .map(|(f, a, b)| vec![finding(c, f, *a, *b, "whole range")])
            .unwrap_or_default()
    }));
    let (_, r) = propose_with(&w, &g, &[], 4);
    assert!(
        r.rejected.iter().any(|x| x.reason.contains("not within")),
        "{:?}",
        r.rejected
    );
}

#[test]
fn an_answer_that_breaks_the_schema_even_after_the_repair_fails_the_stage() {
    let w = world();
    let err = run_with(&w, &Fixed("this is not json".into())).unwrap_err();
    assert!(
        matches!(err, pipeline::enrich::EnrichError::InvalidOutput(_)),
        "{err}"
    );
    let state = w.engine.status("run1", Stage::Code).unwrap();
    assert_eq!(state.status, StageStatus::Failed);
    assert!(code_facts(&w).iter().all(|(_, s)| *s == Status::Rejected));
}
