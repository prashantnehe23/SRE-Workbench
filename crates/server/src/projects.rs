//! Projects: list, read and create (the project picker and the first step of every flow).

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::ApiError;
use crate::workspace::{ProjectRow, Workspace, WorkspaceError};

/// Longest project name kept, in characters.
const MAX_NAME: usize = 100;

fn view(p: &ProjectRow) -> Value {
    // R8: no simulation exists yet, so no project holds synthetic data.
    json!({"id": p.id, "name": p.name, "created_at": p.created_at, "contains_synthetic_data": false})
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn failure(e: WorkspaceError) -> Box<ApiError> {
    Box::new(match e {
        WorkspaceError::NoSuchProject(_) | WorkspaceError::NoRun(_) => {
            ApiError::not_found(e.to_string())
        }
        WorkspaceError::Failed { .. } => ApiError::internal(),
    })
}

async fn blocking<F>(status: StatusCode, work: F) -> Response
where
    F: FnOnce() -> Result<Value, Box<ApiError>> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(body)) => (status, Json(body)).into_response(),
        Ok(Err(e)) => (*e).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}

pub async fn list(State(ws): State<Arc<dyn Workspace>>) -> Response {
    blocking(StatusCode::OK, move || {
        let rows = ws.list_projects().map_err(failure)?;
        Ok(json!({"projects": rows.iter().map(view).collect::<Vec<_>>()}))
    })
    .await
}

pub async fn get(State(ws): State<Arc<dyn Workspace>>, Path(id): Path<String>) -> Response {
    blocking(StatusCode::OK, move || {
        Ok(view(&ws.get_project(&id).map_err(failure)?))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    name: String,
}

pub async fn create(State(ws): State<Arc<dyn Workspace>>, body: Bytes) -> Response {
    blocking(StatusCode::CREATED, move || {
        let c: Create = serde_json::from_slice(&body).map_err(|e| {
            ApiError::invalid_request("the project is not valid", &[("body", e.to_string())])
        })?;
        let name = sre_core::redact::Redactor::standard()
            .redact(c.name.trim())
            .trim()
            .to_owned();
        if name.is_empty() || name.chars().count() > MAX_NAME {
            return Err(Box::new(ApiError::invalid_request(
                "the project is not valid",
                &[("name", format!("must be 1 to {MAX_NAME} characters"))],
            )));
        }
        Ok(view(&ws.create_project(&name, now()).map_err(failure)?))
    })
    .await
}
