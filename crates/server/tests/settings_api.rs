//! Model settings over HTTP: provider keys typed into Settings (checked, stored encrypted, never
//! returned), the model catalogue, and a project's default and per-stage model (S2.4). Offline: the
//! providers are fakes on loopback.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use http_body_util::BodyExt;
use llm::config::ProviderId;
use llm::secrets::Vault;
use rusqlite::Connection;
use serde_json::{Value, json};
use server::models::StoredModels;
use server::settings::SettingsService;
use server::workspace::{FsWorkspace, Workspace};
use sre_core::Stage;
use sre_core::redact::Redactor;
use tower::ServiceExt;

const OPENAI_KEY: &str = "sk-typed-openai-KEY1234567890abcd";
const MISTRAL_KEY: &str = "typed-mistral-KEY1234567890wxyz";

/// A provider's model-list endpoint that answers with `status` and records who asked.
#[derive(Clone)]
struct Fake {
    status: Arc<Mutex<u16>>,
    seen: Arc<Mutex<Vec<String>>>,
}

async fn fake_provider() -> (String, Fake) {
    let fake = Fake {
        status: Arc::new(Mutex::new(200)),
        seen: Arc::new(Mutex::new(vec![])),
    };
    async fn models(State(f): State<Fake>, h: HeaderMap) -> impl IntoResponse {
        let auth = h
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        f.seen.lock().unwrap().push(auth);
        let code = StatusCode::from_u16(*f.status.lock().unwrap()).unwrap();
        (code, r#"{"data":[]}"#)
    }
    let app = Router::new()
        .route("/v1/models", get(models))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, fake)
}

struct World {
    _dir: tempfile::TempDir,
    ws: Arc<FsWorkspace>,
    app: Router,
    openai: Fake,
    mistral: Fake,
    project: String,
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value, String) {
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
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::Null),
        text,
    )
}

async fn world(secret: Option<&str>, env: &[(&str, &str)]) -> World {
    let dir = tempfile::TempDir::new().unwrap();
    let ws = Arc::new(FsWorkspace::open(dir.path()).unwrap());
    let (openai_url, openai) = fake_provider().await;
    let (mistral_url, mistral) = fake_provider().await;
    let env: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let service = Arc::new(
        SettingsService::new(
            ws.db_path(),
            Vault::new(secret).unwrap(),
            Arc::new(move |name: &str| env.get(name).cloned()),
        )
        .unwrap()
        .with_base_url(ProviderId::OpenAi, &openai_url)
        .with_base_url(ProviderId::Mistral, &mistral_url),
    );
    ws.set_settings(service.clone()).unwrap();
    ws.set_models(Arc::new(StoredModels::new(service))).unwrap();
    let app = server::app_with_workspace(Arc::new(Redactor::standard()), ws.clone());
    let (_, p, _) = call(&app, "POST", "/api/projects", Some(json!({"name": "Demo"}))).await;
    let project = p["id"].as_str().unwrap().to_owned();
    World {
        _dir: dir,
        ws,
        app,
        openai,
        mistral,
        project,
    }
}

fn provider<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap()
}

#[tokio::test]
async fn with_no_key_anywhere_both_providers_are_missing_and_the_storage_mode_is_reported() {
    let w = world(None, &[]).await;
    let (s, v, _) = call(&w.app, "GET", "/api/settings/providers", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["key_storage"], "plaintext");
    for id in ["openai", "mistral"] {
        let p = provider(&v, id);
        assert_eq!(
            (p["key_set"].as_bool(), p["status"].as_str()),
            (Some(false), Some("missing")),
            "{p}"
        );
        assert!(p["source"].is_null() && p["key_hint"].is_null());
    }
    assert_eq!(provider(&v, "openai")["env_var"], "OPENAI_API_KEY");
}

