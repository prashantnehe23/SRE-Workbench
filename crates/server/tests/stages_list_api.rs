//! `listStages`: where every one of the nine stages stands in the project's current run. The UI's
//! stage menu and every screen's edit and approve controls depend on it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::Batch;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use server::workspace::{FsWorkspace, Workspace};
use sre_core::Stage;
use sre_core::redact::Redactor;
use tower::ServiceExt;

const ORDER: [&str; 9] = [
    "journey",
    "topology",
    "code",
    "service_view",
    "fmea",
    "sli",
    "baseline",
    "slo",
    "dashboard",
];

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

async fn project() -> (tempfile::TempDir, Arc<FsWorkspace>, Router, String) {
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    let (_, p) = call(&app, "POST", "/api/projects", Some(json!({"name": "Demo"}))).await;
    let id = p["id"].as_str().unwrap().to_owned();
    (dir, ws, app, id)
}

fn names(v: &Value) -> Vec<&str> {
    v["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["stage"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_project_with_no_run_yet_has_nine_pending_stages() {
    let (_d, _ws, app, id) = project().await;
    let (s, v) = call(&app, "GET", &format!("/api/projects/{id}/stages"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(names(&v), ORDER);
    for st in v["stages"].as_array().unwrap() {
        assert_eq!(st["status"], "pending");
        assert!(
            st["run_id"].is_null() && st["failure_reason"].is_null() && st["updated_at"].is_null()
        );
    }
}

#[tokio::test]
async fn each_stage_shows_where_it_really_stands_in_the_current_run() {
    let (_d, ws, app, id) = project().await;
    let (gate, run) = ws
        .project_gate_for_journey(&id, 1)
        .map(|(g, r, _)| (g, r))
        .unwrap();
    let engine = gate.engine();
    // Journey: run and finished, so it awaits approval. Topology: run and failed.
    engine.start(&run, Stage::Journey, 10).unwrap();
    engine
        .complete(&run, Stage::Journey, &Batch::default(), 11)
        .unwrap();
    engine.ensure_can_start(&run, Stage::Topology).ok();
    let sql = rusqlite::Connection::open(ws.db_path()).unwrap();
    sql.execute(
        "UPDATE stage_runs SET status = 'approved' WHERE run_id = ?1 AND stage = 'journey'",
        [&run],
    )
    .unwrap();
    engine.start(&run, Stage::Topology, 20).unwrap();
    engine.fail(&run, Stage::Topology, "cost_cap", 21).unwrap();

    let (s, v) = call(&app, "GET", &format!("/api/projects/{id}/stages"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(names(&v), ORDER);
    let at = |i: usize| &v["stages"][i];
    assert_eq!(at(0)["status"], "approved");
    assert_eq!(at(0)["run_id"], run.as_str());
    assert_eq!(at(1)["status"], "failed");
    assert_eq!(at(1)["failure_reason"], "cost_cap");
    assert_eq!(at(1)["updated_at"], 21);
    for i in 2..9 {
        assert_eq!(at(i)["status"], "pending", "{}", at(i));
        assert_eq!(at(i)["run_id"], run.as_str());
    }
}

#[tokio::test]
async fn an_unknown_project_is_not_found() {
    let (_d, _ws, app, _id) = project().await;
    let (s, v) = call(&app, "GET", "/api/projects/ghost/stages", None).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
}
