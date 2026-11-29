//! S5.3 (server side): the service view, run as a stage, with a person's override of a label.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::{FactKey, StoredFact};
use http_body_util::BodyExt;
use ingest::manifest::declared;
use llm::config::ProviderId;
use llm::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};
use pipeline::reconcile::run_topology_stage;
use rusqlite::Connection;
use serde_json::{Value, json};
use server::models::FixedModels;
use server::workspace::{FsWorkspace, Workspace};
use sre_core::redact::Redactor;
use sre_core::{Status, Timestamp};
use telemetry::import::import_bytes;
use telemetry::topology::derive;
use tower::ServiceExt;

const NOW: i64 = 1_764_345_600_000;

struct Answers;
impl Provider for Answers {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let a = json!({
            "journey": {"name": "x", "kind": "request_response", "description": "x", "business_impact": "x", "entry_point": "x"},
            "steps": [{"position": 1, "name": "Buy", "description": "The shopper buys."}]
        });
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&a.to_string()),
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
            },
        })
    }
}

struct Fx {
    dir: tempfile::TempDir,
    ws: Arc<FsWorkspace>,
    app: Router,
    project: String,
}

fn trace(n: u8) -> String {
    format!("{n:032x}")
}
fn sid(n: u32) -> String {
    format!("{n:016x}")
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

/// A project whose journey is described (entry `web POST /buy`), whose spans show web -> api in 4
/// traces and web -> ads in 1, whose topology facts are verified, and whose earlier stages are
/// approved.
async fn fx() -> Fx {
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    ws.set_models(Arc::new(FixedModels {
        provider: Arc::new(Answers),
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
            json!({"name": "Buy", "kind": "request_response", "description": "Shopper buys",
                    "business_impact": "Lost orders", "entry_point": "web POST /buy"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    let mut sql = Connection::open(ws.db_path()).unwrap();
    let span = |t: u8, id: u32, parent: Option<u32>, name: &str, kind: u8| -> Value {
        json!({"traceId": trace(t), "spanId": sid(id), "parentSpanId": parent.map(sid).unwrap_or_default(),
               "name": name, "kind": kind, "startTimeUnixNano": "1", "endTimeUnixNano": "2"})
    };
    let (mut web, mut api, mut ads) = (vec![], vec![], vec![]);
    for t in 1..=4u8 {
        let b = u32::from(t) * 100;
        web.push(span(t, b, None, "POST /buy", 2));
        web.push(span(t, b + 1, Some(b), "to api", 3));
        api.push(span(t, b + 2, Some(b + 1), "h", 2));
        if t == 1 {
            web.push(span(t, b + 5, Some(b), "to ads", 3));
            ads.push(span(t, b + 6, Some(b + 5), "h", 2));
        }
    }
    let rs = |n: &str, s: Vec<Value>| json!({"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": n}}]}, "scopeSpans": [{"spans": s}]});
    import_bytes(
        &mut sql,
        json!({"resourceSpans": [rs("web", web), rs("api", api), rs("ads", ads)]})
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
    for f in engine.graph().list_by_status(Status::Proposed).unwrap() {
        let key = match f {
            StoredFact::Node(n) => FactKey::Node(n.id),
            StoredFact::Edge(e) => FactKey::Edge(e.key()),
        };
        // The journey's own facts stay as the journey stage left them (proposed).
        if matches!(&key, FactKey::Node(id) if id.as_str().starts_with("service:") || id.as_str().starts_with("evidence:trace"))
            || matches!(key, FactKey::Edge(_))
        {
            engine.graph().set_status(&key, Status::Verified).unwrap();
        }
    }
    sql.execute(
        "UPDATE stage_runs SET status = 'approved' WHERE run_id = ?1 AND stage IN ('journey','topology','code')",
        [&run],
    )
    .unwrap();
    Fx {
        dir,
        ws,
        app,
        project,
    }
}

fn uri(f: &Fx, rest: &str) -> String {
    format!("/api/projects/{}/{rest}", f.project)
}

fn service<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["service"]["name"] == name)
        .unwrap_or_else(|| panic!("no {name}: {v}"))
}

#[tokio::test]
async fn the_view_ranks_the_journeys_services_with_inputs_and_evidence() {
    let f = fx().await;
    let (s, v) = call(&f.app, "GET", &uri(&f, "service-view"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["entry_point"], "web POST /buy");
    assert_eq!(v["traces"], 4);
    assert_eq!(v["steps"].as_array().unwrap().len(), 1);
    let names: Vec<&str> = v["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["service"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 3);
    let scores: Vec<f64> = v["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["score"].as_f64().unwrap())
        .collect();
    assert!(
        scores.windows(2).all(|w| w[0] >= w[1]),
        "highest first: {scores:?}"
    );
    let api = service(&v, "api");
    assert_eq!(api["label"], "critical");
    assert_eq!(api["overridden"], false);
    assert!(api["label_override"].is_null());
    for k in [
        "share",
        "synchronous",
        "failure_propagates",
        "no_alternative_path",
    ] {
        assert!(api["inputs"][k]["basis"].as_str().unwrap().len() > 3, "{k}");
    }
    assert_eq!(service(&v, "ads")["label"], "not_critical");
    assert_eq!(v["edges"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn there_is_no_view_without_a_journey_or_a_project() {
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws);
    let (_, p) = call(
        &app,
        "POST",
        "/api/projects",
        Some(json!({"name": "Empty"})),
    )
    .await;
    let id = p["id"].as_str().unwrap();
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/api/projects/{id}/service-view"),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&app, "GET", "/api/projects/nope/service-view", None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn an_override_needs_the_stage_run_and_then_changes_the_label_not_the_score() {
    let f = fx().await;
    let put = |label: &str| json!({"label": label, "reason": "Ads pay for the whole site", "actor": "Alex Rivera"});
    let over = uri(&f, "service-view/ads/override");
    // Before the stage has run: 409.
    let (s, e) = call(&f.app, "PUT", &over, Some(put("critical"))).await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    // Run the stage over HTTP.
    let (s, st) = call(&f.app, "POST", &uri(&f, "stages/service_view/start"), None).await;
    assert_eq!(
        (s, st["status"].as_str()),
        (StatusCode::ACCEPTED, Some("awaiting_approval")),
        "{st}"
    );
    let (_, before) = call(&f.app, "GET", &uri(&f, "service-view"), None).await;
    let (s, o) = call(&f.app, "PUT", &over, Some(put("critical"))).await;
    assert_eq!(s, StatusCode::OK, "{o}");
    assert_eq!(o["label"], "critical");
    assert_eq!(o["computed_label"], "not_critical");
    assert_eq!(o["overridden"], true);
    assert_eq!(o["label_override"]["envelope"]["source"], "human");
    assert_eq!(o["label_override"]["reason"], "Ads pay for the whole site");
    assert_eq!(o["label_override"]["actor"], "Alex Rivera");
    assert_eq!(
        o["score"],
        service(&before, "ads")["score"],
        "the score did not move"
    );
    // `service:ads` works too, and the read shows it.
    let (s, _) = call(
        &f.app,
        "PUT",
        &uri(&f, "service-view/service:api/override"),
        Some(put("not_critical")),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (_, v) = call(&f.app, "GET", &uri(&f, "service-view"), None).await;
    assert_eq!(service(&v, "ads")["label"], "critical");
    assert_eq!(service(&v, "api")["label"], "not_critical");
    // Bad input.
    for bad in [
        json!({"label": "critical", "reason": " ", "actor": "A"}),
        json!({"label": "maybe", "reason": "r", "actor": "A"}),
        json!({"label": "critical", "reason": "r", "actor": ""}),
    ] {
        assert_eq!(
            call(&f.app, "PUT", &over, Some(bad)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        call(
            &f.app,
            "PUT",
            &uri(&f, "service-view/billing/override"),
            Some(put("critical"))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let _ = (&f.dir, &f.ws);
}

#[tokio::test]
async fn approving_the_stage_fixes_the_labels_and_the_audit_log_says_who() {
    let f = fx().await;
    call(&f.app, "POST", &uri(&f, "stages/service_view/start"), None).await;
    let body = json!({"label": "critical", "reason": "r", "actor": "Alex Rivera"});
    call(
        &f.app,
        "PUT",
        &uri(&f, "service-view/ads/override"),
        Some(body.clone()),
    )
    .await;
    let (s, st) = call(
        &f.app,
        "POST",
        &uri(&f, "stages/service_view/approve"),
        Some(json!({"approver_name": "Sam", "approver_role": "sre"})),
    )
    .await;
    assert_eq!(
        (s, st["status"].as_str()),
        (StatusCode::OK, Some("approved"))
    );
    let (_, v) = call(&f.app, "GET", &uri(&f, "service-view"), None).await;
    assert_eq!(
        service(&v, "ads")["label_override"]["envelope"]["status"],
        "approved"
    );
    assert_eq!(
        call(
            &f.app,
            "PUT",
            &uri(&f, "service-view/api/override"),
            Some(body)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let c = Connection::open(f.ws.db_path()).unwrap();
    let n: i64 = c
        .query_row("SELECT COUNT(*) FROM audit_log WHERE actor = 'Alex Rivera' AND action = 'override_label'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn the_stage_will_not_run_before_the_code_stage_is_approved() {
    let f = fx().await;
    let c = Connection::open(f.ws.db_path()).unwrap();
    c.execute(
        "UPDATE stage_runs SET status = 'pending' WHERE stage = 'code'",
        [],
    )
    .unwrap();
    let (s, e) = call(&f.app, "POST", &uri(&f, "stages/service_view/start"), None).await;
    assert_eq!(
        (s, e["code"].as_str()),
        (StatusCode::CONFLICT, Some("stage_blocked"))
    );
}
