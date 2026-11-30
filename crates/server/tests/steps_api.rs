//! S13.2 over HTTP: `listSteps` and `approveStep`, with answers checked against the contract's schemas.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::conformance::svc;
use graph::{Batch, FactKey};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use server::workspace::{FsWorkspace, Workspace};
use sre_core::redact::Redactor;
use sre_core::{Id, Stage, Status};
use tower::ServiceExt;

fn contract() -> Value {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    serde_yaml_ng::from_str(&std::fs::read_to_string(root.join("api/openapi.yaml")).unwrap())
        .unwrap()
}

fn valid(schema: &str, v: &Value) {
    let doc = contract();
    let wrapped =
        json!({"$ref": format!("#/components/schemas/{schema}"), "components": doc["components"]});
    let validator = jsonschema::validator_for(&wrapped).unwrap();
    let errors: Vec<String> = validator.iter_errors(v).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "{errors:?}\n{v}");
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

struct Fx {
    _dir: tempfile::TempDir,
    ws: Arc<FsWorkspace>,
    app: Router,
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    rusqlite::Connection::open(ws.db_path())
        .unwrap()
        .execute(
            "INSERT INTO projects (id, name, created_at) VALUES ('p1', 'demo', 1)",
            [],
        )
        .unwrap();
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    Fx { _dir: dir, ws, app }
}

impl Fx {
    /// Start the run and bring a stage to `awaiting_approval` with one service, verified unless asked.
    fn waiting(&self, stage: Stage, service: &str, status: Status) {
        self.waiting_with(stage, svc(service), status);
    }

    /// The same with any fact: a rule is one a person can clear on screen, so it blocks the gate.
    fn waiting_with(&self, stage: Stage, mut n: graph::NodeRecord, status: Status) {
        let gate = match self.ws.project_gate("p1") {
            Ok((g, _)) => g,
            Err(_) => {
                let g = self.ws.project_gate_without_run("p1").unwrap();
                g.engine()
                    .create_run("run1", "p1", "journey:p1", 1)
                    .unwrap();
                g
            }
        };
        let (_, run) = self.ws.project_gate("p1").unwrap();
        let e = gate.engine();
        n.body["envelope"]["stage"] = serde_json::to_value(stage).unwrap();
        let id = n.id.clone();
        e.start(&run, stage, 2).unwrap();
        e.complete(
            &run,
            stage,
            &Batch {
                nodes: vec![n],
                edges: vec![],
            },
            3,
        )
        .unwrap();
        if status != Status::Proposed {
            e.graph().set_status(&FactKey::Node(id), status).unwrap();
        }
    }
}

const ALEX: &str = r#"{"approver_name": "Alex Rivera", "approver_role": "sre", "comment": "fine"}"#;

