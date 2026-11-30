//! S9.2 (server side): the candidate targets for an approved SLI from its baseline. The numbers
//! come from `core`; the model, if there is one, only adds words (R3).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::{FactKey, NodeKind, NodeRecord};
use http_body_util::BodyExt;
use llm::config::ProviderId;
use llm::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use server::models::FixedModels;
use server::workspace::{FsWorkspace, Workspace};
use sre_core::redact::Redactor;
use sre_core::{
    Comparison, Condition, ConditionValue, Confidence, EventSource, EvidenceRef, FactEnvelope,
    GoodEvents, Id, Journey, JourneyKind, Scalar, Sli, SliScope, Source, Stage, Status, Tenet,
    Threshold, Timestamp, ValidEvents,
};
use tower::ServiceExt;

const SLI: &str = "sli:web.buy.latency";

async fn call(app: &Router, uri: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

struct Words(String);
impl Provider for Words {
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
                input_tokens: 1,
                output_tokens: 1,
            },
        })
    }
}

fn sli(status: Status) -> Sli {
    let cond = |field: &str, op, v| Condition {
        field: field.into(),
        op,
        value: ConditionValue::One(v),
    };
    let mut s = Sli {
        id: Id::new(SLI).unwrap(),
        name: "Buy latency".into(),
        tenet: Tenet::Latency,
        scope: SliScope::Boundary,
        valid: ValidEvents {
            description: "buy requests".into(),
            source: EventSource::Span,
            service: "web".into(),
            name: "POST /buy".into(),
            filters: vec![],
        },
        good: GoodEvents {
            description: "answered in time".into(),
            conditions: vec![cond("duration_ms", Comparison::Lte, Scalar::Number(500.0))],
        },
        threshold: Some(Threshold {
            value: 500.0,
            unit: "ms".into(),
        }),
        envelope: FactEnvelope::new(
            Source::Llm,
            Confidence::new(0.6).unwrap(),
            EvidenceRef::new("evidence:x").unwrap(),
            Stage::Sli,
            Timestamp(1),
        ),
    };
    s.envelope.status = status;
    s
}

struct World {
    _dir: tempfile::TempDir,
    ws: Arc<FsWorkspace>,
    project: String,
}

impl World {
    fn conn(&self) -> Connection {
        Connection::open(self.ws.db_path()).unwrap()
    }

    fn app(&self) -> Router {
        server::app_with_workspace(Arc::new(Redactor::standard()), self.ws.clone())
    }

    fn uri(&self, tail: &str) -> String {
        format!(
            "/api/projects/{}/slis/{}/slo-options{tail}",
            self.project,
            SLI.replace(':', "%3A")
        )
    }

    /// A simulation of the SLI as stored by S8.5.
    fn simulation(
        &self,
        id: &str,
        status: &str,
        good: u64,
        valid: u64,
        observed: Option<u64>,
        at: i64,
    ) {
        let baseline = json!({
            "p50_ms": 80.0, "p95_ms": 240.0, "p99_ms": 410.0,
            "good": good, "valid": valid, "ratio": good as f64 / valid as f64,
            "threshold": {"value": 500.0, "unit": "ms"},
            "threshold_explorer": [],
            "observed": observed.map(|n| json!({"ratio": 0.99, "valid": n})),
        });
        self.conn()
            .execute(
                "INSERT INTO simulations (id, project_id, sli_id, config_json, status, origin, started_at, baseline_json) \
                 VALUES (?1, ?2, ?3, '{}', ?4, 'synthetic', ?5, ?6)",
                params![id, self.project, SLI, status, at, if status == "done" { Some(baseline.to_string()) } else { None }],
            )
            .unwrap();
    }
}

