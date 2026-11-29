//! S8.5 (server side): start a baseline simulation for an approved SLI, read its report, and keep
//! everything labelled synthetic (R8).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::{NodeKind, NodeRecord};
use http_body_util::BodyExt;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use server::workspace::{FsWorkspace, Workspace};
use sre_core::redact::Redactor;
use sre_core::{
    Comparison, Condition, ConditionValue, Confidence, EventSource, EvidenceRef, FactEnvelope,
    GoodEvents, Id, Scalar, Sli, SliScope, Source, Stage, Status, Tenet, Threshold, Timestamp,
    ValidEvents,
};
use tower::ServiceExt;

const SLI: &str = "sli:web.buy.latency";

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
            conditions: vec![
                cond("status_code", Comparison::Neq, Scalar::Text("ERROR".into())),
                cond("duration_ms", Comparison::Lte, Scalar::Number(500.0)),
            ],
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
    app: Router,
    project: String,
}

/// A project with 20 steady 20 ms spans of `web` `POST /buy` and the SLI stored in its graph.
async fn world(sli_status: Status) -> World {
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    let (_, p) = call(&app, "POST", "/api/projects", Some(json!({"name": "Demo"}))).await;
    let project = p["id"].as_str().unwrap().to_owned();
    let conn = Connection::open(ws.db_path()).unwrap();
    for i in 0..20 {
        let end = 1_700_000_000_000_000_000_i64 + i * 1_000_000;
        conn.execute(
            "INSERT INTO spans (trace_id, span_id, parent_span_id, service, name, kind, start_unix_nano, end_unix_nano, status_code, attributes_json) \
             VALUES (?1, ?1, NULL, 'web', 'POST /buy', 'server', ?2, ?3, 'ok', '{}')",
            params![format!("t{i}"), end - 20_000_000, end],
        )
        .unwrap();
    }
    let s = sli(sli_status);
    ws.project_graph(&project)
        .unwrap()
        .upsert_node(&NodeRecord::new(NodeKind::Sli, &s.id, &s).unwrap())
        .unwrap();
    World {
        _dir: dir,
        ws,
        app,
        project,
    }
}

fn start_body() -> Value {
    json!({"sli_id": SLI, "arrival_rate_per_second": 20, "duration_seconds": 2})
}

