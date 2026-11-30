//! S10.1: the dashboard (journey, service view, a marker where each SLI is measured, coloured by its
//! budget) and the evidence trail from an SLI back to its SLO, failure modes and evidence.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::{EdgeKind, EdgeRecord, FactKey, NodeKind, NodeRecord, StoredFact};
use http_body_util::BodyExt;
use ingest::manifest::declared;
use llm::config::ProviderId;
use llm::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};
use pipeline::reconcile::run_topology_stage;
use rusqlite::Connection;
use serde_json::{Value, json};
use server::models::FixedModels;
use server::workspace::{FsWorkspace, Workspace};
use sre_core::Target;
use sre_core::budget::{
    Counts, RECENT_MINUTES, budget_remaining, budget_remaining_events, burn_rate, compliance,
};
use sre_core::redact::Redactor;
use sre_core::{
    CallMode, Calls, Component, ComponentKind, Confidence, Evidence, EvidenceLocator, EvidenceRef,
    FactEnvelope, FailureMode, Id, Score, ScoreSource, ScoreSources, Source, Stage, Status, Tenet,
    Timestamp,
};
use telemetry::import::import_bytes;
use telemetry::topology::derive;
use tower::ServiceExt;

const NOW: i64 = 1_764_345_600_000;
const CALL: &str = "component:web.call.api.Handle";
const HANDLER: &str = "component:web.handler.Buy";
const API_HANDLER: &str = "component:api.handler.Serve";
const FM_TIMEOUT: &str = "failure_mode:web.call.api.Handle.sync_call.timeout";
const FM_CRASH: &str = "failure_mode:web.handler.Buy.compute.crash";

fn sli(name: &str, tenet: &str, scope: &str, at: &str, fms: &[&str]) -> Value {
    let latency = tenet == "latency";
    json!({
        "name": name, "tenet": tenet, "scope": scope, "measured_at": at,
        "valid": {"description": "requests", "source": "span", "service": "web", "name": "POST /buy", "filters": []},
        "good": {"description": "good ones", "conditions": if latency {
            json!([{"field": "duration_ms", "op": "lte", "value": 300}])
        } else {
            json!([{"field": "status_code", "op": "neq", "value": "ERROR"}])
        }},
        "threshold": if latency { json!({"value": 300, "unit": "ms"}) } else { Value::Null },
        "failure_modes": fms, "instrumentation_needed": null, "rationale": "because"
    })
}

struct Answers(Value);
impl Provider for Answers {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&self.0.to_string()),
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
            },
        })
    }
}

struct Fx {
    _dir: tempfile::TempDir,
    ws: Arc<FsWorkspace>,
    app: Router,
    project: String,
}

fn env(source: Source, evidence: &str, stage: Stage) -> FactEnvelope {
    FactEnvelope::new(
        source,
        Confidence::new(0.9).unwrap(),
        EvidenceRef::new(evidence).unwrap(),
        stage,
        Timestamp(NOW),
    )
    .with_commit("abc123")
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

struct JourneyModel;
impl Provider for JourneyModel {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let a = json!({"journey": {"name": "x", "kind": "request_response", "description": "x", "business_impact": "x", "entry_point": "x"},
                       "steps": [{"position": 1, "name": "Buy", "description": "buys"}]});
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&a.to_string()),
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
            },
        })
    }
}

