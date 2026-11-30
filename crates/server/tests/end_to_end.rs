//! S12.1: one automated run of the whole journey on the golden fixture, in replay mode, from an empty
//! project: journey → topology → code → service view → FMEA → SLI → baseline → SLO → dashboard, with
//! scripted approvals by a named person at every gate.
//!
//! Everything the API can do is done over HTTP, through the same router the browser uses. Three steps
//! have no HTTP operation yet, so the test calls the library functions the server would call: importing
//! the recorded traces (`telemetry::import`), the topology stage (`run_topology_stage`) and the code
//! stage (`run_code_stage`). Each is then approved over HTTP, like every other stage.
//!
//! Model answers are replayed from `fixtures/llm/` and never fetched live. They are AUTHORED, not
//! captured (`pipeline/tests/support/authored.rs`): to rewrite them after a prompt change, run
//! `REGENERATE_LLM_FIXTURES=1 cargo test -p server --test end_to_end`. The SLO stage's optional wording
//! is not recorded, because its prompt carries the simulation's measured numbers, which change from
//! run to run; without it the options and figures are the same (S9.2).
//!
//! Needs the demo repository: `scripts/fetch-fixture.sh $(cat fixtures/otel-demo/COMMIT)`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::{EdgeKind, NodeKind, StoredFact};
use http_body_util::BodyExt;
use ingest::manifest::{declared, parse_compose, parse_proto};
use ingest::repo::scan;
use llm::config::{ProviderId, ProviderKeys};
use llm::meter::Metered;
use llm::price::PriceTable;
use llm::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};
use llm::replay::{DEFAULT_DIR, Recording, ReplayProvider};
use pipeline::code_stage::run_code_stage;
use pipeline::reconcile::run_topology_stage;
use pipeline::stage::StageEngine;
use pipeline::validator::GitSource;
use rusqlite::Connection;
use serde_json::{Value, json};
use server::models::{Models, ModelsError, StageModel};
use server::workspace::{FsWorkspace, Workspace};
use sre_core::budget::{Counts, budget_remaining, compliance};
use sre_core::redact::Redactor;
use sre_core::{Stage, Status, Target, Timestamp};
use tower::ServiceExt;

#[path = "../../pipeline/tests/support/authored.rs"]
mod authored;
use authored::{AuthoredModel, AuthoredSli};

const PAYMENT_CALL: &str = "component:checkout.call.payment.Charge";
const APPROVER: &str = "Alex Rivera";
/// A provider key the server is configured with. It does not look like any built-in secret pattern, so
/// only the configured-key redaction can remove it (invariant 5). It is planted in the journey
/// description and an approval comment, both of which reach the model, the browser or the stores.
const SECRET: &str = "e2eplantedKEY7Q4xZ9mW2pL8vR";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn fixture() -> PathBuf {
    repo_root().join("fixtures/otel-demo")
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap())
}

// ---- the model ---------------------------------------------------------------------------

/// The authored answers, chosen by the stage's skill. Used only to write recordings.
struct Authored;

impl Provider for Authored {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let system = request.system.as_str();
        if system.contains("<!-- skill:journey -->") {
            // The same answer S1.1 recorded for this prompt, so recording again changes nothing.
            let a = json!({
                "journey": {"name": "Shopper checkout", "kind": "request_response",
                            "description": "A shopper pays for the cart.",
                            "business_impact": "Lost orders.", "entry_point": "POST /api/checkout"},
                "steps": [
                    {"position": 1, "name": "Review cart", "description": "The shopper sees the items and the total."},
                    {"position": 2, "name": "Place order", "description": "The shopper submits the order."},
                    {"position": 3, "name": "Payment", "description": "The card is charged."},
                    {"position": 4, "name": "Confirmation", "description": "The shopper sees and is emailed a confirmation."}
                ]
            });
            return Ok(ChatResponse {
                content: Redactor::standard().redact_text(&a.to_string()),
                usage: Usage {
                    input_tokens: 400,
                    output_tokens: 150,
                },
            });
        }
        if system.contains("<!-- skill:fmea -->") {
            return AuthoredModel.chat(request);
        }
        if system.contains("<!-- skill:sli -->") {
            return AuthoredSli.chat(request);
        }
        // The SLO wording is not recorded (see the module note): failing here records nothing.
        Err(ProviderError::BadResponse(
            "no authored answer for this stage".into(),
        ))
    }
}

