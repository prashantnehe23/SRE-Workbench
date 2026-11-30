//! S2.2: the approve and reject endpoints, used by every stage. Real handlers over a real workspace
//! on disk; successes are checked against the OpenAPI schema, errors against the one error shape.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use graph::conformance::{edge, svc};
use graph::{Batch, EdgeKind};
use http_body_util::BodyExt;
use pipeline::gate::readable_facts;
use pipeline::stage::StageStatus;
use serde_json::{Value, json};
use server::workspace::{FsWorkspace, Workspace};
use sre_core::redact::Redactor;
use sre_core::{Stage, Status};
use tempfile::TempDir;
use tower::ServiceExt;

struct Fixture {
    dir: TempDir,
    ws: Arc<FsWorkspace>,
    app: Router,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    let sql = rusqlite::Connection::open(ws.db_path()).unwrap();
    sql.execute(
        "INSERT INTO projects (id, name, created_at) VALUES ('p1', 'demo', 1)",
        [],
    )
    .unwrap();
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    Fixture { dir, ws, app }
}

/// Project p1 with a run whose topology stage is waiting for a person.
fn awaiting(f: &Fixture) -> Arc<pipeline::gate::Gate> {
    let gate = f.ws.project_gate_without_run("p1").unwrap();
    gate.engine()
        .create_run("run1", "p1", "journey:checkout", 1)
        .unwrap();
    let (a, b) = (svc("a"), svc("b"));
    let e = edge(EdgeKind::Calls, &a, &b);
    gate.engine().start("run1", Stage::Topology, 2).unwrap();
    gate.engine()
        .complete(
            "run1",
            Stage::Topology,
            &Batch {
                nodes: vec![a, b],
                edges: vec![e],
            },
            3,
        )
        .unwrap();
    gate
}

fn contract() -> Value {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    serde_yaml_ng::from_str(&std::fs::read_to_string(root.join("api/openapi.yaml")).unwrap())
        .unwrap()
}

fn valid_against(schema_name: &str, instance: &Value) -> Result<(), Vec<String>> {
    let doc = contract();
    let wrapped = json!({"$ref": format!("#/components/schemas/{schema_name}"), "components": doc["components"]});
    let v = jsonschema::validator_for(&wrapped).unwrap();
    let errors: Vec<String> = v.iter_errors(instance).map(|e| e.to_string()).collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

async fn post(app: &Router, uri: &str, body: Option<&str>) -> (StatusCode, Value) {
    let mut req = Request::builder().method("POST").uri(uri);
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_owned())
        }
        None => Body::empty(),
    };
    let response = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

const APPROVE: &str = "/api/projects/p1/stages/topology/approve";
const REJECT: &str = "/api/projects/p1/stages/topology/reject";
const ALEX: &str = r#"{"approver_name":"Alex Rivera","approver_role":"sre","comment":null}"#;

fn assert_error(status: StatusCode, body: &Value, want_status: StatusCode, want_code: &str) {
    assert_eq!(status, want_status, "{body}");
    assert_eq!(body["code"], want_code, "{body}");
    valid_against("Error", body)
        .unwrap_or_else(|e| panic!("not the standard error shape: {e:?}\n{body}"));
}

// ---- success