#[tokio::test]
async fn a_key_from_the_environment_is_shown_masked_with_its_source_and_never_in_full() {
    let w = world(
        Some(&Vault::generate_key()),
        &[("MISTRAL_API_KEY", MISTRAL_KEY)],
    )
    .await;
    let (_, v, text) = call(&w.app, "GET", "/api/settings/providers", None).await;
    assert_eq!(v["key_storage"], "encrypted");
    let m = provider(&v, "mistral");
    assert_eq!(
        (m["key_set"].as_bool(), m["source"].as_str()),
        (Some(true), Some("environment"))
    );
    assert_eq!(m["status"], "unchecked", "never checked yet");
    assert_eq!(m["key_hint"], "\u{2022}\u{2022}\u{2022}\u{2022}wxyz");
    assert!(
        !text.contains(MISTRAL_KEY),
        "the key must never be returned: {text}"
    );
}

#[tokio::test]
async fn a_typed_key_is_checked_stored_encrypted_and_never_returned() {
    let w = world(Some(&Vault::generate_key()), &[]).await;
    let (s, v, text) = call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": format!("  {OPENAI_KEY}  ")})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        (
            v["key_set"].as_bool(),
            v["status"].as_str(),
            v["source"].as_str()
        ),
        (Some(true), Some("valid"), Some("settings"))
    );
    assert_eq!(v["key_hint"], "\u{2022}\u{2022}\u{2022}\u{2022}abcd");
    assert!(!text.contains(OPENAI_KEY), "{text}");
    // The provider was asked once, with the trimmed key as the bearer token, and no other host.
    assert_eq!(
        *w.openai.seen.lock().unwrap(),
        vec![format!("Bearer {OPENAI_KEY}")]
    );
    assert!(w.mistral.seen.lock().unwrap().is_empty());
    // On disk it is encrypted.
    let on_disk: String = Connection::open(w.ws.db_path())
        .unwrap()
        .query_row(
            "SELECT value FROM provider_keys WHERE provider = 'openai'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        on_disk.starts_with("enc:v1:") && !on_disk.contains(OPENAI_KEY),
        "{on_disk}"
    );
    // And a later read still shows it, masked, as checked.
    let (_, again, text) = call(&w.app, "GET", "/api/settings/providers", None).await;
    assert_eq!(provider(&again, "openai")["status"], "valid");
    assert!(!text.contains(OPENAI_KEY));
}

#[tokio::test]
async fn without_a_secret_key_the_key_is_stored_as_typed_and_the_page_is_told_so() {
    let w = world(None, &[]).await;
    call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": OPENAI_KEY})),
    )
    .await;
    let on_disk: String = Connection::open(w.ws.db_path())
        .unwrap()
        .query_row(
            "SELECT value FROM provider_keys WHERE provider = 'openai'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(on_disk, OPENAI_KEY);
    let (_, v, _) = call(&w.app, "GET", "/api/settings/providers", None).await;
    assert_eq!(v["key_storage"], "plaintext");
}

#[tokio::test]
async fn a_key_the_provider_rejects_is_refused_and_not_stored() {
    let w = world(Some(&Vault::generate_key()), &[]).await;
    *w.openai.status.lock().unwrap() = 401;
    let (s, v, text) = call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": OPENAI_KEY})),
    )
    .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("key_rejected")),
        "{v}"
    );
    assert!(!text.contains(OPENAI_KEY), "{text}");
    let n: i64 = Connection::open(w.ws.db_path())
        .unwrap()
        .query_row("SELECT COUNT(*) FROM provider_keys", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn a_key_that_cannot_be_checked_is_kept_and_marked_unverified() {
    let w = world(Some(&Vault::generate_key()), &[]).await;
    *w.openai.status.lock().unwrap() = 500;
    let (s, v, _) = call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": OPENAI_KEY})),
    )
    .await;
    assert_eq!(
        (s, v["status"].as_str()),
        (StatusCode::OK, Some("unverified")),
        "{v}"
    );
}