#[tokio::test]
async fn a_project_with_no_run_lists_five_gates_that_say_what_comes_first() {
    let f = fx();
    let (s, v) = call(&f.app, "GET", "/api/projects/p1/steps", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    valid("StepGateList", &v);
    let steps: Vec<&str> = v["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["step"].as_str().unwrap())
        .collect();
    assert_eq!(steps, ["journey", "topology", "fmea", "sli", "slo"]);
    assert_eq!(
        v["steps"][0]["blockers"][0]["message"],
        "The journey stage has not run yet."
    );
    assert_eq!(v["steps"][1]["blockers"][0]["code"], "previous_gate");
    let (s, _) = call(&f.app, "GET", "/api/projects/ghost/steps", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_blocker_refuses_the_approval_with_its_reason_and_records_nothing() {
    let f = fx();
    let mut rule = svc("r");
    rule.kind = graph::NodeKind::Rule;
    rule.id = Id::new("rule:r").unwrap();
    f.waiting_with(Stage::Journey, rule, Status::Proposed);
    let (_, v) = call(&f.app, "GET", "/api/projects/p1/steps", None).await;
    valid("StepGateList", &v);
    let journey = &v["steps"][0];
    assert_eq!(journey["approvable"], false);
    assert_eq!(
        journey["blockers"][0]["message"],
        "1 rule is still proposed: edit or reject it first."
    );
    let body: Value = serde_json::from_str(ALEX).unwrap();
    let (s, e) = call(
        &f.app,
        "POST",
        "/api/projects/p1/steps/journey/approve",
        Some(body),
    )
    .await;
    assert_eq!(
        (s, e["code"].as_str()),
        (StatusCode::CONFLICT, Some("gate_blocked")),
        "{e}"
    );
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("1 rule is still proposed")
    );
    let n: i64 = rusqlite::Connection::open(f.ws.db_path())
        .unwrap()
        .query_row("SELECT COUNT(*) FROM approvals", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn approving_a_step_records_the_named_person_and_answers_the_new_gate() {
    let f = fx();
    f.waiting(Stage::Journey, "j", Status::Verified);
    let body: Value = serde_json::from_str(ALEX).unwrap();
    let (s, v) = call(
        &f.app,
        "POST",
        "/api/projects/p1/steps/journey/approve",
        Some(body.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    valid("StepGate", &v);
    assert_eq!(v["passed"], true);
    let (name, comment): (String, String) = rusqlite::Connection::open(f.ws.db_path())
        .unwrap()
        .query_row("SELECT approver_name, comment FROM approvals", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((name.as_str(), comment.as_str()), ("Alex Rivera", "fine"));
    assert_eq!(
        f.ws.project_graph("p1")
            .unwrap()
            .get_node(&Id::new("service:j").unwrap())
            .unwrap()
            .unwrap()
            .status,
        Status::Approved
    );
}

#[tokio::test]
async fn a_gate_before_the_previous_one_is_refused_with_the_servers_message() {
    let f = fx();
    f.waiting(Stage::Journey, "j", Status::Verified);
    let body: Value = serde_json::from_str(ALEX).unwrap();
    let (s, e) = call(
        &f.app,
        "POST",
        "/api/projects/p1/steps/fmea/approve",
        Some(body),
    )
    .await;
    assert_eq!(
        (s, e["code"].as_str()),
        (StatusCode::CONFLICT, Some("stage_blocked")),
        "{e}"
    );
    assert_eq!(e["message"], "Gate 1 (Topology) must be passed first.");
}

#[tokio::test]
async fn bad_requests_are_400() {
    let f = fx();
    let (s, _) = call(
        &f.app,
        "POST",
        "/api/projects/p1/steps/ingest/approve",
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    f.waiting(Stage::Journey, "j", Status::Verified);
    let (s, _) = call(
        &f.app,
        "POST",
        "/api/projects/p1/steps/journey/approve",
        Some(json!({"approver_name": " ", "approver_role": "sre", "comment": null})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

/// The redactor of a configured key, with no model behind it.
struct KeyedRedactor(Redactor);

impl server::models::Models for KeyedRedactor {
    fn for_stage(
        &self,
        _engine: &Arc<pipeline::stage::StageEngine>,
        _run_id: &str,
        _stage: Stage,
    ) -> Result<server::models::StageModel, server::models::ModelsError> {
        Err(server::models::ModelsError("no model in this test".into()))
    }
    fn redactor(&self) -> Redactor {
        self.0.clone()
    }
}

/// R12: a configured key typed into the approver's name or comment never reaches `approvals`,
/// `audit_log` or the response. The key matches no built-in pattern.
#[tokio::test]
async fn a_configured_key_typed_into_a_step_approval_is_not_stored() {
    const KEY: &str = "plainKEYnoPattern7Q4xZ9";
    assert_eq!(Redactor::standard().redact(KEY), KEY);
    let f = fx();
    f.ws.set_models(Arc::new(KeyedRedactor(
        Redactor::standard().with_secret(KEY),
    )))
    .unwrap();
    f.waiting(Stage::Journey, "j", Status::Verified);
    let body = json!({"approver_name": format!("Alex {KEY}"), "approver_role": "sre", "comment": format!("fine {KEY}")});
    let (s, v) = call(
        &f.app,
        "POST",
        "/api/projects/p1/steps/journey/approve",
        Some(body),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(!v.to_string().contains(KEY));
    let sql = rusqlite::Connection::open(f.ws.db_path()).unwrap();
    let approval: String = sql
        .query_row(
            "SELECT approver_name || '|' || COALESCE(comment, '') FROM approvals",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        approval.starts_with("Alex") && approval.contains("fine"),
        "{approval}"
    );
    assert!(!approval.contains(KEY), "{approval}");
    let audit: String = sql
        .query_row(
            "SELECT group_concat(actor || '|' || COALESCE(before_json, '') || '|' || COALESCE(after_json, ''), ';') FROM audit_log",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!audit.contains(KEY), "{audit}");
}

/// A proposed fact nobody can clear on screen (here a service) is a warning: the gate stays
/// approvable and approving accepts it as it stands (owner decision, 30 Nov 2026).
#[tokio::test]
async fn an_unclearable_proposed_fact_is_a_warning_over_http() {
    let f = fx();
    f.waiting(Stage::Journey, "j", Status::Proposed);
    let (_, v) = call(&f.app, "GET", "/api/projects/p1/steps", None).await;
    valid("StepGateList", &v);
    let journey = &v["steps"][0];
    assert_eq!(journey["approvable"], true, "{journey}");
    assert_eq!(journey["blockers"], json!([]));
    assert_eq!(journey["warnings"][0]["code"], "unchecked_facts");
    let body: Value = serde_json::from_str(ALEX).unwrap();
    let (s, after) = call(
        &f.app,
        "POST",
        "/api/projects/p1/steps/journey/approve",
        Some(body),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{after}");
    assert_eq!(after["passed"], true);
}
