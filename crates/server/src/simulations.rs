//! The simulation endpoints (S8.5): start a baseline for an approved SLI, read its report.
//! A run takes as long as the person asked for, so it goes on in the background; the answer to
//! starting one is 202 with the simulation `running`, and `getSimulation` shows how it ended.
//! Everything here is synthetic (R8).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use pipeline::baseline::{
    BaselineError, Simulation, SimulationParams, get as get_row, prepare, run,
};
use serde_json::{Value, json};
use sre_core::{Id, Sli};

use crate::error::ApiError;
use crate::workspace::{Workspace, WorkspaceError};

type Failure = Box<ApiError>;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn workspace_error(e: WorkspaceError) -> Failure {
    Box::new(match e {
        WorkspaceError::NoSuchProject(_) | WorkspaceError::NoRun(_) => {
            ApiError::not_found(e.to_string())
        }
        WorkspaceError::Failed { .. } => ApiError::internal(),
    })
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn bad(field: &str, m: impl Into<String>) -> Failure {
    Box::new(ApiError::invalid_request(
        "the simulation is not valid",
        &[(field, m.into())],
    ))
}

fn baseline_failure(e: BaselineError) -> Failure {
    Box::new(match e {
        BaselineError::NotApproved => ApiError::conflict("sli_not_approved", e.to_string()),
        BaselineError::Unsupported(_) | BaselineError::AlreadyRunning(_) => {
            ApiError::conflict("conflict", e.to_string())
        }
        BaselineError::NotAllowed(_) => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "target_not_allowed",
            e.to_string(),
            Value::Null,
        ),
        BaselineError::Invalid(m) => {
            ApiError::invalid_request("the simulation is not valid", &[("body", m)])
        }
        BaselineError::Db(_) => ApiError::internal(),
    })
}

/// One simulation as the API's `Simulation`.
fn view(s: &Simulation) -> Value {
    json!({
        "id": s.id,
        "sli_id": s.sli_id,
        "status": s.status,
        "origin": s.origin,
        "baseline": s.baseline,
        "failure_reason": s.failure_reason,
        "basis": s.basis,
    })
}

/// A whole number of at least 0 from a JSON number such as `20` or `20.0`.
fn whole(v: &Value, field: &str) -> Result<u64, Failure> {
    match v.as_f64() {
        Some(n) if n.fract() == 0.0 && (0.0..=1e9).contains(&n) => Ok(n as u64),
        _ => Err(bad(field, "must be a whole number")),
    }
}

pub async fn create(
    State(ws): State<Arc<dyn Workspace>>,
    Path(project_id): Path<String>,
    body: Bytes,
) -> Response {
    let started = tokio::task::spawn_blocking(move || -> Result<_, Failure> {
        let v: Value = serde_json::from_slice(&body).map_err(|e| bad("body", e.to_string()))?;
        let obj = v
            .as_object()
            .ok_or_else(|| bad("body", "the body must be an object"))?;
        if let Some(k) = obj.keys().find(|k| {
            ![
                "sli_id",
                "arrival_rate_per_second",
                "duration_seconds",
                "target",
            ]
            .contains(&k.as_str())
        }) {
            return Err(bad("body", format!("unknown field `{k}`")));
        }
        let sli_id = obj
            .get("sli_id")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("sli_id", "is required"))?;
        let rate = whole(
            obj.get("arrival_rate_per_second")
                .ok_or_else(|| bad("arrival_rate_per_second", "is required"))?,
            "arrival_rate_per_second",
        )?;
        let duration = whole(
            obj.get("duration_seconds")
                .ok_or_else(|| bad("duration_seconds", "is required"))?,
            "duration_seconds",
        )?;
        let target = match obj.get("target") {
            None | Some(Value::Null) => None,
            Some(Value::String(t)) => Some(t.clone()),
            Some(_) => return Err(bad("target", "must be a URL or null")),
        };
        let conn = ws
            .project_spans(&project_id)
            .map_err(workspace_error)?
            .ok_or_else(|| Box::new(ApiError::internal()))?;
        let graph = ws.project_graph(&project_id).map_err(workspace_error)?;
        let id = Id::new(sli_id).map_err(|_| bad("sli_id", "is not a valid id"))?;
        let node = graph
            .get_node(&id)
            .map_err(|_| Box::new(ApiError::internal()))?
            .ok_or_else(|| Box::new(ApiError::not_found(format!("no SLI `{sli_id}`"))))?;
        let sli: Sli = serde_json::from_value(node.body)
            .map_err(|_| Box::new(ApiError::not_found(format!("`{sli_id}` is not an SLI"))))?;
        let params = SimulationParams {
            arrival_rate_per_second: u32::try_from(rate).unwrap_or(u32::MAX),
            duration_seconds: duration,
            target,
        };
        let ms = now();
        let sim_id = format!("sim-{ms}-{}", COUNTER.fetch_add(1, Ordering::Relaxed));
        let prepared =
            prepare(&conn, &project_id, &sli, &params, &sim_id, ms).map_err(baseline_failure)?;
        let shown = get_row(&conn, &project_id, &sim_id)
            .map_err(baseline_failure)?
            .ok_or_else(|| Box::new(ApiError::internal()))?;
        Ok((conn, prepared, shown))
    })
    .await;
    match started {
        Ok(Ok((mut conn, prepared, shown))) => {
            tokio::spawn(async move {
                let _ = run(&mut conn, prepared).await;
            });
            (StatusCode::ACCEPTED, Json(view(&shown))).into_response()
        }
        Ok(Err(e)) => (*e).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}

pub async fn get(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, simulation_id)): Path<(String, String)>,
) -> Response {
    let r = tokio::task::spawn_blocking(move || -> Result<Value, Failure> {
        let conn = ws
            .project_spans(&project_id)
            .map_err(workspace_error)?
            .ok_or_else(|| Box::new(ApiError::internal()))?;
        let sim = get_row(&conn, &project_id, &simulation_id)
            .map_err(baseline_failure)?
            .ok_or_else(|| Box::new(ApiError::not_found("no such simulation")))?;
        Ok(view(&sim))
    })
    .await;
    match r {
        Ok(Ok(v)) => (StatusCode::OK, Json(v)).into_response(),
        Ok(Err(e)) => (*e).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}
