//! S1.1 (server side): projects can be created, the journey is described through the API with a
//! model the server was given, steps come back `proposed` with `source = llm`, an edit makes a step
//! `human`, and nothing works without a model.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use llm::config::ProviderId;
use llm::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};
use serde_json::{Value, json};
use server::models::{EnvModels, FixedModels};
use server::workspace::FsWorkspace;
use sre_core::redact::Redactor;
use tower::ServiceExt;

struct Answers(String);
impl Provider for Answers {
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

fn answer() -> String {
    json!({
        "journey": {"name": "x", "kind": "request_response", "description": "x", "business_impact": "x", "entry_point": "x"},
        "steps": [
            {"position": 1, "name": "Review cart", "description": "The shopper sees the items."},
            {"position": 2, "name": "Place order", "description": "The shopper submits."},
            {"position": 3, "name": "Payment", "description": "The card is charged."}
        ]
    })
    .to_string()
}

struct Fx {
    _dir: tempfile::TempDir,
    ws: Arc<FsWorkspace>,
    app: Router,
}

fn fx(with_model: bool) -> Fx {
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    if with_model {
        ws.set_models(Arc::new(FixedModels {
            provider: Arc::new(Answers(answer())),
            model: "m".into(),
        }))
        .unwrap();
    }
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    Fx { _dir: dir, ws, app }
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

fn description() -> Value {
    json!({
        "name": "Checkout and payment",
        "kind": "request_response",
        "description": "Shopper pays for the cart at checkout.",
        "business_impact": "Failed payments are lost orders.",
        "entry_point": "frontend POST /api/checkout"
    })
}

async fn project(app: &Router) -> String {
    let (s, p) = call(app, "POST", "/api/projects", Some(json!({"name": "Demo"}))).await;
    assert_eq!(s, StatusCode::CREATED, "{p}");
    p["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn projects_are_created_listed_and_read() {
    let f = fx(true);
    let (s, l) = call(&f.app, "GET", "/api/projects", None).await;
    assert_eq!(
        (s, l["projects"].as_array().unwrap().len()),
        (StatusCode::OK, 0)
    );
    let a = project(&f.app).await;
    let b = project(&f.app).await;
    assert_ne!(a, b);
    let (_, l) = call(&f.app, "GET", "/api/projects", None).await;
    assert_eq!(l["projects"].as_array().unwrap().len(), 2);
    let (s, p) = call(&f.app, "GET", &format!("/api/projects/{a}"), None).await;
    assert_eq!((s, p["name"].as_str()), (StatusCode::OK, Some("Demo")));
    assert_eq!(p["contains_synthetic_data"], false);
    assert_eq!(
        call(&f.app, "GET", "/api/projects/nope", None).await.0,
        StatusCode::NOT_FOUND
    );
    for bad in [
        json!({"name": " "}),
        json!({}),
        json!({"name": "x", "extra": 1}),
    ] {
        let (s, e) = call(&f.app, "POST", "/api/projects", Some(bad)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    }
}

#[tokio::test]
async fn describing_a_journey_returns_proposed_steps_from_the_model() {
    let f = fx(true);
    let p = project(&f.app).await;
    let uri = format!("/api/projects/{p}/journey");
    assert_eq!(
        call(&f.app, "GET", &uri, None).await.0,
        StatusCode::NOT_FOUND
    );
    let (s, v) = call(&f.app, "PUT", &uri, Some(description())).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["journey"]["name"], "Checkout and payment");
    assert_eq!(v["journey"]["envelope"]["source"], "human");
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 3);
    for (i, st) in steps.iter().enumerate() {
        assert_eq!(st["position"], i + 1);
        assert_eq!(st["envelope"]["source"], "llm");
        assert_eq!(st["envelope"]["status"], "proposed");
    }
    // Reading it back gives the same.
    let (s, g) = call(&f.app, "GET", &uri, None).await;
    assert_eq!((s, &g), (StatusCode::OK, &v));
    // Describing again replaces, not duplicates.
    let (_, again) = call(&f.app, "PUT", &uri, Some(description())).await;
    assert_eq!(again["steps"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn a_form_with_a_missing_part_is_a_400_and_a_bad_kind_too() {
    let f = fx(true);
    let p = project(&f.app).await;
    let uri = format!("/api/projects/{p}/journey");
    let mut blank = description();
    blank["name"] = json!("  ");
    assert_eq!(
        call(&f.app, "PUT", &uri, Some(blank)).await.0,
        StatusCode::BAD_REQUEST
    );
    let mut kind = description();
    kind["kind"] = json!("batch");
    assert_eq!(
        call(&f.app, "PUT", &uri, Some(kind)).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &f.app,
            "PUT",
            "/api/projects/nope/journey",
            Some(description())
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn without_a_model_the_answer_is_503_and_says_how_to_fix_it() {
    let f = fx(false);
    let p = project(&f.app).await;
    let (s, e) = call(
        &f.app,
        "PUT",
        &format!("/api/projects/{p}/journey"),
        Some(description()),
    )
    .await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(e["code"], "model_not_configured");
    assert!(e["message"].as_str().unwrap().contains("OPENAI_API_KEY"));
}

#[tokio::test]
async fn editing_a_step_makes_it_human_and_stops_once_the_stage_is_approved() {
    let f = fx(true);
    let p = project(&f.app).await;
    call(
        &f.app,
        "PUT",
        &format!("/api/projects/{p}/journey"),
        Some(description()),
    )
    .await;
    let step = format!("/api/projects/{p}/journey/steps/3");
    let body = json!({"name": "Pay by card", "description": "The card is charged.", "actor": "Alex Rivera"});
    let (s, st) = call(&f.app, "PATCH", &step, Some(body.clone())).await;
    assert_eq!(s, StatusCode::OK, "{st}");
    assert_eq!(st["name"], "Pay by card");
    assert_eq!(st["envelope"]["source"], "human");
    assert_eq!(st["envelope"]["status"], "proposed");
    let (_, v) = call(&f.app, "GET", &format!("/api/projects/{p}/journey"), None).await;
    assert_eq!(v["steps"][2]["name"], "Pay by card");
    assert_eq!(v["steps"][0]["envelope"]["source"], "llm");
    // Bad input and unknown step.
    let (s, _) = call(
        &f.app,
        "PATCH",
        &step,
        Some(json!({"name": "", "description": "x", "actor": "A"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = call(
        &f.app,
        "PATCH",
        &format!("/api/projects/{p}/journey/steps/9"),
        Some(body.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = call(
        &f.app,
        "PATCH",
        &format!("/api/projects/{p}/journey/steps/abc"),
        Some(body.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // Approve the stage: edits are now refused with 409.
    let (s, _) = call(
        &f.app,
        "POST",
        &format!("/api/projects/{p}/stages/journey/approve"),
        Some(json!({"approver_name": "Sam", "approver_role": "sre"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = call(&f.app, "PATCH", &step, Some(body)).await;
    assert_eq!(s, StatusCode::CONFLICT);
    // And so is describing again.
    let (s, _) = call(
        &f.app,
        "PUT",
        &format!("/api/projects/{p}/journey"),
        Some(description()),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let _ = &f.ws;
}

#[test]
fn env_models_need_a_key_and_a_well_formed_model_setting() {
    use llm::config::ProviderKeys;
    let none = ProviderKeys::from_env(|_| None);
    assert!(EnvModels::new(none, None).unwrap().is_none());
    let key =
        |n: &str| (n == "OPENAI_API_KEY").then(|| "sk-test-abcdefghijklmnopqrstuvwxyz".to_owned());
    assert!(
        EnvModels::new(ProviderKeys::from_env(key), None)
            .unwrap()
            .is_some()
    );
    assert!(EnvModels::new(ProviderKeys::from_env(key), Some("gpt-4o")).is_err());
    assert!(EnvModels::new(ProviderKeys::from_env(key), Some("acme/x")).is_err());
    assert!(EnvModels::new(ProviderKeys::from_env(key), Some("openai/")).is_err());
    assert!(
        EnvModels::new(ProviderKeys::from_env(key), Some("openai/gpt-4o"))
            .unwrap()
            .is_some()
    );
}

const KEY: &str = "sk-test-abcdefghijklmnopqrstuvwxyz0123456789";

/// Models whose redactor knows a (fake) configured key, as `EnvModels` does.
struct KeyAware(Arc<dyn Provider>);
impl server::models::Models for KeyAware {
    fn for_stage(
        &self,
        _: &Arc<pipeline::stage::StageEngine>,
        _: &str,
        _: sre_core::Stage,
    ) -> Result<server::models::StageModel, server::models::ModelsError> {
        Ok(server::models::StageModel {
            provider: self.0.clone(),
            model: "m".into(),
        })
    }
    fn redactor(&self) -> Redactor {
        llm::config::ProviderKeys::from_env(|n| (n == "OPENAI_API_KEY").then(|| KEY.to_owned()))
            .redactor()
    }
}

fn fx_with(models: Arc<dyn server::models::Models>) -> Fx {
    let f = fx(false);
    f.ws.set_models(models).unwrap();
    f
}

#[tokio::test]
async fn a_configured_key_never_comes_back_in_a_step_or_an_edit() {
    // The model's answer carries the key; so does the person's edit.
    let leaky = json!({
        "journey": {"name": "x", "kind": "request_response", "description": "x", "business_impact": "x", "entry_point": "x"},
        "steps": [{"position": 1, "name": "Pay", "description": format!("uses {KEY}")}]
    })
    .to_string();
    let f = fx_with(Arc::new(KeyAware(Arc::new(Answers(leaky)))));
    let p = project(&f.app).await;
    let (s, v) = call(
        &f.app,
        "PUT",
        &format!("/api/projects/{p}/journey"),
        Some(description()),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(!v.to_string().contains(KEY));
    let (s, st) = call(
        &f.app,
        "PATCH",
        &format!("/api/projects/{p}/journey/steps/1"),
        Some(json!({"name": "Pay", "description": format!("now {KEY}"), "actor": format!("me {KEY}")})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(!st.to_string().contains(KEY));
    let (_, g) = call(&f.app, "GET", &format!("/api/projects/{p}/journey"), None).await;
    assert!(!g.to_string().contains(KEY));
    // Nor is it in the audit log.
    let c = rusqlite::Connection::open(f._dir.path().join("workbench.db")).unwrap();
    let leaked: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM audit_log WHERE actor LIKE ?1 OR before_json LIKE ?1 OR after_json LIKE ?1",
            [format!("%{KEY}%")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leaked, 0);
}

#[tokio::test]
async fn the_cost_cap_is_a_409_and_an_unusable_answer_is_a_502_without_the_key() {
    struct Capped;
    impl Provider for Capped {
        fn id(&self) -> ProviderId {
            ProviderId::OpenAi
        }
        fn supports_json_schema(&self) -> bool {
            true
        }
        fn chat(&self, _: &ChatRequest) -> Result<ChatResponse, ProviderError> {
            Err(ProviderError::CostCap {
                spent: 5.0,
                cap: 5.0,
            })
        }
    }
    let f = fx_with(Arc::new(KeyAware(Arc::new(Capped))));
    let p = project(&f.app).await;
    let (s, e) = call(
        &f.app,
        "PUT",
        &format!("/api/projects/{p}/journey"),
        Some(description()),
    )
    .await;
    assert_eq!(
        (s, e["code"].as_str()),
        (StatusCode::CONFLICT, Some("cost_cap"))
    );

    let f = fx_with(Arc::new(KeyAware(Arc::new(Answers(format!(
        "not json {KEY}"
    ))))));
    let p = project(&f.app).await;
    let (s, e) = call(
        &f.app,
        "PUT",
        &format!("/api/projects/{p}/journey"),
        Some(description()),
    )
    .await;
    assert_eq!(
        (s, e["code"].as_str()),
        (StatusCode::BAD_GATEWAY, Some("model_output_invalid"))
    );
    assert!(!e.to_string().contains(KEY));
}

#[test]
fn env_models_choose_the_provider_and_model_they_are_told_to() {
    use llm::config::ProviderKeys;
    let both = |n: &str| Some(format!("sk-test-{n}-abcdefghijklmnopqrstuvwxyz0123456789"));
    let name = |m: &EnvModels| {
        (
            m.default_choice().provider,
            m.default_choice().model.clone(),
        )
    };
    let m = EnvModels::new(ProviderKeys::from_env(both), None)
        .unwrap()
        .unwrap();
    assert_eq!(name(&m), (ProviderId::OpenAi, "gpt-4o-mini".to_owned()));
    let m = EnvModels::new(
        ProviderKeys::from_env(both),
        Some("Mistral/mistral-large-latest"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        name(&m),
        (ProviderId::Mistral, "mistral-large-latest".to_owned())
    );
}

// ---- S1.2: approve the journey ----

#[tokio::test]
async fn the_journey_approval_records_who_in_what_role_when_and_why() {
    let f = fx(true);
    let p = project(&f.app).await;
    call(
        &f.app,
        "PUT",
        &format!("/api/projects/{p}/journey"),
        Some(description()),
    )
    .await;
    let (s, st) = call(
        &f.app,
        "POST",
        &format!("/api/projects/{p}/stages/journey/approve"),
        Some(json!({"approver_name": "Sam Ortiz", "approver_role": "business", "comment": "Matches the checkout flow."})),
    )
    .await;
    assert_eq!(
        (s, st["status"].as_str()),
        (StatusCode::OK, Some("approved"))
    );
    let c = rusqlite::Connection::open(f._dir.path().join("workbench.db")).unwrap();
    let row: (String, String, Option<String>, String, i64) = c
        .query_row(
            "SELECT approver_name, approver_role, comment, decision, decided_at FROM approvals",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(row.0, "Sam Ortiz");
    assert_eq!(row.1, "business");
    assert_eq!(row.2.as_deref(), Some("Matches the checkout flow."));
    assert_eq!(row.3, "approved");
    assert!(row.4 > 0, "a timestamp is recorded");
    // A name is required.
    let (s, _) = call(
        &f.app,
        "POST",
        &format!("/api/projects/{p}/stages/journey/approve"),
        Some(json!({"approver_name": " ", "approver_role": "sre"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn stage_two_cannot_start_until_the_journey_is_approved() {
    let f = fx(true);
    let p = project(&f.app).await;
    let start = format!("/api/projects/{p}/stages/topology/start");
    // Before anything: blocked, with a message that says what to do.
    let (s, e) = call(&f.app, "POST", &start, None).await;
    assert_eq!(
        (s, e["code"].as_str()),
        (StatusCode::CONFLICT, Some("stage_blocked"))
    );
    let m = e["message"].as_str().unwrap();
    assert!(m.contains("journey") && m.contains("approve"), "{m}");
    // Described but not approved: still blocked.
    call(
        &f.app,
        "PUT",
        &format!("/api/projects/{p}/journey"),
        Some(description()),
    )
    .await;
    assert_eq!(
        call(&f.app, "POST", &start, None).await.0,
        StatusCode::CONFLICT
    );
    // Approved: the gate opens. The topology stage now runs over HTTP; with no traces and no
    // repository configured it has nothing to read, which is a 409 that says so (not `stage_blocked`).
    call(
        &f.app,
        "POST",
        &format!("/api/projects/{p}/stages/journey/approve"),
        Some(json!({"approver_name": "Sam", "approver_role": "sre"})),
    )
    .await;
    let (s, e) = call(&f.app, "POST", &start, None).await;
    assert_eq!(
        (s, e["code"].as_str()),
        (StatusCode::CONFLICT, Some("nothing_to_read"))
    );
    // The stage after it is still blocked.
    let (s, _) = call(
        &f.app,
        "POST",
        &format!("/api/projects/{p}/stages/code/start"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(
        call(
            &f.app,
            "POST",
            "/api/projects/nope/stages/topology/start",
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}