async fn world(sli_status: Status, model: Option<&str>) -> World {
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    if let Some(answer) = model {
        ws.set_models(Arc::new(FixedModels {
            provider: Arc::new(Words(answer.to_owned())),
            model: "m".into(),
        }))
        .unwrap();
    }
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    let req = Request::builder()
        .method("POST")
        .uri("/api/projects")
        .header("content-type", "application/json")
        .body(Body::from(json!({"name": "Demo"}).to_string()))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    let p: Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let project = p["id"].as_str().unwrap().to_owned();
    // A project that has got as far as choosing a target has a run.
    ws.project_gate_for_journey(&project, 1).unwrap();
    let graph = ws.project_graph(&project).unwrap();
    let s = sli(sli_status);
    graph
        .upsert_node(&NodeRecord::new(NodeKind::Sli, &s.id, &s).unwrap())
        .unwrap();
    // The journey the model's context is built from.
    let j = Journey {
        id: Id::new("journey:buy").unwrap(),
        name: "Buy".into(),
        kind: JourneyKind::RequestResponse,
        description: "d".into(),
        business_impact: "b".into(),
        entry_point: "web POST /buy".into(),
        envelope: FactEnvelope::new(
            Source::Human,
            Confidence::new(1.0).unwrap(),
            EvidenceRef::new("form").unwrap(),
            Stage::Journey,
            Timestamp(1),
        ),
    };
    graph
        .upsert_node(&NodeRecord::new(NodeKind::Journey, &j.id, &j).unwrap())
        .unwrap();
    graph
        .set_status(&FactKey::Node(j.id.clone()), Status::Approved)
        .unwrap();
    World {
        _dir: dir,
        ws,
        project,
    }
}

fn notes(extra: &str) -> String {
    let n = |l: &str, m: &str| json!({"option_label": l, "meaning": m, "trade_off": "Costs engineering time."});
    json!({
        "option_notes": [
            n("cautious (95%)", extra),
            n("balanced (99%)", "About one failure in a hundred is tolerated."),
            n("ambitious (99.5%)", "Half as much failure is tolerated."),
        ],
        "policy_draft": {"healthy": "a", "low": "b", "exhausted": "c"}
    })
    .to_string()
}