/// A project ready for the SLI stage: journey described and approved, spans, topology verified,
/// components, urgent approved failure modes, and every earlier stage approved.
async fn fx(answer: Value) -> Fx {
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    ws.set_models(Arc::new(FixedModels {
        provider: Arc::new(JourneyModel),
        model: "m".into(),
    }))
    .unwrap();
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    let (_, p) = call(&app, "POST", "/api/projects", Some(json!({"name": "Demo"}))).await;
    let project = p["id"].as_str().unwrap().to_owned();
    let (s, _) = call(
        &app,
        "PUT",
        &format!("/api/projects/{project}/journey"),
        Some(
            json!({"name": "Buy", "kind": "request_response", "description": "d",
                    "business_impact": "b", "entry_point": "web POST /buy"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    ws.set_models(Arc::new(FixedModels {
        provider: Arc::new(Answers(answer)),
        model: "m".into(),
    }))
    .unwrap();
    let mut sql = Connection::open(ws.db_path()).unwrap();
    let span = |t: u8, id: u32, parent: Option<u32>, name: &str, kind: u8| -> Value {
        json!({"traceId": format!("{t:032x}"), "spanId": format!("{id:016x}"),
               "parentSpanId": parent.map(|p| format!("{p:016x}")).unwrap_or_default(),
               "name": name, "kind": kind, "startTimeUnixNano": "1", "endTimeUnixNano": "2"})
    };
    let (mut web, mut api) = (vec![], vec![]);
    for t in 1..=3u8 {
        let b = u32::from(t) * 100;
        web.push(span(t, b, None, "POST /buy", 2));
        web.push(span(t, b + 1, Some(b), "GET api", 3));
        api.push(span(t, b + 2, Some(b + 1), "h", 2));
    }
    let rs = |n: &str, s: Vec<Value>| json!({"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": n}}]}, "scopeSpans": [{"spans": s}]});
    import_bytes(
        &mut sql,
        json!({"resourceSpans": [rs("web", web), rs("api", api)]})
            .to_string()
            .as_bytes(),
        "t.json",
    )
    .unwrap();
    let (gate, run) = ws.project_gate(&project).unwrap();
    let engine = gate.engine();
    let d = derive(&sql, Timestamp(NOW)).unwrap();
    run_topology_stage(
        engine,
        &run,
        &project,
        &declared(&[], &[], Timestamp(NOW)),
        &d,
        NOW,
    )
    .unwrap();
    let g = engine.graph();
    for f in g.list_by_status(Status::Proposed).unwrap() {
        let (key, keep) = match f {
            StoredFact::Node(n) => {
                let keep = n.id.as_str().starts_with("service:")
                    || n.id.as_str().starts_with("evidence:trace");
                (FactKey::Node(n.id), keep)
            }
            StoredFact::Edge(e) => (FactKey::Edge(e.key()), true),
        };
        if keep {
            g.set_status(&key, Status::Verified).unwrap();
        }
    }
    let put = |n: NodeRecord, st: Status| {
        g.upsert_node(&n).unwrap();
        g.set_status(&FactKey::Node(n.id.clone()), st).unwrap();
    };
    let evidence = |name: &str| -> Id {
        let ev = Id::new(format!("evidence:code:{name}")).unwrap();
        let e = Evidence {
            id: ev.clone(),
            locator: EvidenceLocator::Code {
                file: "src/web.go".into(),
                line_start: 1,
                line_end: 3,
                symbol: Some("Handle".into()),
            },
            envelope: env(Source::Code, ev.as_str(), Stage::Code),
        };
        put(
            NodeRecord::new(NodeKind::Evidence, &ev, &e).unwrap(),
            Status::Verified,
        );
        ev
    };
    for (cid, kind) in [
        (CALL, ComponentKind::SynchronousCall),
        (HANDLER, ComponentKind::Compute),
        (API_HANDLER, ComponentKind::Compute),
    ] {
        let ev = evidence(cid);
        let c = Component {
            id: Id::new(cid).unwrap(),
            service_id: Id::new(if cid == API_HANDLER {
                "service:api"
            } else {
                "service:web"
            })
            .unwrap(),
            name: cid.rsplit('.').next().unwrap().into(),
            kind,
            envelope: env(Source::Code, ev.as_str(), Stage::Code),
        };
        put(
            NodeRecord::new(NodeKind::Component, &c.id, &c).unwrap(),
            Status::Verified,
        );
    }
    let to = Id::new("service:api").unwrap();
    let call_id = Id::new(CALL).unwrap();
    let ev = evidence("call");
    let calls = Calls {
        from: call_id.clone(),
        to: to.clone(),
        protocol: "grpc".into(),
        mode: CallMode::Sync,
        call_count: None,
        timeout_ms: None,
        retries: None,
        envelope: env(Source::Code, ev.as_str(), Stage::Code),
    };
    let e = EdgeRecord::new(EdgeKind::Calls, &call_id, &to, &calls).unwrap();
    g.upsert_edge(&e).unwrap();
    g.set_status(&FactKey::Edge(e.key()), Status::Verified)
        .unwrap();
    for (fid, comp, cat, sod) in [
        (FM_TIMEOUT, CALL, "sync_call.timeout", (9, 6, 5)),
        (FM_CRASH, HANDLER, "compute.crash", (10, 3, 3)),
    ] {
        let ev = evidence(fid);
        let s = |n| Score::new(n).unwrap();
        let fm = FailureMode {
            id: Id::new(fid).unwrap(),
            component_id: Id::new(comp).unwrap(),
            catalogue_id: Some(cat.into()),
            name: cat.into(),
            effect: "e".into(),
            cause: "c".into(),
            tenet: Tenet::Availability,
            severity: s(sod.0),
            occurrence: s(sod.1),
            detection: s(sod.2),
            score_sources: ScoreSources {
                severity: ScoreSource::Model,
                occurrence: ScoreSource::Model,
                detection: ScoreSource::Model,
            },
            path_seen: true,
            rationale: None,
            envelope: env(Source::Llm, ev.as_str(), Stage::Fmea),
        };
        put(
            NodeRecord::new(NodeKind::FailureMode, &fm.id, &fm).unwrap(),
            Status::Approved,
        );
    }
    g.set_status(
        &FactKey::Node(Id::new(format!("journey:{project}")).unwrap()),
        Status::Approved,
    )
    .unwrap();
    sql.execute(
        "UPDATE stage_runs SET status = 'approved' WHERE run_id = ?1 AND stage IN ('journey','topology','code','service_view','fmea')",
        [&run],
    )
    .unwrap();
    Fx {
        _dir: dir,
        ws,
        app,
        project,
    }
}