#[tokio::test]
async fn a_blank_key_or_an_unknown_provider_or_an_extra_field_is_refused() {
    let w = world(None, &[]).await;
    let (s, v, _) = call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": "   "})),
    )
    .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_request"))
    );
    let (s, _, _) = call(
        &w.app,
        "PUT",
        "/api/settings/providers/nope/key",
        Some(json!({"api_key": OPENAI_KEY})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": OPENAI_KEY, "x": 1})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn removing_a_typed_key_falls_back_to_the_environment_and_never_touches_the_environments_own()
{
    let w = world(None, &[("OPENAI_API_KEY", "sk-env-openai-ZZZZ9999999")]).await;
    call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": OPENAI_KEY})),
    )
    .await;
    let (_, v, _) = call(&w.app, "GET", "/api/settings/providers", None).await;
    assert_eq!(
        provider(&v, "openai")["source"],
        "settings",
        "the typed key wins over the environment's"
    );
    let (s, v, _) = call(&w.app, "DELETE", "/api/settings/providers/openai/key", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, v, _) = call(&w.app, "GET", "/api/settings/providers", None).await;
    let p = provider(&v, "openai");
    assert_eq!(
        (p["source"].as_str(), p["key_hint"].as_str()),
        (
            Some("environment"),
            Some("\u{2022}\u{2022}\u{2022}\u{2022}9999")
        )
    );
    // Nothing typed is left to remove.
    let (s, _, _) = call(&w.app, "DELETE", "/api/settings/providers/openai/key", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn checking_again_records_a_fresh_answer_for_the_key_in_use() {
    let w = world(None, &[("MISTRAL_API_KEY", MISTRAL_KEY)]).await;
    let (s, v, _) = call(
        &w.app,
        "POST",
        "/api/settings/providers/mistral/verify",
        None,
    )
    .await;
    assert_eq!(
        (s, v["status"].as_str()),
        (StatusCode::OK, Some("valid")),
        "{v}"
    );
    *w.mistral.status.lock().unwrap() = 401;
    let (_, v, _) = call(
        &w.app,
        "POST",
        "/api/settings/providers/mistral/verify",
        None,
    )
    .await;
    assert_eq!(v["status"], "invalid");
    let (_, list, _) = call(&w.app, "GET", "/api/settings/providers", None).await;
    assert_eq!(provider(&list, "mistral")["status"], "invalid");
    // No key, nothing to check.
    let (s, _, _) = call(
        &w.app,
        "POST",
        "/api/settings/providers/openai/verify",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_stored_key_is_not_readable_with_a_different_secret_key_and_the_page_says_so() {
    let w = world(Some(&Vault::generate_key()), &[]).await;
    call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": OPENAI_KEY})),
    )
    .await;
    // The same database, opened by a service with another secret key.
    let other = Arc::new(
        SettingsService::new(
            w.ws.db_path(),
            Vault::new(Some(&Vault::generate_key())).unwrap(),
            Arc::new(|_: &str| None),
        )
        .unwrap(),
    );
    w.ws.set_settings(other).unwrap();
    let (_, v, _) = call(&w.app, "GET", "/api/settings/providers", None).await;
    let p = provider(&v, "openai");
    assert_eq!(
        (p["key_set"].as_bool(), p["status"].as_str()),
        (Some(false), Some("undecryptable")),
        "{p}"
    );
}

#[tokio::test]
async fn the_catalogue_lists_priced_models_and_whether_their_provider_is_ready() {
    let w = world(None, &[("OPENAI_API_KEY", "sk-env-openai-ZZZZ9999999")]).await;
    let (s, v, _) = call(&w.app, "GET", "/api/settings/models", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let list = v["models"].as_array().unwrap();
    let ids: Vec<String> = list
        .iter()
        .map(|m| {
            format!(
                "{}/{}",
                m["provider"].as_str().unwrap(),
                m["model"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        ids,
        [
            "openai/gpt-4o",
            "openai/gpt-4o-mini",
            "mistral/mistral-large-latest",
            "mistral/mistral-small-latest"
        ]
    );
    let mini = list.iter().find(|m| m["model"] == "gpt-4o-mini").unwrap();
    assert!((mini["input_per_1m"].as_f64().unwrap() - 0.15).abs() < 1e-9);
    assert_eq!(mini["key_ready"], true);
    assert_eq!(
        list.iter().find(|m| m["provider"] == "mistral").unwrap()["key_ready"],
        false
    );
}

fn uri(w: &World) -> String {
    format!("/api/projects/{}/model-config", w.project)
}

#[tokio::test]
async fn a_project_with_no_choice_yet_uses_the_first_provider_that_has_a_key() {
    let w = world(None, &[("MISTRAL_API_KEY", MISTRAL_KEY)]).await;
    let (s, v, _) = call(&w.app, "GET", &uri(&w), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["configured"], false);
    assert_eq!(
        v["default"],
        json!({"provider": "mistral", "model": "mistral-small-latest"})
    );
    assert_eq!(v["stages"], json!({}));
    // `effective` says what each model stage would really use.
    let eff = v["effective"].as_array().unwrap();
    let stages: Vec<&str> = eff.iter().map(|e| e["stage"].as_str().unwrap()).collect();
    assert_eq!(stages, ["journey", "code", "fmea", "sli", "slo"]);
    assert!(
        eff.iter()
            .all(|e| e["model"] == "mistral-small-latest" && e["overridden"] == false)
    );
}

#[tokio::test]
async fn with_no_key_at_all_there_is_no_default_to_show() {
    let w = world(None, &[]).await;
    let (_, v, _) = call(&w.app, "GET", &uri(&w), None).await;
    assert!(v["default"].is_null(), "{v}");
}

#[tokio::test]
async fn a_default_and_per_stage_overrides_are_saved_and_each_stage_uses_its_own_model() {
    let w = world(
        None,
        &[
            ("OPENAI_API_KEY", "sk-env-openai-ZZZZ9999999"),
            ("MISTRAL_API_KEY", MISTRAL_KEY),
        ],
    )
    .await;
    let (s, v, _) = call(
        &w.app,
        "PUT",
        &uri(&w),
        Some(json!({
            "default": {"provider": "openai", "model": "gpt-4o-mini"},
            "stages": {
                "code": {"provider": "openai", "model": "gpt-4o"},
                "fmea": {"provider": "mistral", "model": "mistral-large-latest"}
            }
        })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["configured"], true);
    let model_of = |v: &Value, stage: &str| {
        v["effective"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["stage"] == stage)
            .unwrap()["model"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(model_of(&v, "journey"), "gpt-4o-mini");
    assert_eq!(model_of(&v, "code"), "gpt-4o");
    assert_eq!(model_of(&v, "fmea"), "mistral-large-latest");
    // Read back unchanged, and it is what the stages actually ask for.
    let (_, again, _) = call(&w.app, "GET", &uri(&w), None).await;
    assert_eq!(
        again["stages"]["fmea"],
        json!({"provider": "mistral", "model": "mistral-large-latest"})
    );
    let (gate, run) =
        w.ws.project_gate_for_journey(&w.project, 1)
            .map(|(g, r, _)| (g, r))
            .unwrap();
    let models = w.ws.models().unwrap();
    let pick = |stage: Stage| {
        models
            .for_stage(gate.engine_arc(), &run, stage)
            .map(|m| m.model)
            .unwrap()
    };
    assert_eq!(pick(Stage::Code), "gpt-4o");
    assert_eq!(pick(Stage::Fmea), "mistral-large-latest");
    assert_eq!(pick(Stage::Sli), "gpt-4o-mini");
}

#[tokio::test]
async fn one_projects_choice_does_not_leak_into_another() {
    let w = world(None, &[("OPENAI_API_KEY", "sk-env-openai-ZZZZ9999999")]).await;
    call(
        &w.app,
        "PUT",
        &uri(&w),
        Some(json!({"default": {"provider": "openai", "model": "gpt-4o"}, "stages": {}})),
    )
    .await;
    let (_, p2, _) = call(
        &w.app,
        "POST",
        "/api/projects",
        Some(json!({"name": "Other"})),
    )
    .await;
    let other = p2["id"].as_str().unwrap();
    let (_, v, _) = call(
        &w.app,
        "GET",
        &format!("/api/projects/{other}/model-config"),
        None,
    )
    .await;
    assert_eq!(v["configured"], false);
    assert_eq!(v["default"]["model"], "gpt-4o-mini");
}

#[tokio::test]
async fn a_choice_that_cannot_work_is_refused_with_the_reason() {
    let w = world(None, &[("OPENAI_API_KEY", "sk-env-openai-ZZZZ9999999")]).await;
    let put = |body: Value| {
        let (app, u) = (w.app.clone(), uri(&w));
        async move { call(&app, "PUT", &u, Some(body)).await }
    };
    let ok = json!({"provider": "openai", "model": "gpt-4o"});
    // An unpriced or unknown model: the cost cap could not be enforced.
    let (s, v, _) =
        put(json!({"default": {"provider": "openai", "model": "gpt-9"}, "stages": {}})).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_request")),
        "{v}"
    );
    // A model that belongs to the other provider.
    let (s, _, _) =
        put(json!({"default": {"provider": "mistral", "model": "gpt-4o"}, "stages": {}})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    // A provider with no key: add one first.
    let (s, v, _) = put(
        json!({"default": {"provider": "mistral", "model": "mistral-small-latest"}, "stages": {}}),
    )
    .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::CONFLICT, Some("missing_api_key")),
        "{v}"
    );
    assert!(v["message"].as_str().unwrap().contains("Mistral"));
    // A stage that does not use a model, or does not exist.
    for stage in ["baseline", "topology", "nonsense"] {
        let (s, _, _) = put(json!({"default": ok, "stages": {stage: ok}})).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{stage}");
    }
    // Unknown fields.
    let (s, _, _) = put(json!({"default": ok, "stages": {}, "x": 1})).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // Nothing was saved by any of those.
    let (_, v, _) = call(&w.app, "GET", &uri(&w), None).await;
    assert_eq!(v["configured"], false);
}

#[tokio::test]
async fn an_unknown_project_has_no_model_configuration() {
    let w = world(None, &[]).await;
    let (s, _, _) = call(&w.app, "GET", "/api/projects/ghost/model-config", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = call(
        &w.app,
        "PUT",
        "/api/projects/ghost/model-config",
        Some(json!({"default": {"provider": "openai", "model": "gpt-4o"}, "stages": {}})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn with_no_key_a_stage_cannot_get_a_model_and_the_message_says_where_to_add_one() {
    let w = world(None, &[]).await;
    let (gate, run) =
        w.ws.project_gate_for_journey(&w.project, 1)
            .map(|(g, r, _)| (g, r))
            .unwrap();
    let err =
        w.ws.models()
            .unwrap()
            .for_stage(gate.engine_arc(), &run, Stage::Fmea)
            .err()
            .unwrap();
    assert!(err.to_string().contains("Settings"), "{err}");
}

#[tokio::test]
async fn a_key_added_in_settings_works_at_once_without_a_restart() {
    let w = world(None, &[]).await;
    let (gate, run) =
        w.ws.project_gate_for_journey(&w.project, 1)
            .map(|(g, r, _)| (g, r))
            .unwrap();
    let models = w.ws.models().unwrap();
    assert!(
        models
            .for_stage(gate.engine_arc(), &run, Stage::Fmea)
            .is_err()
    );
    call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": OPENAI_KEY})),
    )
    .await;
    let m = models
        .for_stage(gate.engine_arc(), &run, Stage::Fmea)
        .unwrap();
    assert_eq!(m.model, "gpt-4o-mini");
    // And the redactor now knows the typed key, so it cannot reach a log or a prompt (R12).
    assert!(
        !models
            .redactor()
            .redact(&format!("x {OPENAI_KEY} y"))
            .contains(OPENAI_KEY)
    );
}

#[tokio::test]
async fn workbench_model_is_honoured_only_for_a_priced_model_of_a_provider_with_a_key() {
    let both = [
        ("OPENAI_API_KEY", "sk-env-openai-ZZZZ9999999"),
        ("MISTRAL_API_KEY", MISTRAL_KEY),
    ];
    let with = |model: &'static str| {
        let mut e = both.to_vec();
        e.push(("WORKBENCH_MODEL", model));
        e
    };
    let default_of = |w: &World| {
        let (app, project) = (w.app.clone(), w.project.clone());
        async move {
            let (_, v, _) = call(
                &app,
                "GET",
                &format!("/api/projects/{project}/model-config"),
                None,
            )
            .await;
            v["default"].clone()
        }
    };
    let w = world(None, &with("mistral/mistral-large-latest")).await;
    assert_eq!(
        default_of(&w).await,
        json!({"provider": "mistral", "model": "mistral-large-latest"})
    );
    // An unpriced model would put a call outside the cost cap: ignored, the usual default applies.
    let w = world(None, &with("openai/gpt-9")).await;
    assert_eq!(default_of(&w).await["model"], "gpt-4o-mini");
    // Malformed, or for a provider with no key: ignored too.
    let w = world(None, &with("nonsense")).await;
    assert_eq!(default_of(&w).await["model"], "gpt-4o-mini");
    let w = world(
        None,
        &[
            ("OPENAI_API_KEY", "sk-env-openai-ZZZZ9999999"),
            ("WORKBENCH_MODEL", "mistral/mistral-small-latest"),
        ],
    )
    .await;
    assert_eq!(default_of(&w).await["provider"], "openai");
}

#[tokio::test]
async fn a_typed_key_that_a_project_still_relies_on_cannot_be_removed() {
    let w = world(None, &[]).await;
    call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": OPENAI_KEY})),
    )
    .await;
    call(
        &w.app,
        "PUT",
        &uri(&w),
        Some(json!({"default": {"provider": "openai", "model": "gpt-4o-mini"}, "stages": {}})),
    )
    .await;
    let (s, v, _) = call(&w.app, "DELETE", "/api/settings/providers/openai/key", None).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::CONFLICT, Some("conflict")),
        "{v}"
    );
    assert!(
        v["message"].as_str().unwrap().contains("Demo")
            || v["message"].as_str().unwrap().contains(&w.project),
        "{v}"
    );
    // The key is still there and still works.
    let (_, list, _) = call(&w.app, "GET", "/api/settings/providers", None).await;
    assert_eq!(provider(&list, "openai")["key_set"], true);
    // Pointing the project elsewhere frees it.
    call(
        &w.app,
        "PUT",
        "/api/settings/providers/mistral/key",
        Some(json!({"api_key": MISTRAL_KEY})),
    )
    .await;
    call(
        &w.app,
        "PUT",
        &uri(&w),
        Some(json!({"default": {"provider": "mistral", "model": "mistral-small-latest"}, "stages": {}})),
    )
    .await;
    let (s, _, _) = call(&w.app, "DELETE", "/api/settings/providers/openai/key", None).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn a_typed_key_can_be_removed_when_the_environment_has_one_for_the_same_provider() {
    let w = world(None, &[("OPENAI_API_KEY", "sk-env-openai-ZZZZ9999999")]).await;
    call(
        &w.app,
        "PUT",
        "/api/settings/providers/openai/key",
        Some(json!({"api_key": OPENAI_KEY})),
    )
    .await;
    call(
        &w.app,
        "PUT",
        &uri(&w),
        Some(json!({"default": {"provider": "openai", "model": "gpt-4o"}, "stages": {}})),
    )
    .await;
    let (s, _, _) = call(&w.app, "DELETE", "/api/settings/providers/openai/key", None).await;
    assert_eq!(
        s,
        StatusCode::OK,
        "the project falls back to the environment's key"
    );
}
