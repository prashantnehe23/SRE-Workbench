//! The settings endpoints: provider keys, the model catalogue, and a project's model choice.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use llm::select::{Choice, ModelConfig};
use serde_json::{Value, json};
use sre_core::Stage;

use crate::error::ApiError;
use crate::settings::{SettingsError, SettingsService, parse_provider, provider_name};
use crate::workspace::Workspace;

type Failure = Box<ApiError>;

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn bad(field: &str, m: impl Into<String>) -> Failure {
    Box::new(ApiError::invalid_request(
        "the request is not valid",
        &[(field, m.into())],
    ))
}

fn failure(e: SettingsError) -> Failure {
    let message = e.to_string();
    Box::new(match e {
        SettingsError::NoSuchProject(_)
        | SettingsError::UnknownProvider(_)
        | SettingsError::NothingToRemove(_) => ApiError::not_found(message),
        SettingsError::Invalid(_) => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_request",
            message.clone(),
            json!({"issues": [{"path": "body", "message": message}]}),
        ),
        SettingsError::KeyRejected(_) => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "key_rejected",
            message,
            Value::Null,
        ),
        SettingsError::MissingKey(_) => ApiError::conflict("missing_api_key", message),
        SettingsError::NothingToCheck(_) | SettingsError::InUse(..) => {
            ApiError::conflict("conflict", message)
        }
        SettingsError::Storage(_) => ApiError::internal(),
    })
}

fn service(ws: &Arc<dyn Workspace>) -> Result<Arc<SettingsService>, Failure> {
    ws.settings().ok_or_else(|| {
        Box::new(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "settings_unavailable",
            "this workspace has no settings store",
            Value::Null,
        ))
    })
}

async fn blocking<F>(work: F) -> Response
where
    F: FnOnce() -> Result<Value, Failure> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(body)) => (StatusCode::OK, Json(body)).into_response(),
        Ok(Err(e)) => (*e).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}

pub async fn providers(State(ws): State<Arc<dyn Workspace>>) -> Response {
    blocking(move || {
        let s = service(&ws)?;
        let list = s.providers().map_err(failure)?;
        Ok(json!({
            "key_storage": s.key_storage().as_str(),
            "providers": list.iter().map(crate::settings::ProviderView::json).collect::<Vec<_>>(),
        }))
    })
    .await
}

pub async fn catalogue(State(ws): State<Arc<dyn Workspace>>) -> Response {
    blocking(move || {
        let s = service(&ws)?;
        Ok(
            json!({"models": s.catalogue().iter().map(|(m, ready)| json!({
            "provider": provider_name(m.provider),
            "model": m.model,
            "input_per_1m": m.input,
            "output_per_1m": m.output,
            "key_ready": ready,
        })).collect::<Vec<_>>()}),
        )
    })
    .await
}

pub async fn put_key(
    State(ws): State<Arc<dyn Workspace>>,
    Path(provider): Path<String>,
    body: Bytes,
) -> Response {
    blocking(move || {
        let s = service(&ws)?;
        let p = parse_provider(&provider).map_err(failure)?;
        let v: Value =
            serde_json::from_slice(&body).map_err(|_| bad("body", "the body must be JSON"))?;
        let obj = v
            .as_object()
            .ok_or_else(|| bad("body", "the body must be an object"))?;
        if let Some(k) = obj.keys().find(|k| k.as_str() != "api_key") {
            return Err(bad("body", format!("unknown field `{k}`")));
        }
        let key = obj
            .get("api_key")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("api_key", "is required"))?;
        if key.trim().is_empty() {
            return Err(bad("api_key", "must not be empty"));
        }
        Ok(s.set_key(p, key, now()).map_err(failure)?.json())
    })
    .await
}

pub async fn delete_key(
    State(ws): State<Arc<dyn Workspace>>,
    Path(provider): Path<String>,
) -> Response {
    blocking(move || {
        let s = service(&ws)?;
        let p = parse_provider(&provider).map_err(failure)?;
        Ok(s.remove_key(p).map_err(failure)?.json())
    })
    .await
}

pub async fn verify(
    State(ws): State<Arc<dyn Workspace>>,
    Path(provider): Path<String>,
) -> Response {
    blocking(move || {
        let s = service(&ws)?;
        let p = parse_provider(&provider).map_err(failure)?;
        Ok(s.verify(p, now()).map_err(failure)?.json())
    })
    .await
}

pub async fn get_model_config(
    State(ws): State<Arc<dyn Workspace>>,
    Path(project): Path<String>,
) -> Response {
    blocking(move || {
        let s = service(&ws)?;
        s.model_config(&project).map_err(failure)
    })
    .await
}

fn choice(v: &Value, field: &str) -> Result<Choice, Failure> {
    let o = v
        .as_object()
        .ok_or_else(|| bad(field, "must be {provider, model}"))?;
    if let Some(k) = o
        .keys()
        .find(|k| !["provider", "model"].contains(&k.as_str()))
    {
        return Err(bad(field, format!("unknown field `{k}`")));
    }
    let provider = o
        .get("provider")
        .and_then(Value::as_str)
        .ok_or_else(|| bad(field, "needs a provider"))
        .and_then(|p| parse_provider(p).map_err(|e| bad(field, e.to_string())))?;
    let model = o
        .get("model")
        .and_then(Value::as_str)
        .ok_or_else(|| bad(field, "needs a model"))?;
    Ok(Choice::new(provider, model.trim()))
}

pub async fn put_model_config(
    State(ws): State<Arc<dyn Workspace>>,
    Path(project): Path<String>,
    body: Bytes,
) -> Response {
    blocking(move || {
        let s = service(&ws)?;
        let v: Value =
            serde_json::from_slice(&body).map_err(|_| bad("body", "the body must be JSON"))?;
        let obj = v
            .as_object()
            .ok_or_else(|| bad("body", "the body must be an object"))?;
        if let Some(k) = obj
            .keys()
            .find(|k| !["default", "stages"].contains(&k.as_str()))
        {
            return Err(bad("body", format!("unknown field `{k}`")));
        }
        let default = choice(
            obj.get("default")
                .ok_or_else(|| bad("default", "is required"))?,
            "default",
        )?;
        let mut config = ModelConfig::new(default);
        if let Some(stages) = obj.get("stages") {
            let stages = stages
                .as_object()
                .ok_or_else(|| bad("stages", "must be an object"))?;
            for (name, c) in stages {
                let stage: Stage = serde_json::from_value(json!(name)).map_err(|_| {
                    failure(SettingsError::Invalid(format!("`{name}` is not a stage")))
                })?;
                config
                    .stages
                    .insert(stage, choice(c, &format!("stages.{name}"))?);
            }
        }
        s.set_model_config(&project, config, now()).map_err(failure)
    })
    .await
}
