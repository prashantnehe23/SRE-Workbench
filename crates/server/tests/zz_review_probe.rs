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
use llm::config::ProviderId;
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
        Redactor::standard()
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
                            "comment": "Reviewed in the end-to-end test."})),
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
    let seen = Arc::new(Seen {
        inner: provider(),
        requests: Mutex::new(vec![]),
    });
    ws.set_models(Arc::new(ReplayModels {
        provider: seen.clone(),
        prices: PriceTable::bundled().unwrap(),
    }))
    .unwrap();
    let client = Client {
        app: server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone()),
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
                        "description": "shopper pays for the cart at checkout",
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
    client.approve(&project, "topology").await;

    // 3. Code: the demo's code at the pinned commit, extracted, validated, approved.
    let scanned = scan(&repo, &compose).unwrap();
    run_code_stage(engine, &run, &repo, &scanned, now).unwrap();
    engine.validate_stage(&run, Stage::Code, &git, now).unwrap();
    client.approve(&project, "code").await;

    // 4. Service view, 5. FMEA, 6. SLI: each started and approved over HTTP.
    client.start(&project, "service_view").await;
    client.approve(&project, "service_view").await;
    let fmea_before = facts(ws.as_ref(), &project, NodeKind::FailureMode).len();
    client.start(&project, "fmea").await;
    client.approve(&project, "fmea").await;
    client.start(&project, "sli").await;
    client.approve(&project, "sli").await;
    assert_eq!(fmea_before, 0);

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
    assert!(
        at_payment("availability").is_some(),
        "no availability SLI at payment: {slis}"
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
    assert!(
        dash["markers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["sli_id"] == sli_id.as_str() && m["slo_id"] == slo_id.as_str()),
        "{dash}"
    );

    // ---- DESIGN.md 12.1: every invariant holds after the run ----
    let all = all_facts(ws.as_ref(), &project);
    {
        use std::collections::BTreeMap;
        let mut c: BTreeMap<String, usize> = BTreeMap::new();
        for f in &all { *c.entry(format!("{:?}/{:?}", f.kind, f.status)).or_default() += 1; }
        eprintln!("PROBE facts {c:?}");
        let g = ws.project_graph(&project).unwrap();
        let mut e: BTreeMap<String, usize> = BTreeMap::new();
        for st in [Status::Proposed, Status::Verified, Status::Approved, Status::Rejected] {
            for f in g.list_by_status(st).unwrap() { if let StoredFact::Edge(x) = f { *e.entry(format!("{:?}/{:?}", x.kind, st)).or_default() += 1; } } }
        eprintln!("PROBE edges {e:?}");
        let cfg: String = sql.query_row("SELECT config_json FROM simulations", [], |r| r.get(0)).unwrap();
        eprintln!("PROBE config {cfg}");
        let n: i64 = sql.query_row("SELECT COUNT(*) FROM llm_calls", [], |r| r.get(0)).unwrap();
        let o: Vec<String> = { let mut st = sql.prepare("SELECT stage || ':' || outcome FROM llm_calls").unwrap(); st.query_map([], |r| r.get(0)).unwrap().collect::<Result<_,_>>().unwrap() };
        eprintln!("PROBE llm_calls {n} {o:?}");
        eprintln!("PROBE dash {dash}");
    }

    // 1. Nothing is verified without evidence the validator checked: every verified fact cites an
    //    evidence node that is itself verified or approved.
    for f in all
        .iter()
        .filter(|f| f.status == Status::Verified && f.kind != NodeKind::Evidence)
    {
        let ev = f
            .evidence
            .as_deref()
            .unwrap_or_else(|| panic!("invariant 1: {} is verified with no evidence", f.id));
        let node = all.iter().find(|e| e.id == ev);
        assert!(
            node.is_some_and(|e| matches!(e.status, Status::Verified | Status::Approved)),
            "invariant 1: {} is verified but its evidence {ev} is {:?}",
            f.id,
            node.map(|e| e.status)
        );
    }

    // 2. No downstream fact rests on a proposed or rejected one: every FMEA, SLI and SLO fact's
    //    links point at verified or approved facts.
    for (kind, from_stage) in [
        (EdgeKind::MeasuredAt, "sli"),
        (EdgeKind::Detects, "sli"),
        (EdgeKind::Targets, "slo"),
        (EdgeKind::SupportedBy, "fmea"),
    ] {
        for e in edges(ws.as_ref(), &project, kind) {
            for end in [&e.0, &e.1] {
                let target = all.iter().find(|f| &f.id == end);
                if let Some(t) = target {
                    assert!(
                        matches!(t.status, Status::Verified | Status::Approved),
                        "invariant 2: a {from_stage} link {kind:?} reaches {} which is {:?}",
                        t.id,
                        t.status
                    );
                }
            }
        }
    }

    // 3. Every SLO has an approved SLI and at least one named approver.
    let slos = client
        .ok("GET", &format!("/api/projects/{project}/slos"), None)
        .await;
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

    // 4 and 7. The dashboard's figures are core's arithmetic over the stored 1-minute buckets.
    let (good, valid): (i64, i64) = sql
        .query_row(
            "SELECT COALESCE(SUM(good),0), COALESCE(SUM(valid),0) FROM sli_buckets WHERE sli_id = ?1 AND source = ?2",
            [&sli_id, &sim_id],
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
    assert!(trail.is_object(), "invariant 7: {trail}");

    // 5. No secret reaches a model or the browser: nothing the redactor would remove was sent to the
    //    model or returned over HTTP.
    let redactor = Redactor::standard();
    for text in seen
        .requests
        .lock()
        .unwrap()
        .iter()
        .chain(client.bodies.lock().unwrap().iter())
    {
        assert_eq!(&redactor.redact(text), text, "invariant 5");
    }
    assert!(!seen.requests.lock().unwrap().is_empty());

    // 6. The load generator sent traffic to loopback only.
    let config: String = sql
        .query_row(
            "SELECT config_json FROM simulations WHERE id = ?1",
            [&sim_id],
            |r| r.get(0),
        )
        .unwrap();
    for host in ["http://", "https://"]
        .iter()
        .flat_map(|scheme| config.match_indices(scheme).map(|(i, _)| &config[i..]))
    {
        let rest = host.split("://").nth(1).unwrap_or_default();
        assert!(
            rest.starts_with("127.0.0.1")
                || rest.starts_with("localhost")
                || rest.starts_with("[::1]"),
            "invariant 6: {config}"
        );
    }

    // 8. Re-running does not duplicate: every natural key appears once.
    let mut keys = BTreeSet::new();
    for f in &all {
        assert!(keys.insert(f.id.clone()), "invariant 8: {} twice", f.id);
    }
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

    // 9. One home each: facts in the graph store; runs, approvals, telemetry and model calls in SQLite.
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
    assert!(fm.len() >= 10, "{} failure modes", fm.len());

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
    evidence: Option<String>,
    body: Value,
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

fn edges(ws: &FsWorkspace, project: &str, kind: EdgeKind) -> Vec<(String, String)> {
    let g = ws.project_graph(project).unwrap();
    [Status::Verified, Status::Approved]
        .into_iter()
        .flat_map(|s| g.list_by_status(s).unwrap())
        .filter_map(|f| match f {
            StoredFact::Edge(e) if e.kind == kind => {
                Some((e.from.as_str().to_owned(), e.to.as_str().to_owned()))
            }
            _ => None,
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