fn provider() -> Arc<dyn Provider> {
    let dir = repo_root().join(DEFAULT_DIR);
    if std::env::var("REGENERATE_LLM_FIXTURES").as_deref() == Ok("1") {
        Arc::new(Recording::new(Arc::new(Authored), dir))
    } else {
        Arc::new(ReplayProvider::new(dir, ProviderId::OpenAi))
    }
}

/// Keeps every request sent to the model, so the test can check what left the workbench.
struct Seen {
    inner: Arc<dyn Provider>,
    requests: Mutex<Vec<String>>,
}

impl Provider for Seen {
    fn id(&self) -> ProviderId {
        self.inner.id()
    }
    fn supports_json_schema(&self) -> bool {
        self.inner.supports_json_schema()
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.requests.lock().unwrap().push(format!(
            "{}\n{}",
            request.system.as_str(),
            request.user.as_str()
        ));
        self.inner.chat(request)
    }
}

/// The replayed model, metered per stage and run with the bundled prices, as the server's own
/// `StoredModels` does (R14). (`FixedModels` is unmetered, so it would hide a missing meter.)
struct ReplayModels {
    provider: Arc<dyn Provider>,
    prices: PriceTable,
    redactor: Redactor,
}

impl Models for ReplayModels {
    fn for_stage(
        &self,
        engine: &Arc<StageEngine>,
        run_id: &str,
        stage: Stage,
    ) -> Result<StageModel, ModelsError> {
        Ok(StageModel {
            provider: Arc::new(Metered::new(
                self.provider.clone(),
                self.prices.clone(),
                engine.clone(),
                run_id,
                stage,
            )),
            model: "gpt-4o-mini".into(),
        })
    }
    fn redactor(&self) -> Redactor {
        self.redactor.clone()
    }
}

// ---- HTTP --------------------------------------------------------------------------------

/// The router, plus every response body the "browser" received.
struct Client {
    app: Router,
    bodies: Mutex<Vec<String>>,
}