async fn wait_done(w: &World, id: &str) -> Value {
    let started = Instant::now();
    loop {
        let (s, v) = call(
            &w.app,
            "GET",
            &format!("/api/projects/{}/simulations/{id}", w.project),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        if v["status"] != "running" {
            return v;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "still running: {v}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn a_baseline_runs_in_the_background_and_the_report_is_synthetic_throughout() {
    let w = world(Status::Approved).await;
    let (_, before) = call(&w.app, "GET", &format!("/api/projects/{}", w.project), None).await;
    assert_eq!(before["contains_synthetic_data"], false);

    let uri = format!("/api/projects/{}/simulations", w.project);
    let (s, started) = call(&w.app, "POST", &uri, Some(start_body())).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{started}");
    assert_eq!(started["status"], "running");
    assert_eq!(started["origin"], "synthetic");
    assert!(started["baseline"].is_null());
    assert!(
        started["basis"].as_str().unwrap().contains("20 spans"),
        "{started}"
    );

    let id = started["id"].as_str().unwrap().to_owned();
    let done = wait_done(&w, &id).await;
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(done["origin"], "synthetic");
    let b = &done["baseline"];
    assert_eq!(
        (b["valid"].as_u64(), b["good"].as_u64()),
        (Some(40), Some(40))
    );
    assert_eq!(b["ratio"], 1.0);
    assert!(b["p50_ms"].as_f64().unwrap() <= b["p99_ms"].as_f64().unwrap());
    assert_eq!(b["threshold"]["value"], 500.0);
    assert_eq!(b["threshold_explorer"].as_array().unwrap().len(), 7);
    assert_eq!(
        b["observed"]["valid"], 20,
        "the spans in the store are shown as observed"
    );

    // R8: the project now says it holds synthetic data, and what is stored is labelled so.
    let (_, after) = call(&w.app, "GET", &format!("/api/projects/{}", w.project), None).await;
    assert_eq!(after["contains_synthetic_data"], true);
    let conn = Connection::open(w.ws.db_path()).unwrap();
    let origins: String = conn
        .query_row(
            "SELECT GROUP_CONCAT(DISTINCT origin) FROM sli_buckets WHERE source = ?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(origins, "synthetic");
}

#[tokio::test]
async fn what_cannot_be_started_is_refused_with_its_own_code_and_nothing_is_stored() {
    let w = world(Status::Approved).await;
    let uri = format!("/api/projects/{}/simulations", w.project);
    let post = |b: Value| {
        let (app, uri) = (w.app.clone(), uri.clone());
        async move { call(&app, "POST", &uri, Some(b)).await }
    };

    let (s, e) =
        post(json!({"sli_id": "sli:nope", "arrival_rate_per_second": 10, "duration_seconds": 1}))
            .await;
    assert_eq!(
        (s, e["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );

    let mut off = start_body();
    off["target"] = json!("http://192.0.2.1:80/x");
    let (s, e) = post(off).await;
    assert_eq!(
        (s, e["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("target_not_allowed")),
        "{e}"
    );

    for bad in [
        json!({"sli_id": SLI, "arrival_rate_per_second": 600, "duration_seconds": 1}),
        json!({"sli_id": SLI, "arrival_rate_per_second": 0, "duration_seconds": 1}),
        json!({"sli_id": SLI, "arrival_rate_per_second": 2.5, "duration_seconds": 1}),
        json!({"sli_id": SLI, "arrival_rate_per_second": 10, "duration_seconds": 0}),
        json!({"sli_id": SLI, "arrival_rate_per_second": 10, "duration_seconds": 1, "extra": 1}),
    ] {
        let (s, e) = post(bad.clone()).await;
        assert_eq!(
            (s, e["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("invalid_request")),
            "{bad}: {e}"
        );
    }
    let (_, p) = call(&w.app, "GET", &format!("/api/projects/{}", w.project), None).await;
    assert_eq!(
        p["contains_synthetic_data"], false,
        "no refused request left a simulation behind"
    );
}

#[tokio::test]
async fn an_sli_that_is_not_approved_cannot_be_simulated() {
    let w = world(Status::Proposed).await;
    let (s, e) = call(
        &w.app,
        "POST",
        &format!("/api/projects/{}/simulations", w.project),
        Some(start_body()),
    )
    .await;
    assert_eq!(
        (s, e["code"].as_str()),
        (StatusCode::CONFLICT, Some("sli_not_approved")),
        "{e}"
    );
}

#[tokio::test]
async fn an_unknown_simulation_or_one_of_another_project_is_not_found() {
    let w = world(Status::Approved).await;
    let (s, _) = call(
        &w.app,
        "GET",
        &format!("/api/projects/{}/simulations/nope", w.project),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call(&w.app, "GET", "/api/projects/ghost/simulations/x", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_simulation_the_server_was_stopped_in_the_middle_of_is_reported_failed_after_a_restart() {
    let w = world(Status::Approved).await;
    {
        let c = Connection::open(w.ws.db_path()).unwrap();
        c.execute(
            "INSERT INTO simulations (id, project_id, sli_id, config_json, status, origin, started_at) VALUES ('old', ?1, ?2, '{}', 'running', 'synthetic', 1)",
            params![w.project, SLI],
        )
        .unwrap();
    }
    let dir = w.ws.db_path().parent().unwrap().to_path_buf();
    let ws2 = Arc::new(FsWorkspace::open(&dir).unwrap());
    let app2 = server::app_with_workspace(Arc::new(Redactor::standard()), ws2);
    let (s, v) = call(
        &app2,
        "GET",
        &format!("/api/projects/{}/simulations/old", w.project),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["status"], "failed");
    assert!(v["failure_reason"].as_str().unwrap().contains("stopped"));
}