#[tokio::test]
async fn three_targets_come_from_the_baseline_with_budgets_and_what_the_baseline_would_have_done() {
    let w = world(Status::Approved, None).await;
    w.simulation("sim1", "done", 9_940, 10_000, None, 100);
    let (s, v) = call(&w.app(), &w.uri("")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["sli_id"], SLI);
    assert_eq!(v["simulation_id"], "sim1");
    assert_eq!(v["origin"], "synthetic");
    assert_eq!(v["requires_production_observation"], true);
    let o = v["options"].as_array().unwrap();
    let names: Vec<&str> = o.iter().map(|x| x["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["cautious", "balanced", "ambitious"]);
    let targets: Vec<f64> = o.iter().map(|x| x["target"].as_f64().unwrap()).collect();
    assert_eq!(targets, [0.95, 0.99, 0.995]);
    let events: Vec<u64> = o
        .iter()
        .map(|x| x["budget_events"].as_u64().unwrap())
        .collect();
    assert_eq!(events, [500, 100, 50]);
    assert!((o[1]["budget_minutes"].as_f64().unwrap() - 432.0).abs() < 1e-9);
    let outcome = |i: usize| &o[i]["baseline_outcome"];
    assert_eq!(outcome(0)["met"], true);
    assert_eq!(outcome(2)["met"], false);
    assert!((outcome(1)["budget_consumed_ratio"].as_f64().unwrap() - 0.6).abs() < 1e-9);
    assert!((outcome(1)["ratio"].as_f64().unwrap() - 0.994).abs() < 1e-12);
    // No model is configured: the explanation is the code-written text, and it says production
    // must be observed first (R8).
    let text = v["explanation"].as_str().unwrap();
    assert!(text.contains("500 bad events in 10000"), "{text}");
    assert!(text.to_lowercase().contains("observe production"), "{text}");
}

#[tokio::test]
async fn a_model_adds_words_but_cannot_change_a_number() {
    let adversarial = notes("Aim for 99.97% and expect 7 minutes of outage.");
    let w = world(Status::Approved, Some(&adversarial)).await;
    w.simulation("sim1", "done", 9_940, 10_000, None, 100);
    let (s, v) = call(&w.app(), &w.uri("")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let targets: Vec<f64> = v["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["target"].as_f64().unwrap())
        .collect();
    assert_eq!(targets, [0.95, 0.99, 0.995]);
    let text = v["explanation"].as_str().unwrap();
    assert!(
        text.contains("About one failure in a hundred is tolerated."),
        "{text}"
    );
    assert!(
        !text.contains("99.97") && !text.contains("7 minutes"),
        "{text}"
    );
}

#[tokio::test]
async fn imported_telemetry_means_production_observation_is_not_the_only_missing_piece() {
    let w = world(Status::Approved, None).await;
    w.simulation("sim1", "done", 9_940, 10_000, Some(5_000), 100);
    let (_, v) = call(&w.app(), &w.uri("")).await;
    assert_eq!(v["requires_production_observation"], false);
    assert_eq!(
        v["origin"], "synthetic",
        "the figures are still the baseline's"
    );
}

#[tokio::test]
async fn it_uses_the_latest_finished_baseline_unless_one_is_named() {
    let w = world(Status::Approved, None).await;
    w.simulation("old", "done", 9_000, 10_000, None, 100);
    w.simulation("new", "done", 9_940, 10_000, None, 200);
    w.simulation("running", "running", 0, 1, None, 300);
    let (_, latest) = call(&w.app(), &w.uri("")).await;
    assert_eq!(latest["simulation_id"], "new");
    let (_, named) = call(&w.app(), &w.uri("?simulation_id=old")).await;
    assert_eq!(named["simulation_id"], "old");
    assert_ne!(
        named["options"][1]["target"],
        latest["options"][1]["target"]
    );
}

#[tokio::test]
async fn what_cannot_be_offered_is_refused_with_its_own_code() {
    let code = |v: &Value| v["code"].as_str().unwrap_or("").to_owned();

    let proposed = world(Status::Proposed, None).await;
    proposed.simulation("sim1", "done", 9_940, 10_000, None, 100);
    let (s, v) = call(&proposed.app(), &proposed.uri("")).await;
    assert_eq!(
        (s, code(&v).as_str()),
        (StatusCode::CONFLICT, "sli_not_approved"),
        "{v}"
    );

    let none = world(Status::Approved, None).await;
    let (s, v) = call(&none.app(), &none.uri("")).await;
    assert_eq!(
        (s, code(&v).as_str()),
        (StatusCode::CONFLICT, "conflict"),
        "{v}"
    );

    none.simulation("run", "running", 0, 1, None, 1);
    let (s, v) = call(&none.app(), &none.uri("?simulation_id=run")).await;
    assert_eq!(
        (s, code(&v).as_str()),
        (StatusCode::CONFLICT, "conflict"),
        "a running baseline: {v}"
    );

    let (s, v) = call(&none.app(), &none.uri("?simulation_id=nope")).await;
    assert_eq!(
        (s, code(&v).as_str()),
        (StatusCode::NOT_FOUND, "not_found"),
        "{v}"
    );

    let (s, _) = call(
        &none.app(),
        &format!("/api/projects/{}/slis/sli%3Anope/slo-options", none.project),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call(&none.app(), "/api/projects/ghost/slis/x/slo-options").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let empty = world(Status::Approved, None).await;
    empty.simulation("zero", "done", 0, 0, None, 1);
    let (s, v) = call(&empty.app(), &empty.uri("")).await;
    assert_eq!(
        (s, code(&v).as_str()),
        (StatusCode::CONFLICT, "conflict"),
        "no valid events: {v}"
    );
}