fn good_answer() -> Value {
    json!({"slis": [
        sli("Buy availability", "availability", "boundary", HANDLER, &[FM_CRASH]),
        sli("Buy latency", "latency", "boundary", HANDLER, &[FM_CRASH]),
        sli("API call availability", "availability", "component", CALL, &[FM_TIMEOUT]),
    ]})
}

fn uri(f: &Fx, rest: &str) -> String {
    format!("/api/projects/{}/{rest}", f.project)
}

const LAT: &str = "sli:boundary.web.handler.Buy.latency";
const AVAIL: &str = "sli:boundary.web.handler.Buy.availability";
const COMP: &str = "sli:component.web.call.api.Handle.availability";

fn contract() -> Value {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    serde_yaml_ng::from_str(&std::fs::read_to_string(root.join("api/openapi.yaml")).unwrap())
        .unwrap()
}

fn valid_against(schema: &str, instance: &Value) {
    let wrapped = json!({"$ref": format!("#/components/schemas/{schema}"), "components": contract()["components"]});
    let v = jsonschema::validator_for(&wrapped).unwrap();
    let errors: Vec<String> = v.iter_errors(instance).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "{errors:?}\n{instance}");
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// A world with the three SLIs proposed.
async fn with_slis() -> Fx {
    let f = fx(good_answer()).await;
    let (s, st) = call(&f.app, "POST", &uri(&f, "stages/sli/start"), None).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{st}");
    f
}