impl Client {
    async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri);
        let body = match body {
            Some(b) => {
                req = req.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let res = self
            .app
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        self.bodies.lock().unwrap().push(text.clone());
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn ok(&self, method: &str, uri: &str, body: Option<Value>) -> Value {
        let (s, v) = self.call(method, uri, body).await;
        assert!(s.is_success(), "{method} {uri}: {s} {v}");
        v
    }

    /// The scripted approval: a named person approves the stage at its gate.
    async fn approve(&self, project: &str, stage: &str) {
        let v = self
            .ok(
                "POST",
                &format!("/api/projects/{project}/stages/{stage}/approve"),
                Some(json!({"approver_name": APPROVER, "approver_role": "sre",
                            "comment": format!("Reviewed in the end-to-end test. {SECRET}")})),
            )
            .await;
        assert_eq!(v["status"], "approved", "{stage}: {v}");
    }

    async fn start(&self, project: &str, stage: &str) {
        let v = self
            .ok(
                "POST",
                &format!("/api/projects/{project}/stages/{stage}/start"),
                None,
            )
            .await;
        assert_eq!(v["status"], "awaiting_approval", "{stage}: {v}");
    }
}

fn enc(id: &str) -> String {
    id.replace(':', "%3A")
}

// ---- the run -----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_whole_journey_runs_end_to_end_in_replay_mode() {
    let started = Instant::now();
    let repo = fixture().join("repo");
    assert!(
        repo.join("compose.yaml").exists(),
        "the demo repository is missing: run scripts/fetch-fixture.sh $(cat fixtures/otel-demo/COMMIT)"
    );

    // An empty workspace with no project in it.
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    let keys = ProviderKeys::from_env(|name| (name == "OPENAI_API_KEY").then(|| SECRET.to_owned()));
    assert_ne!(
        Redactor::standard().redact(SECRET),
        keys.redactor().redact(SECRET)
    );
    let seen = Arc::new(Seen {
        inner: provider(),
        requests: Mutex::new(vec![]),
    });
    ws.set_models(Arc::new(ReplayModels {
        provider: seen.clone(),
        prices: PriceTable::bundled().unwrap(),
        redactor: keys.redactor(),
    }))
    .unwrap();
    let client = Client {
        app: server::build_app(&keys, ws.clone()),
        bodies: Mutex::new(vec![]),
    };
    let list = client.ok("GET", "/api/projects", None).await;
    assert_eq!(list["projects"], json!([]), "the workspace starts empty");

    // 1. Journey: a new project, described by a person, steps proposed by the model, approved.
    let p = client
        .ok("POST", "/api/projects", Some(json!({"name": "Checkout"})))
        .await;
    let project = p["id"].as_str().unwrap().to_owned();
    ws.set_repo(&project, repo.clone()).unwrap();
    let journey = client
        .ok(
            "PUT",
            &format!("/api/projects/{project}/journey"),
            Some(
                json!({"name": "Checkout and payment", "kind": "request_response",
                        "description": format!("shopper pays for the cart at checkout (test key {SECRET})"),
                        "business_impact": "A failed checkout is a lost order.",
                        "entry_point": "frontend POST /api/checkout"}),
            ),
        )
        .await;
    assert!(
        journey["steps"].as_array().is_some_and(|s| s.len() >= 3),
        "{journey}"
    );
    client.approve(&project, "journey").await;

    // 2. Topology: the recorded traces and the demo's manifests, reconciled, validated, approved.
    let (gate, run) = ws.project_gate(&project).unwrap();
    let engine = gate.engine();
    let git = GitSource::new(&repo);
    let read = |f: &str| std::fs::read_to_string(repo.join(f)).unwrap();
    let compose = [
        parse_compose(&read("compose.yaml"), "compose.yaml").unwrap(),
        parse_compose(&read("compose.full.yaml"), "compose.full.yaml").unwrap(),
    ];
    let protos = [parse_proto(&read("pb/demo.proto"), "pb/demo.proto").unwrap()];
    let now = now_ms();
    let manifests = declared(&compose, &protos, Timestamp(now));
    let mut sql = Connection::open(ws.db_path()).unwrap();
    telemetry::import::import_file(&mut sql, &fixture().join("traces.otlp.json")).unwrap();
    let derived = telemetry::topology::derive(&sql, Timestamp(now)).unwrap();
    run_topology_stage(engine, &run, &project, &manifests, &derived, now).unwrap();
    engine
        .validate_stage(&run, Stage::Topology, &git, now)
        .unwrap();
    checked_evidence(ws.as_ref(), &project, "topology");
    client.approve(&project, "topology").await;

    // 3. Code: the demo's code at the pinned commit, extracted, validated, approved.
    let scanned = scan(&repo, &compose).unwrap();
    run_code_stage(engine, &run, &repo, &scanned, now).unwrap();
    engine.validate_stage(&run, Stage::Code, &git, now).unwrap();
    checked_evidence(ws.as_ref(), &project, "code");

    // Invariant 2 needs a fact that is NOT readable: a person rejects one extracted rule on a critical
    // checkout call. Its sibling rule on the same component is kept, to show rules do reach prompts.
    let rules = facts(ws.as_ref(), &project, NodeKind::Rule);
    let (rejected_rule, kept_rule) = rules
        .iter()
        .filter(|r| r.status != Status::Rejected)
        .filter(|r| {
            let c = r.body["component_id"].as_str().unwrap_or_default();
            c.starts_with("component:checkout.call.")
                && !["payment", "shipping", "cart", "email", "kafka"]
                    .iter()
                    .any(|k| c.contains(k))
        })
        .find_map(|r| {
            let sibling = rules
                .iter()
                .find(|o| o.id != r.id && o.body["component_id"] == r.body["component_id"])?;
            Some((r, sibling))
        })
        .expect("a checkout call with two rules");
    let rejected_statement = rejected_rule.body["statement"].as_str().unwrap().to_owned();
    let kept_statement = kept_rule.body["statement"].as_str().unwrap().to_owned();
    let rejected_id = rejected_rule.id.clone();
    let out = client
        .ok(
            "POST",
            &format!("/api/projects/{project}/rules/{}/reject", enc(&rejected_id)),
            Some(json!({"editor_name": APPROVER,
                        "reason": format!("Not what the code does. {SECRET}")})),
        )
        .await;
    assert_eq!(out["body"]["envelope"]["status"], "rejected", "{out}");
    client.approve(&project, "code").await;

    // 4. Service view, 5. FMEA, 6. SLI: each started and approved over HTTP.
    client.start(&project, "service_view").await;
    client.approve(&project, "service_view").await;
    let fmea_before = facts(ws.as_ref(), &project, NodeKind::FailureMode).len();
    assert_eq!(fmea_before, 0);
    let prompts_before_fmea = seen.requests.lock().unwrap().len();
    client.start(&project, "fmea").await;
    checked_evidence(ws.as_ref(), &project, "fmea");

    // Invariant 8: a person rejects the FMEA and runs it again; nothing is duplicated.
    let first = snapshot(ws.as_ref(), &project);
    let v = client
        .ok(
            "POST",
            &format!("/api/projects/{project}/stages/fmea/reject"),
            Some(json!({"approver_name": APPROVER, "approver_role": "sre",
                        "comment": "Run it again."})),
        )
        .await;
    assert_eq!(v["status"], "pending", "{v}");
    client.start(&project, "fmea").await;
    let second = snapshot(ws.as_ref(), &project);
    assert_eq!(
        first, second,
        "invariant 8: re-running the FMEA changed the facts"
    );
    assert!(
        first
            .0
            .iter()
            .filter(|i| i.starts_with("failure_mode:"))
            .count()
            >= 10,
        "invariant 8 is checked on a real FMEA"
    );
    client.approve(&project, "fmea").await;
    client.start(&project, "sli").await;
    checked_evidence(ws.as_ref(), &project, "sli");
    client.approve(&project, "sli").await;

    // Invariant 2: the rejected rule never reached a later prompt; its kept sibling did.
    {
        let later = &seen.requests.lock().unwrap()[prompts_before_fmea..];
        assert!(!later.is_empty());
        assert!(
            later.iter().any(|r| r.contains(&kept_statement)),
            "the kept rule should be in an FMEA prompt: {kept_statement}"
        );
        for r in later {
            assert!(
                !r.contains(&rejected_statement) && !r.contains(&rejected_id),
                "invariant 2: the rejected rule {rejected_id} reached a prompt"
            );
        }
    }

    // Payment is critical.
    let view = client
        .ok(
            "GET",
            &format!("/api/projects/{project}/service-view"),
            None,
        )
        .await;
    let payment = find_service(&view, "service:payment");
    assert_eq!(payment["label"], "critical", "{payment}");

    // At least one latency and one availability SLI, approved, measured at the payment call.
    let slis = client
        .ok("GET", &format!("/api/projects/{project}/slis"), None)
        .await;
    let at_payment = |tenet: &str| -> Option<Value> {
        slis["slis"].as_array().unwrap().iter().find_map(|s| {
            let at = s["measured_at"].as_str().unwrap_or_default();
            (at == PAYMENT_CALL && s["sli"]["tenet"] == tenet).then(|| s.clone())
        })
    };
    let latency =
        at_payment("latency").unwrap_or_else(|| panic!("no latency SLI at payment: {slis}"));
    let availability = at_payment("availability")
        .unwrap_or_else(|| panic!("no availability SLI at payment: {slis}"));
    assert_eq!(
        availability["sli"]["envelope"]["status"], "approved",
        "{availability}"
    );
    assert_eq!(
        latency["sli"]["envelope"]["status"], "approved",
        "{latency}"
    );
    let sli_id = latency["sli"]["id"].as_str().unwrap().to_owned();

    // 7. Baseline: a short simulation shaped from the stored spans, on loopback only.
    let sims = format!("/api/projects/{project}/simulations");
    let sim = client
        .ok(
            "POST",
            &sims,
            Some(json!({"sli_id": sli_id, "arrival_rate_per_second": 20, "duration_seconds": 3})),
        )
        .await;
    let sim_id = sim["id"].as_str().unwrap().to_owned();
    let sim = loop {
        let v = client.ok("GET", &format!("{sims}/{sim_id}"), None).await;
        if v["status"] != "running" {
            break v;
        }
        assert!(
            started.elapsed() < Duration::from_secs(240),
            "simulation hung"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(sim["status"], "done", "{sim}");
    assert_eq!(sim["origin"], "synthetic", "{sim}");

    // 8. SLO: the options from core, one chosen, agreed by a named approver.
    let options = client
        .ok(
            "GET",
            &format!(
                "/api/projects/{project}/slis/{}/slo-options?simulation_id={sim_id}",
                enc(&sli_id)
            ),
            None,
        )
        .await;
    let target = options["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["label"] == "balanced")
        .or_else(|| options["options"].as_array().unwrap().first())
        .map(|o| o["target"].clone())
        .unwrap_or_else(|| panic!("no SLO options: {options}"));
    let slo = client
        .ok(
            "POST",
            &format!("/api/projects/{project}/slos"),
            Some(json!({"sli_id": sli_id, "target": target,
                        "approvals": [{"name": APPROVER, "role": "sre"}]})),
        )
        .await;
    let slo_id = slo["slo"]["id"].as_str().unwrap().to_owned();
    assert_eq!(slo["window_days"], 30, "{slo}");
    assert_eq!(slo["approvals"][0]["name"], APPROVER, "{slo}");

    // 9. Dashboard: budget values for the agreed SLO.
    let dash = client
        .ok("GET", &format!("/api/projects/{project}/dashboard"), None)
        .await;
    let status = dash["slo_status"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["slo_id"] == slo_id.as_str())
        .unwrap_or_else(|| panic!("no status for the SLO: {dash}"))
        .clone();
    assert!(status["budget_remaining_ratio"].is_number(), "{status}");
    assert!(status["budget_remaining_events"].is_number(), "{status}");
    assert!(status["compliance"].is_number(), "{status}");
    assert_ne!(status["state"], "no_data", "{status}");
    // R8: the figures come from a simulation and say so.
    assert_eq!(dash["contains_synthetic_data"], true, "{dash}");
    // The figures are observed when imported telemetry for the SLI falls in the 30-day window (the
    // fixture's recorded traces, while they are recent), else synthetic from the simulation; never
    // both added together. Which one is checked against the stored buckets below.
    assert!(
        status["origin"] == "observed" || status["origin"] == "synthetic",
        "{status}"
    );
    assert_eq!(options["origin"], "synthetic", "{options}");
    assert!(
        dash["markers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["sli_id"] == sli_id.as_str() && m["slo_id"] == slo_id.as_str()),
        "{dash}"
    );

    // S13.4: the shared service map, on the real fixture, against the facts it summarises.
    let map = client
        .ok("GET", &format!("/api/projects/{project}/service-map"), None)
        .await;
    valid_schema("ServiceMap", &map);
    assert_eq!(map["lens"], "journey");
    let node = |m: &Value, id: &str| -> Value {
        m["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id} not on the map: {m}"))
    };
    let pay = node(&map, "service:payment");
    assert_eq!(pay["criticality"]["label"], "critical", "{pay}");
    // Requests, error rate and p95 equal what the stored spans say (server and consumer spans).
    let mut durations: Vec<i64> = {
        let mut st = sql
            .prepare("SELECT end_unix_nano - start_unix_nano FROM spans WHERE service = 'payment' AND kind IN ('server', 'consumer')")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let errors: i64 = sql
        .query_row(
            "SELECT COUNT(*) FROM spans WHERE service = 'payment' AND kind IN ('server', 'consumer') AND status_code = 'error'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(errors > 0, "the fixture has failed payments");
    durations.sort_unstable();
    let n = durations.len();
    assert_eq!(pay["requests"].as_u64().unwrap(), n as u64, "{pay}");
    assert_eq!(
        pay["error_rate"].as_f64().unwrap(),
        errors as f64 / n as f64,
        "{pay}"
    );
    let p95 = durations[(n * 95).div_ceil(100) - 1] as f64 / 1_000_000.0;
    assert_eq!(pay["p95_ms"].as_f64().unwrap(), p95, "{pay}");
    // Failure-mode badges equal core's bands over the approved failure modes, by service.
    let checkout = node(&map, "service:checkout");
    let banded = |svc: &str, band: sre_core::priority::Band| -> u64 {
        all_facts(ws.as_ref(), &project)
            .iter()
            .filter(|f| f.kind == NodeKind::FailureMode && f.status == Status::Approved)
            .filter_map(|f| serde_json::from_value::<sre_core::FailureMode>(f.body.clone()).ok())
            .filter(|fm| {
                all_facts(ws.as_ref(), &project)
                    .iter()
                    .any(|c| c.id == fm.component_id.as_str() && c.body["service_id"] == svc)
            })
            .filter(|fm| fm.priority().band == band)
            .count() as u64
    };
    assert_eq!(
        checkout["failure_modes"]["critical"].as_u64().unwrap(),
        banded("service:checkout", sre_core::priority::Band::Critical)
    );
    assert_eq!(
        checkout["failure_modes"]["high"].as_u64().unwrap(),
        banded("service:checkout", sre_core::priority::Band::High)
    );
    assert!(
        checkout["failure_modes"]["critical"].as_u64().unwrap()
            + checkout["failure_modes"]["high"].as_u64().unwrap()
            > 0
    );
    // Every approved SLI here is measured at a checkout component.
    let approved_slis = all_facts(ws.as_ref(), &project)
        .iter()
        .filter(|f| f.kind == NodeKind::Sli && f.status == Status::Approved)
        .count() as u64;
    assert_eq!(
        checkout["sli_points"].as_u64().unwrap(),
        approved_slis,
        "{checkout}"
    );
    let call = map["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "CALLS|service:checkout|service:payment")
        .unwrap_or_else(|| panic!("no checkout -> payment call: {map}"))
        .clone();
    assert_eq!(call["mode"], "sync");
    let everything = client
        .ok(
            "GET",
            &format!("/api/projects/{project}/service-map?lens=all"),
            None,
        )
        .await;
    valid_schema("ServiceMap", &everything);
    assert!(
        everything["nodes"].as_array().unwrap().len() >= map["nodes"].as_array().unwrap().len()
    );
    assert!(
        everything["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["on_journey"] == false)
    );
    let (s, _) = client
        .call(
            "GET",
            &format!("/api/projects/{project}/service-map?lens=nope"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // ---- DESIGN.md 12.1: every invariant holds after the run ----
    // (Invariant 1 was also checked at each stage's validation, invariant 2 on the prompts and
    // invariant 8 by re-running the FMEA, above.)
    let all = all_facts(ws.as_ref(), &project);

    // 1. Every fact a model or a parser produced, now approved, cites checked evidence.
    let derived: Vec<&Fact> = all
        .iter()
        .filter(|f| f.kind != NodeKind::Evidence && f.source != "human")
        .collect();
    assert!(derived.len() > 50, "{} derived facts", derived.len());
    for f in &derived {
        if matches!(f.status, Status::Verified | Status::Approved) {
            evidence_is_checked(&all, f);
        }
    }

    // 2. Every link between facts joins two facts that exist and are readable.
    let readable: BTreeSet<&str> = all
        .iter()
        .filter(|f| matches!(f.status, Status::Verified | Status::Approved))
        .map(|f| f.id.as_str())
        .collect();
    let links = all_edges(ws.as_ref(), &project);
    assert!(!links.is_empty());
    for (kind, from, to, status) in &links {
        if matches!(status, Status::Verified | Status::Approved) {
            for end in [from, to] {
                assert!(
                    readable.contains(end.as_str()),
                    "invariant 2: a readable {kind:?} link reaches {end}, which is not readable"
                );
            }
        }
    }

    // 3. Every SLO has an approved SLI and at least one named approver.
    let slos = client
        .ok("GET", &format!("/api/projects/{project}/slos"), None)
        .await;
    assert!(!slos["slos"].as_array().unwrap().is_empty());
    for s in slos["slos"].as_array().unwrap() {
        let sli = all
            .iter()
            .find(|f| f.id == s["sli_id"].as_str().unwrap())
            .unwrap();
        assert_eq!(sli.status, Status::Approved, "invariant 3: {s}");
        assert!(
            s["approvals"].as_array().is_some_and(|a| a
                .iter()
                .any(|x| x["name"].as_str().is_some_and(|n| !n.trim().is_empty()))),
            "invariant 3: {s}"
        );
    }

    // 4 and 7. The dashboard's figures are core's arithmetic over the stored 1-minute buckets, and the
    // trail leads from the SLI to its SLO and failure modes.
    let source = if status["origin"] == "observed" {
        "telemetry".to_owned()
    } else {
        sim_id.clone()
    };
    // The 30-day window, with a little slack for the time the run takes.
    let window_start = now_ms() / 1000 - 30 * 86_400 - 120;
    let (good, valid): (i64, i64) = sql
        .query_row(
            "SELECT COALESCE(SUM(good),0), COALESCE(SUM(valid),0) FROM sli_buckets \
             WHERE sli_id = ?1 AND source = ?2 AND bucket_start >= ?3",
            rusqlite::params![&sli_id, &source, window_start],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(
        valid > 0,
        "invariant 7: no stored events behind the dashboard"
    );
    let window = Counts {
        good: u64::try_from(good).unwrap(),
        valid: u64::try_from(valid).unwrap(),
    };
    let t = Target::new(status["target"].as_f64().unwrap()).unwrap();
    assert_eq!(
        status["compliance"],
        json!(compliance(window).unwrap()),
        "invariant 4"
    );
    assert_eq!(
        status["budget_remaining_ratio"],
        json!(budget_remaining(t, window).unwrap()),
        "invariant 4"
    );
    let trail = client
        .ok(
            "GET",
            &format!(
                "/api/projects/{project}/slis/{}/evidence-trail",
                enc(&sli_id)
            ),
            None,
        )
        .await;
    let trail_text = trail.to_string();
    assert!(
        trail_text.contains(&slo_id)
            && trail_text.contains("failure_mode:checkout.call.payment.Charge"),
        "invariant 7: {trail}"
    );

    // 5. No secret reaches a model, the browser or a log. The configured key was typed into the
    //    journey description and every approval comment; it must not appear in any model request,
    //    any response, or the stored model-call and audit logs. (The router itself writes no log
    //    lines; `main`'s logger is covered by the S0.8 tests.)
    {
        let requests = seen.requests.lock().unwrap();
        assert!(!requests.is_empty());
        assert!(
            requests
                .iter()
                .any(|r| r.contains("shopper pays for the cart")),
            "the journey description reached the model"
        );
        for text in requests.iter().chain(client.bodies.lock().unwrap().iter()) {
            assert!(
                !text.contains(SECRET),
                "invariant 5: the key left the workbench"
            );
        }
    }
    let every_table: Vec<String> = {
        let mut st = sql
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    for table in ["llm_calls", "audit_log", "approvals"] {
        assert!(every_table.iter().any(|t| t == table), "{table}");
    }
    // Spans are the imported fixture telemetry (40 MiB) and hold no typed text, so they are skipped.
    for table in every_table.iter().filter(|t| t.as_str() != "spans") {
        let mut st = sql.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let n = st.column_count();
        let rows: Vec<String> = st
            .query_map([], |r| {
                Ok((0..n)
                    .map(|i| {
                        r.get::<_, rusqlite::types::Value>(i)
                            .map(|v| format!("{v:?}"))
                            .unwrap_or_default()
                    })
                    .collect::<Vec<_>>()
                    .join("|"))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        if ["llm_calls", "audit_log", "approvals"].contains(&table.as_str()) {
            assert!(!rows.is_empty(), "{table} is empty");
        }
        for row in rows {
            assert!(
                !row.contains(SECRET),
                "invariant 5: the key is in {table}: {row}"
            );
        }
    }

    for f in &all {
        assert!(
            !f.body.to_string().contains(SECRET),
            "invariant 5: the key is in the graph fact {}",
            f.id
        );
    }

    // 6. The load generator sent traffic only to the built-in loopback stub, and a target off the
    //    allowlist is refused before anything is sent or stored.
    let config: Value = serde_json::from_str(
        &sql.query_row(
            "SELECT config_json FROM simulations WHERE id = ?1",
            [&sim_id],
            |r| r.get::<_, String>(0),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(config["target_host"].is_null(), "invariant 6: {config}");
    let count = |sql: &Connection| -> i64 {
        sql.query_row("SELECT COUNT(*) FROM simulations", [], |r| r.get(0))
            .unwrap()
    };
    let before = count(&sql);
    let (s, v) = client
        .call(
            "POST",
            &sims,
            Some(
                json!({"sli_id": sli_id, "arrival_rate_per_second": 1, "duration_seconds": 1,
                        "target": "http://example.com/charge"}),
            ),
        )
        .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("target_not_allowed")),
        "invariant 6: {v}"
    );
    assert_eq!(
        count(&sql),
        before,
        "invariant 6: a refused simulation was stored"
    );

    // 8. No duplicates in the end state either: one failure mode per component and catalogue mode.
    let fm: Vec<&Fact> = all
        .iter()
        .filter(|f| f.kind == NodeKind::FailureMode)
        .collect();
    let pairs: BTreeSet<(String, String)> = fm
        .iter()
        .map(|f| {
            (
                f.body["component_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                f.body["catalogue_id"]
                    .as_str()
                    .unwrap_or(f.id.as_str())
                    .to_owned(),
            )
        })
        .collect();
    assert_eq!(
        pairs.len(),
        fm.len(),
        "invariant 8: a failure mode is duplicated"
    );
    assert!(fm.len() >= 10, "{} failure modes", fm.len());

    // 9. One home each: facts in the graph store and nowhere in SQLite; runs, approvals, telemetry
    //    and model calls in SQLite.
    for (table, at_least) in [
        ("stage_runs", 6),
        ("approvals", 6),
        ("spans", 1),
        ("sli_buckets", 1),
        ("llm_calls", 3),
    ] {
        let n: i64 = sql
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert!(n >= at_least, "invariant 9: {table} has {n} rows");
    }
    let tables: Vec<String> = {
        let mut st = sql
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    for t in &tables {
        assert!(
            !["node", "edge", "fact", "failure_mode"]
                .iter()
                .any(|k| t.to_lowercase().contains(k)),
            "invariant 9: SQLite has a fact table {t}"
        );
    }
    let approvers: Vec<String> = {
        let mut st = sql
            .prepare("SELECT DISTINCT approver_name FROM approvals")
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(approvers, [APPROVER]);

    // Under five minutes.
    assert!(
        started.elapsed() < Duration::from_secs(300),
        "took {:?}",
        started.elapsed()
    );
}

// ---- reading the graph -------------------------------------------------------------------

struct Fact {
    id: String,
    kind: NodeKind,
    status: Status,
    source: String,
    evidence: Option<String>,
    body: Value,
}

/// Invariant 1 for one fact: it cites an evidence node that is itself verified or approved.
fn evidence_is_checked(all: &[Fact], f: &Fact) {
    let ev = f
        .evidence
        .as_deref()
        .unwrap_or_else(|| panic!("invariant 1: {} is {:?} with no evidence", f.id, f.status));
    let node = all.iter().find(|e| e.id == ev);
    assert!(
        node.is_some_and(|e| matches!(e.status, Status::Verified | Status::Approved)),
        "invariant 1: {} is {:?} but its evidence {ev} is {:?}",
        f.id,
        f.status,
        node.map(|e| e.status)
    );
}

/// Invariant 1 at a validation point, before the stage is approved: some facts are now `verified`,
/// and each of them cites checked evidence.
fn checked_evidence(ws: &FsWorkspace, project: &str, stage: &str) {
    let all = all_facts(ws, project);
    let verified: Vec<&Fact> = all
        .iter()
        .filter(|f| f.status == Status::Verified && f.kind != NodeKind::Evidence)
        .collect();
    assert!(
        !verified.is_empty(),
        "invariant 1: nothing was verified by the {stage} stage"
    );
    for f in verified {
        evidence_is_checked(&all, f);
    }
}

/// Every node id and edge of the project, for comparing before and after a re-run.
fn snapshot(ws: &FsWorkspace, project: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let nodes = all_facts(ws, project).into_iter().map(|f| f.id).collect();
    let edges = all_edges(ws, project)
        .into_iter()
        .map(|(k, f, t, _)| format!("{k:?}|{f}|{t}"))
        .collect();
    (nodes, edges)
}

fn all_facts(ws: &FsWorkspace, project: &str) -> Vec<Fact> {
    let g = ws.project_graph(project).unwrap();
    [
        Status::Proposed,
        Status::Verified,
        Status::Approved,
        Status::Rejected,
    ]
    .into_iter()
    .flat_map(|s| g.list_by_status(s).unwrap())
    .filter_map(|f| match f {
        StoredFact::Node(n) => Some(Fact {
            id: n.id.as_str().to_owned(),
            kind: n.kind,
            status: n.status,
            source: n.body["envelope"]["source"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            evidence: n.body["envelope"]["evidence_ref"]
                .as_str()
                .map(str::to_owned),
            body: n.body,
        }),
        StoredFact::Edge(_) => None,
    })
    .collect()
}

fn facts(ws: &FsWorkspace, project: &str, kind: NodeKind) -> Vec<Fact> {
    all_facts(ws, project)
        .into_iter()
        .filter(|f| f.kind == kind)
        .collect()
}

fn all_edges(ws: &FsWorkspace, project: &str) -> Vec<(EdgeKind, String, String, Status)> {
    let g = ws.project_graph(project).unwrap();
    [
        Status::Proposed,
        Status::Verified,
        Status::Approved,
        Status::Rejected,
    ]
    .into_iter()
    .flat_map(|s| g.list_by_status(s).unwrap())
    .filter_map(|f| match f {
        StoredFact::Edge(e) => Some((
            e.kind,
            e.from.as_str().to_owned(),
            e.to.as_str().to_owned(),
            e.status,
        )),
        StoredFact::Node(_) => None,
    })
    .collect()
}

fn find_service<'a>(view: &'a Value, id: &str) -> &'a Value {
    fn walk<'a>(v: &'a Value, id: &str) -> Option<&'a Value> {
        match v {
            Value::Object(m) => {
                if m.get("service")
                    .and_then(|s| s.get("id"))
                    .and_then(Value::as_str)
                    == Some(id)
                {
                    return Some(v);
                }
                m.values().find_map(|x| walk(x, id))
            }
            Value::Array(a) => a.iter().find_map(|x| walk(x, id)),
            _ => None,
        }
    }
    walk(view, id).unwrap_or_else(|| panic!("{id} not in the service view: {view}"))
}

fn valid_schema(name: &str, v: &Value) {
    let doc: Value = serde_yaml_ng::from_str(
        &std::fs::read_to_string(repo_root().join("api/openapi.yaml")).unwrap(),
    )
    .unwrap();
    let wrapped =
        json!({"$ref": format!("#/components/schemas/{name}"), "components": doc["components"]});
    let validator = jsonschema::validator_for(&wrapped).unwrap();
    let errors: Vec<String> = validator.iter_errors(v).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "{errors:?}");
}