#[tokio::test]
async fn approving_a_stage_returns_its_new_state_and_makes_its_facts_readable() {
    let f = fixture();
    let gate = awaiting(&f);
    assert!(
        readable_facts(gate.engine().graph().as_ref())
            .unwrap()
            .is_empty()
    );
    let (status, body) = post(&f.app, APPROVE, Some(ALEX)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    valid_against("StageState", &body).unwrap_or_else(|e| panic!("{e:?}\n{body}"));
    assert_eq!(
        (
            body["stage"].as_str(),
            body["run_id"].as_str(),
            body["status"].as_str()
        ),
        (Some("topology"), Some("run1"), Some("approved"))
    );
    assert!(body["updated_at"].is_i64());
    assert_eq!(
        readable_facts(gate.engine().graph().as_ref())
            .unwrap()
            .len(),
        3
    );
    // It was recorded and audited.
    let sql = rusqlite::Connection::open(f.ws.db_path()).unwrap();
    let (name, role): (String, String) = sql
        .query_row(
            "SELECT approver_name, approver_role FROM approvals",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((name.as_str(), role.as_str()), ("Alex Rivera", "sre"));
    let (actor, action): (String, String) = sql
        .query_row("SELECT actor, action FROM audit_log", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(
        (actor.as_str(), action.as_str()),
        ("Alex Rivera", "stage.approve")
    );
}

#[tokio::test]
async fn rejecting_a_stage_returns_it_to_pending_with_its_facts_rejected() {
    let f = fixture();
    let gate = awaiting(&f);
    let body = r#"{"approver_name":"Sam Lee","approver_role":"development","comment":"missing the confirmation page"}"#;
    let (status, out) = post(&f.app, REJECT, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    valid_against("StageState", &out).unwrap_or_else(|e| panic!("{e:?}\n{out}"));
    assert_eq!(out["status"], "pending");
    assert_eq!(
        gate.engine()
            .graph()
            .list_by_status(Status::Rejected)
            .unwrap()
            .len(),
        3
    );
    assert!(
        readable_facts(gate.engine().graph().as_ref())
            .unwrap()
            .is_empty()
    );
    let sql = rusqlite::Connection::open(f.ws.db_path()).unwrap();
    let (decision, comment): (String, Option<String>) = sql
        .query_row("SELECT decision, comment FROM approvals", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(
        (decision.as_str(), comment.as_deref()),
        ("rejected", Some("missing the confirmation page"))
    );
}

#[tokio::test]
async fn the_same_endpoints_serve_every_stage() {
    let f = fixture();
    let gate = awaiting(&f);
    // A second stage in the same run, with its own facts, goes through the same gate.
    let mut c = svc("c");
    c.body["envelope"]["stage"] = "code".into();
    gate.engine().start("run1", Stage::Code, 4).unwrap();
    gate.engine()
        .complete(
            "run1",
            Stage::Code,
            &Batch {
                nodes: vec![c],
                edges: vec![],
            },
            5,
        )
        .unwrap();
    let (s1, _) = post(&f.app, APPROVE, Some(ALEX)).await;
    let (s2, out) = post(&f.app, "/api/projects/p1/stages/code/approve", Some(ALEX)).await;
    assert_eq!((s1, s2), (StatusCode::OK, StatusCode::OK), "{out}");
    assert_eq!(
        gate.engine().status("run1", Stage::Code).unwrap().status,
        StageStatus::Approved
    );
    assert_eq!(
        readable_facts(gate.engine().graph().as_ref())
            .unwrap()
            .len(),
        4
    );
}

// ---- refusals, all in the standard error shape

#[tokio::test]
async fn a_stage_that_is_not_awaiting_approval_is_a_409_illegal_transition() {
    let f = fixture();
    let gate = awaiting(&f);
    let (status, _) = post(&f.app, APPROVE, Some(ALEX)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = post(&f.app, APPROVE, Some(ALEX)).await; // already approved
    assert_error(status, &body, StatusCode::CONFLICT, "illegal_transition");
    let (status, body) = post(&f.app, "/api/projects/p1/stages/fmea/approve", Some(ALEX)).await; // still pending
    assert_error(status, &body, StatusCode::CONFLICT, "illegal_transition");
    assert_eq!(
        gate.engine().status("run1", Stage::Fmea).unwrap().status,
        StageStatus::Pending
    );
    let sql = rusqlite::Connection::open(f.ws.db_path()).unwrap();
    let n: i64 = sql
        .query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "refused decisions are not audited as decisions");
}

#[tokio::test]
async fn unknown_projects_and_projects_without_a_run_are_404() {
    let f = fixture();
    let (status, body) = post(
        &f.app,
        "/api/projects/nope/stages/topology/approve",
        Some(ALEX),
    )
    .await;
    assert_error(status, &body, StatusCode::NOT_FOUND, "not_found");
    // p1 exists but has no run yet.
    let (status, body) = post(&f.app, APPROVE, Some(ALEX)).await;
    assert_error(status, &body, StatusCode::NOT_FOUND, "not_found");
    assert!(body["message"].as_str().unwrap().contains("run"), "{body}");
}

#[tokio::test]
async fn an_unknown_stage_is_a_400_invalid_request() {
    let f = fixture();
    awaiting(&f);
    let (status, body) = post(
        &f.app,
        "/api/projects/p1/stages/nonsense/approve",
        Some(ALEX),
    )
    .await;
    assert_error(status, &body, StatusCode::BAD_REQUEST, "invalid_request");
}

#[tokio::test]
async fn bad_bodies_are_400_invalid_request_with_the_issues_listed() {
    let f = fixture();
    awaiting(&f);
    let cases = [
        ("no body at all", None),
        ("not json", Some("this is not json")),
        (
            "wrong types",
            Some(r#"{"approver_name": 5, "approver_role": "sre", "comment": null}"#),
        ),
        (
            "missing name",
            Some(r#"{"approver_role": "sre", "comment": null}"#),
        ),
        (
            "blank name",
            Some(r#"{"approver_name": "   ", "approver_role": "sre", "comment": null}"#),
        ),
        (
            "unknown role",
            Some(r#"{"approver_name": "Alex", "approver_role": "ceo", "comment": null}"#),
        ),
        (
            "unknown field",
            Some(
                r#"{"approver_name": "Alex", "approver_role": "sre", "comment": null, "force": true}"#,
            ),
        ),
    ];
    for (what, body) in cases {
        let (status, out) = post(&f.app, APPROVE, body).await;
        assert_error(status, &out, StatusCode::BAD_REQUEST, "invalid_request");
        assert!(
            out["detail"]["issues"].is_array()
                && !out["detail"]["issues"].as_array().unwrap().is_empty(),
            "{what}: {out}"
        );
    }
    // None of those changed anything.
    let sql = rusqlite::Connection::open(f.ws.db_path()).unwrap();
    let n: i64 = sql
        .query_row("SELECT COUNT(*) FROM approvals", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn a_project_id_cannot_reach_outside_the_data_directory() {
    let f = fixture();
    for id in ["..%2F..%2Fetc", "a%2Fb", "..", "p1%00x", "p1%20"] {
        let (status, body) = post(
            &f.app,
            &format!("/api/projects/{id}/stages/topology/approve"),
            Some(ALEX),
        )
        .await;
        assert_error(status, &body, StatusCode::NOT_FOUND, "not_found");
    }
    // Nothing was created for any of them, inside or outside the data directory.
    let projects = f.dir.path().join("projects");
    let made: Vec<_> = projects
        .read_dir()
        .map(|d| d.map(|e| e.unwrap().file_name()).collect())
        .unwrap_or_default();
    assert!(made.is_empty(), "directories created for bad ids: {made:?}");
    assert!(
        !f.dir
            .path()
            .join("..")
            .join("etc")
            .join("graph.rl")
            .exists()
    );
}

// ---- startup recovery and wiring

#[test]
fn recovery_at_startup_fails_stages_left_running_by_a_crash() {
    let f = fixture();
    let gate = f.ws.project_gate_without_run("p1").unwrap();
    gate.engine()
        .create_run("run1", "p1", "journey:checkout", 1)
        .unwrap();
    gate.engine().start("run1", Stage::Topology, 2).unwrap(); // the process "dies" here
    drop(gate);
    let recovered = f.ws.recover_all(10).unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(
        (recovered[0].0.as_str(), recovered[0].1.stage),
        ("p1", Stage::Topology)
    );
    let gate = f.ws.project_gate_without_run("p1").unwrap();
    let s = gate.engine().status("run1", Stage::Topology).unwrap();
    assert_eq!(
        (s.status, s.failure_reason.as_deref()),
        (StageStatus::Failed, Some("interrupted"))
    );
}

#[test]
fn main_recovers_before_it_starts_listening_and_uses_the_workspace() {
    let main = include_str!("../src/main.rs");
    // `startup_shared` opens the workspace, recovers and builds the app; `main` must call it first.
    let startup = main
        .find("server::startup_shared(")
        .expect("main must call startup, which recovers");
    let listen = main.find("server::bind(").expect("main must bind");
    assert!(
        startup < listen,
        "recovery must happen before the listener binds"
    );
    assert!(
        !main.contains("server::app("),
        "main must not use the key-blind app()"
    );
}

#[tokio::test]
async fn the_trait_object_is_what_the_server_holds() {
    // The server only needs the Workspace trait, so a test (or a later store) can supply another.
    let f = fixture();
    let ws: Arc<dyn Workspace> = f.ws.clone();
    assert!(ws.project_gate("p1").is_err(), "p1 has no run yet");
}

#[tokio::test]
async fn even_a_project_row_with_a_path_like_id_cannot_make_the_server_touch_other_folders() {
    // Defence in depth: the id rules hold even if the database somehow contains such a row.
    let f = fixture();
    let sql = rusqlite::Connection::open(f.ws.db_path()).unwrap();
    sql.execute(
        "INSERT INTO projects (id, name, created_at) VALUES ('x/../../escape', 'bad', 1)",
        [],
    )
    .unwrap();
    let (status, body) = post(
        &f.app,
        "/api/projects/x%2F..%2F..%2Fescape/stages/topology/approve",
        Some(ALEX),
    )
    .await;
    assert_error(status, &body, StatusCode::NOT_FOUND, "not_found");
    assert!(
        !f.dir.path().join("projects").exists()
            || f.dir
                .path()
                .join("projects")
                .read_dir()
                .unwrap()
                .next()
                .is_none()
    );
    assert!(!f.dir.path().parent().unwrap().join("escape").exists());
    // And startup recovery skips a row like that instead of opening it.
    assert!(f.ws.recover_all(5).unwrap().is_empty());
    assert!(!f.dir.path().join("projects").join("x").exists());
}

// ---- several projects in one data directory

fn add_project(f: &Fixture, id: &str) {
    let sql = rusqlite::Connection::open(f.ws.db_path()).unwrap();
    sql.execute(
        "INSERT INTO projects (id, name, created_at) VALUES (?1, ?1, 1)",
        [id],
    )
    .unwrap();
}

/// Project `id` with a topology stage waiting for approval. Every project uses the same fact ids.
fn awaiting_project(f: &Fixture, id: &str) -> Arc<pipeline::gate::Gate> {
    let gate = f.ws.project_gate_without_run(id).unwrap();
    let run = format!("run-{id}");
    gate.engine()
        .create_run(&run, id, "journey:checkout", 1)
        .unwrap();
    gate.engine().start(&run, Stage::Topology, 2).unwrap();
    let (a, b) = (svc("a"), svc("b"));
    let e = edge(EdgeKind::Calls, &a, &b);
    gate.engine()
        .complete(
            &run,
            Stage::Topology,
            &Batch {
                nodes: vec![a, b],
                edges: vec![e],
            },
            3,
        )
        .unwrap();
    gate
}

#[tokio::test]
async fn a_decision_in_one_project_leaves_the_other_alone() {
    let f = fixture();
    add_project(&f, "p2");
    let g1 = awaiting_project(&f, "p1");
    let g2 = awaiting_project(&f, "p2");
    let (status, body) = post(&f.app, APPROVE, Some(ALEX)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["run_id"], "run-p1");
    assert_eq!(
        g1.engine()
            .graph()
            .list_by_status(Status::Approved)
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        g2.engine()
            .status("run-p2", Stage::Topology)
            .unwrap()
            .status,
        StageStatus::AwaitingApproval
    );
    assert_eq!(
        g2.engine()
            .graph()
            .list_by_status(Status::Proposed)
            .unwrap()
            .len(),
        3,
        "p2's facts are its own"
    );
    assert!(
        readable_facts(g2.engine().graph().as_ref())
            .unwrap()
            .is_empty()
    );
    // And a rejection in p2 does not reach p1.
    let (status, _) = post(
        &f.app,
        "/api/projects/p2/stages/topology/reject",
        Some(ALEX),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        g2.engine()
            .graph()
            .list_by_status(Status::Rejected)
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        g1.engine()
            .graph()
            .list_by_status(Status::Approved)
            .unwrap()
            .len(),
        3,
        "p1's approval stands"
    );
}

/// A stage that was running when the process died, with its facts already in the graph.
fn crash_left_running(f: &Fixture, id: &str) -> Arc<pipeline::gate::Gate> {
    let gate = f.ws.project_gate_without_run(id).unwrap();
    let run = format!("run-{id}");
    gate.engine()
        .create_run(&run, id, "journey:checkout", 1)
        .unwrap();
    gate.engine().start(&run, Stage::Topology, 2).unwrap();
    let (a, b) = (svc("a"), svc("b"));
    let e = edge(EdgeKind::Calls, &a, &b);
    gate.engine()
        .graph()
        .upsert_batch(&Batch {
            nodes: vec![a, b],
            edges: vec![e],
        })
        .unwrap();
    let intent = r#"{"nodes":["service:a","service:b"],"edges":[{"kind":"CALLS","from":"service:a","to":"service:b"}]}"#;
    rusqlite::Connection::open(f.ws.db_path())
        .unwrap()
        .execute(
            "UPDATE stage_runs SET output_json = ?1 WHERE run_id = ?2",
            [intent, &run],
        )
        .unwrap();
    gate
}

#[tokio::test]
async fn startup_recovery_cleans_up_each_projects_own_graph() {
    let f = fixture();
    add_project(&f, "p2");
    let g1 = awaiting_project(&f, "p1"); // p1 is fine and waiting
    let g2 = crash_left_running(&f, "p2"); // p2 died mid-stage
    let recovered = f.ws.recover_all(10).unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].0, "p2");
    // p2's facts were rejected in p2's graph, not somewhere else...
    assert_eq!(
        g2.engine()
            .graph()
            .list_by_status(Status::Rejected)
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        g2.engine()
            .graph()
            .list_by_status(Status::Proposed)
            .unwrap()
            .len(),
        0
    );
    // ...and p1, which shares the same fact ids, is untouched.
    assert_eq!(
        g1.engine()
            .graph()
            .list_by_status(Status::Proposed)
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        g1.engine()
            .status("run-p1", Stage::Topology)
            .unwrap()
            .status,
        StageStatus::AwaitingApproval
    );
    assert_eq!(
        g2.engine()
            .status("run-p2", Stage::Topology)
            .unwrap()
            .status,
        StageStatus::Failed
    );
}

#[tokio::test]
async fn startup_recovers_before_it_hands_back_the_app() {
    let f = fixture();
    let g = crash_left_running(&f, "p1");
    let data_dir = f.dir.path().to_path_buf();
    let db = f.ws.db_path().to_path_buf();
    drop((g, f.app, f.ws));
    let keys = llm::config::ProviderKeys::from_env(|_| None);
    let (app, recovered) = server::startup(&data_dir, &keys, 99).unwrap();
    assert_eq!(recovered.len(), 1);
    let sql = rusqlite::Connection::open(db).unwrap();
    let (status, reason): (String, Option<String>) = sql
        .query_row("SELECT status, failure_reason FROM stage_runs WHERE run_id = 'run-p1' AND stage = 'topology'", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!(
        (status.as_str(), reason.as_deref()),
        ("failed", Some("interrupted"))
    );
    // The app it returns serves the project that was recovered.
    let (code, body) = post(&app, APPROVE, Some(ALEX)).await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}"); // a failed stage is not awaiting approval
}

/// The redactor of a configured key, with no model behind it: enough for the decision endpoints.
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

/// R12 (found by S12.1): a configured key typed into an approver's name or comment is removed before
/// the decision is stored in `approvals` and `audit_log`. The key matches no built-in pattern, so only
/// the redactor that knows the configured keys can remove it.
#[tokio::test]
async fn a_configured_key_typed_into_a_decision_is_not_stored() {
    const KEY: &str = "plainKEYnoPattern7Q4xZ9";
    assert_eq!(Redactor::standard().redact(KEY), KEY);
    let f = fixture();
    f.ws.set_models(Arc::new(KeyedRedactor(
        Redactor::standard().with_secret(KEY),
    )))
    .unwrap();
    awaiting(&f);
    let body = json!({"approver_name": format!("Alex {KEY}"), "approver_role": "sre",
                      "comment": format!("looks fine {KEY}")})
    .to_string();
    let (status, out) = post(&f.app, APPROVE, Some(&body)).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let sql = rusqlite::Connection::open(f.ws.db_path()).unwrap();
    let approval: String = sql
        .query_row(
            "SELECT approver_name || '|' || COALESCE(comment, '') FROM approvals",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let audit: String = sql
        .query_row(
            "SELECT actor || '|' || COALESCE(before_json, '') || '|' || COALESCE(after_json, '') FROM audit_log",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(approval.contains("looks fine"), "{approval}");
    assert!(!approval.contains(KEY), "{approval}");
    assert!(!audit.contains(KEY), "{audit}");
}