/// A world with the three SLIs approved and no SLO.
async fn with_approved() -> Fx {
    let f = with_slis().await;
    let (s, v) = call(
        &f.app,
        "POST",
        &uri(&f, "stages/sli/approve"),
        Some(json!({"approver_name": "Sam", "approver_role": "sre", "comment": "ok"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    f
}

/// A world with the three SLIs approved and an SLO at 99% on each.
async fn with_slos() -> Fx {
    let f = with_approved().await;
    for sli in [LAT, AVAIL, COMP] {
        let (s, v) = call(
            &f.app,
            "POST",
            &uri(&f, "slos"),
            Some(json!({"sli_id": sli, "target": 0.99, "approvals": [{"name": "Alex", "role": "sre"}]})),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    f
}

impl Fx {
    fn db(&self) -> Connection {
        Connection::open(self.ws.db_path()).unwrap()
    }
    /// Replace the buckets of `sli` from `source`: `(seconds ago, good, valid)`.
    fn buckets(&self, sli: &str, source: &str, origin: &str, rows: &[(i64, i64, i64)]) {
        let db = self.db();
        db.execute(
            "DELETE FROM sli_buckets WHERE sli_id = ?1 AND source = ?2",
            [sli, source],
        )
        .unwrap();
        for (ago, good, valid) in rows {
            db.execute(
                "INSERT INTO sli_buckets (sli_id, source, bucket_start, good, valid, origin) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![sli, source, now() - ago, good, valid, origin],
            )
            .unwrap();
        }
    }
    fn simulation(&self, sli: &str, id: &str) {
        self.db()
            .execute(
                "INSERT INTO simulations (id, project_id, sli_id, config_json, status, started_at) VALUES (?1, ?2, ?3, '{}', 'done', ?4)",
                rusqlite::params![id, self.project, sli, now()],
            )
            .unwrap();
    }
    async fn dashboard(&self) -> Value {
        let (s, v) = call(&self.app, "GET", &uri(self, "dashboard"), None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        valid_against("Dashboard", &v);
        v
    }
}

fn marker<'a>(d: &'a Value, sli: &str) -> &'a Value {
    d["markers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["sli_id"] == sli)
        .unwrap_or_else(|| panic!("no marker for {sli} in {}", d["markers"]))
}

fn status<'a>(d: &'a Value, sli_slo: &str) -> &'a Value {
    d["slo_status"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["slo_id"] == sli_slo)
        .unwrap_or_else(|| panic!("no status for {sli_slo}"))
}

#[tokio::test]
async fn the_dashboard_has_the_journey_the_service_view_and_a_marker_where_each_sli_is_measured() {
    let f = with_approved().await;
    let d = f.dashboard().await;
    assert_eq!(d["journey"]["journey"]["name"], "Buy");
    assert!(!d["journey"]["steps"].as_array().unwrap().is_empty());
    assert!(!d["service_view"]["services"].as_array().unwrap().is_empty());
    // One marker per SLI, on the component it is measured at, with the service it belongs to.
    assert_eq!(d["markers"].as_array().unwrap().len(), 3);
    let m = marker(&d, LAT);
    assert_eq!(m["component_id"], HANDLER);
    assert_eq!(m["component_name"], "Buy");
    assert_eq!(m["service_id"], "service:web");
    assert_eq!(m["service_name"], "web");
    assert_eq!(marker(&d, AVAIL)["component_id"], HANDLER);
    let c = marker(&d, COMP);
    assert_eq!(c["component_id"], CALL);
    // Nothing is agreed yet, so there is no SLO and no data: never green.
    for m in d["markers"].as_array().unwrap() {
        assert_eq!(
            (m["state"].as_str(), m["slo_id"].is_null()),
            (Some("no_data"), true),
            "{m}"
        );
    }
    assert_eq!(d["slo_status"], json!([]));
    assert_eq!(d["contains_synthetic_data"], false);
}

#[tokio::test]
async fn a_marker_is_healthy_burning_exhausted_or_no_data_by_its_budget() {
    let f = with_slos().await;
    let slo = |sli: &str| sli.replacen("sli:", "slo:", 1);
    // No buckets at all: no data, never 100%.
    let d = f.dashboard().await;
    assert_eq!(marker(&d, LAT)["state"], "no_data");
    assert_eq!(marker(&d, LAT)["slo_id"], slo(LAT));
    let s = status(&d, &slo(LAT));
    assert!(
        s["compliance"].is_null()
            && s["budget_remaining_ratio"].is_null()
            && s["burn_rate"].is_null(),
        "{s}"
    );
    f.simulation(LAT, "sim1");
    let hour = i64::from(RECENT_MINUTES) * 60;
    let old = 3 * hour;
    // Healthy: 10 bad of 10,000 at 99% uses a tenth of the budget; the last hour is clean.
    f.buckets(
        LAT,
        "sim1",
        "synthetic",
        &[(old, 9_990, 10_000), (600, 100, 100)],
    );
    let d = f.dashboard().await;
    assert_eq!(marker(&d, LAT)["state"], "healthy", "{d}");
    // Burning: budget left (20 bad of 10,100 allows 101) but the last hour is 10% bad: 10x.
    f.buckets(
        LAT,
        "sim1",
        "synthetic",
        &[(old, 9_990, 10_000), (600, 90, 100)],
    );
    let d = f.dashboard().await;
    assert_eq!(marker(&d, LAT)["state"], "burning", "{d}");
    // Exhausted: 50 bad of 1,000 against 10 allowed, whatever the last hour did.
    f.buckets(
        LAT,
        "sim1",
        "synthetic",
        &[(old, 950, 1_000), (600, 100, 100)],
    );
    let d = f.dashboard().await;
    assert_eq!(marker(&d, LAT)["state"], "exhausted", "{d}");
    // The other SLOs are unaffected.
    assert_eq!(marker(&d, AVAIL)["state"], "no_data");
}

#[tokio::test]
async fn the_status_figures_are_the_ones_core_gives_for_the_same_counts() {
    let f = with_slos().await;
    f.simulation(LAT, "sim1");
    let hour = i64::from(RECENT_MINUTES) * 60;
    f.buckets(
        LAT,
        "sim1",
        "synthetic",
        &[(3 * hour, 9_990, 10_000), (600, 90, 100)],
    );
    let d = f.dashboard().await;
    let s = status(&d, &LAT.replacen("sli:", "slo:", 1));
    let t = Target::new(0.99).unwrap();
    let window = Counts {
        good: 10_080,
        valid: 10_100,
    };
    let recent = Counts {
        good: 90,
        valid: 100,
    };
    assert_eq!(s["target"], 0.99);
    assert_eq!(s["compliance"], json!(compliance(window).unwrap()));
    assert_eq!(
        s["budget_remaining_ratio"],
        json!(budget_remaining(t, window).unwrap())
    );
    assert_eq!(
        s["budget_remaining_events"],
        json!(budget_remaining_events(t, window).unwrap())
    );
    assert_eq!(s["burn_rate"], json!(burn_rate(t, recent).unwrap()));
    // Spending at 10x with about 80% left: 80.2% of 30 days at 10x is 2.406 days.
    let ms = s["projected_exhaustion"].as_i64().unwrap();
    let days = (ms / 1000 - now()) as f64 / 86_400.0;
    assert!((days - 2.406).abs() < 0.01, "{days}");
}

#[tokio::test]
async fn the_label_says_what_backs_the_figures_and_the_two_are_never_added() {
    let f = with_slos().await;
    let id = LAT.replacen("sli:", "slo:", 1);
    f.simulation(LAT, "sim1");
    f.buckets(LAT, "sim1", "synthetic", &[(600, 90, 100)]);
    let d = f.dashboard().await;
    assert_eq!(status(&d, &id)["origin"], "synthetic");
    assert_eq!(d["contains_synthetic_data"], true);
    // Imported telemetry, once there is any, is what the figures use: the simulation is not added.
    f.buckets(LAT, "telemetry", "observed", &[(600, 99, 100)]);
    let d = f.dashboard().await;
    let s = status(&d, &id);
    assert_eq!(s["origin"], "observed");
    assert_eq!(s["compliance"], json!(0.99));
}

#[tokio::test]
async fn another_projects_simulation_does_not_count() {
    let f = with_slos().await;
    f.db()
        .execute(
            "INSERT INTO projects (id, name, created_at) VALUES ('other', 'Other', 1)",
            [],
        )
        .unwrap();
    f.db()
        .execute(
            "INSERT INTO simulations (id, project_id, sli_id, config_json, status, started_at) VALUES ('simx', 'other', ?1, '{}', 'done', ?2)",
            rusqlite::params![LAT, now()],
        )
        .unwrap();
    f.buckets(LAT, "simx", "synthetic", &[(600, 0, 100)]);
    let d = f.dashboard().await;
    assert_eq!(marker(&d, LAT)["state"], "no_data", "{d}");
}

#[tokio::test]
async fn a_dropped_sli_has_no_marker() {
    let f = with_slis().await;
    let (s, v) = call(
        &f.app,
        "PATCH",
        &uri(&f, &format!("slis/{LAT}")),
        Some(json!({"actor": "A", "dropped": true, "reason": "The team will not use it"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = call(
        &f.app,
        "POST",
        &uri(&f, "stages/sli/approve"),
        Some(json!({"approver_name": "Sam", "approver_role": "sre", "comment": "ok"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let d = f.dashboard().await;
    assert_eq!(d["markers"].as_array().unwrap().len(), 2);
    assert!(
        d["markers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["sli_id"] != LAT)
    );
}

#[tokio::test]
async fn a_project_without_a_journey_has_no_dashboard() {
    let f = with_slis().await;
    let (_, p) = call(
        &f.app,
        "POST",
        "/api/projects",
        Some(json!({"name": "Empty"})),
    )
    .await;
    let id = p["id"].as_str().unwrap();
    let (s, _) = call(
        &f.app,
        "GET",
        &format!("/api/projects/{id}/dashboard"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call(&f.app, "GET", "/api/projects/ghost/dashboard", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_trail_runs_from_the_sli_to_its_slo_failure_modes_and_evidence() {
    let f = with_slos().await;
    let (s, t) = call(
        &f.app,
        "GET",
        &uri(&f, &format!("slis/{LAT}/evidence-trail")),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{t}");
    valid_against("EvidenceTrail", &t);
    assert_eq!(t["sli"]["id"], LAT);
    assert_eq!(t["slo"]["id"], LAT.replacen("sli:", "slo:", 1));
    assert_eq!(t["slo"]["body"]["target"], 0.99);
    let modes: Vec<&str> = t["failure_modes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(modes, [FM_CRASH]);
    // The evidence under the failure mode is a code location.
    let ev = t["evidence"].as_array().unwrap();
    assert!(!ev.is_empty(), "{t}");
    assert!(
        ev.iter().any(|e| e["body"]["locator"]["type"] == "code"
            && e["body"]["locator"]["file"] == "src/web.go"),
        "{t}"
    );
    assert!(ev.iter().all(|e| e["kind"] == "evidence"));
    let mut ids: Vec<&str> = ev.iter().map(|e| e["id"].as_str().unwrap()).collect();
    let n = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), n, "evidence listed twice");
}

#[tokio::test]
async fn before_an_slo_is_agreed_the_trail_has_none_and_a_bad_id_is_not_found() {
    let f = with_approved().await;
    let (s, t) = call(
        &f.app,
        "GET",
        &uri(&f, &format!("slis/{COMP}/evidence-trail")),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{t}");
    assert!(t["slo"].is_null());
    assert_eq!(t["failure_modes"][0]["id"], FM_TIMEOUT);
    for bad in ["sli:nope", HANDLER, "not%20an%20id"] {
        let (s, _) = call(
            &f.app,
            "GET",
            &uri(&f, &format!("slis/{bad}/evidence-trail")),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{bad}");
    }
}

#[tokio::test]
async fn a_proposed_sli_is_neither_a_marker_nor_traceable_until_it_is_verified_or_approved() {
    let f = with_slis().await;
    let d = f.dashboard().await;
    assert_eq!(
        d["markers"],
        json!([]),
        "R4: only verified or approved facts are shown"
    );
    let (s, _) = call(
        &f.app,
        "GET",
        &uri(&f, &format!("slis/{LAT}/evidence-trail")),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_marker_without_an_slo_is_no_data_even_when_its_sli_has_simulated_buckets() {
    let f = with_approved().await;
    f.simulation(LAT, "sim1");
    f.buckets(LAT, "sim1", "synthetic", &[(600, 100, 100)]);
    let d = f.dashboard().await;
    assert_eq!(marker(&d, LAT)["state"], "no_data");
    assert!(marker(&d, LAT)["slo_id"].is_null());
    assert_eq!(d["slo_status"], json!([]));
}

#[tokio::test]
async fn imported_telemetry_alone_is_enough_and_is_labelled_observed() {
    let f = with_slos().await;
    f.buckets(LAT, "telemetry", "observed", &[(600, 100, 100)]);
    let d = f.dashboard().await;
    let s = status(&d, &LAT.replacen("sli:", "slo:", 1));
    assert_eq!(s["origin"], "observed");
    assert_eq!(marker(&d, LAT)["state"], "healthy");
    assert_eq!(d["contains_synthetic_data"], false);
}

#[tokio::test]
async fn a_rejected_failure_mode_or_slo_is_left_out_of_the_trail() {
    use graph::FactKey;
    let f = with_slos().await;
    let g = f.ws.project_graph(&f.project).unwrap();
    g.set_status(&FactKey::Node(Id::new(FM_CRASH).unwrap()), Status::Rejected)
        .unwrap();
    g.set_status(
        &FactKey::Node(Id::new(LAT.replacen("sli:", "slo:", 1)).unwrap()),
        Status::Rejected,
    )
    .unwrap();
    let (s, t) = call(
        &f.app,
        "GET",
        &uri(&f, &format!("slis/{LAT}/evidence-trail")),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{t}");
    assert_eq!(t["failure_modes"], json!([]));
    assert!(t["slo"].is_null());
}
