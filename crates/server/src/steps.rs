//! S13.2: the design steps' gates. `listSteps` says what blocks each gate; `approveStep` approves the
//! step's waiting stages, one approval per stage by the named person (R4). The rules live in
//! `pipeline::steps`.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use pipeline::gate::Verdict;
use pipeline::steps::{StepError, StepId, approve_step, step_gates, step_gates_before_any_run};
use serde_json::{Value, json};

use crate::error::ApiError;
use crate::stages::{gate_error, parse_decision, workspace_error};
use crate::workspace::{Workspace, WorkspaceError};

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn step_error(e: StepError) -> Box<ApiError> {
    Box::new(match e {
        StepError::PreviousGate(m) => ApiError::conflict("stage_blocked", m),
        StepError::Blocked(m) => ApiError::conflict("gate_blocked", m),
        StepError::NothingToApprove(m) => ApiError::conflict("nothing_to_approve", m),
        StepError::Gate(g) => return gate_error(g),
        StepError::Stage(_) => ApiError::internal(),
    })
}

fn parse_step(raw: &str) -> Result<StepId, Box<ApiError>> {
    serde_json::from_value(Value::String(raw.to_owned())).map_err(|_| {
        Box::new(ApiError::invalid_request(
            "unknown step",
            &[(
                "step",
                format!("`{raw}` is not one of journey, topology, fmea, sli, slo"),
            )],
        ))
    })
}

/// `listSteps`.
pub async fn list(
    State(ws): State<Arc<dyn Workspace>>,
    Path(project_id): Path<String>,
) -> Response {
    let work = move || -> Result<Value, Box<ApiError>> {
        let gates = match ws.project_gate(&project_id) {
            Ok((gate, run_id)) => step_gates(gate.engine(), &run_id).map_err(step_error)?,
            Err(WorkspaceError::NoRun(_)) => step_gates_before_any_run(),
            Err(e) => return Err(workspace_error(e)),
        };
        Ok(json!({ "steps": gates }))
    };
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(v)) => (StatusCode::OK, Json(v)).into_response(),
        Ok(Err(e)) => (*e).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}

/// `approveStep`.
pub async fn approve(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, step)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let work = move || -> Result<Value, Box<ApiError>> {
        let step = parse_step(&step)?;
        let mut decision = parse_decision(Verdict::Approve, &body)?;
        // R12: the name and comment are stored and audited; a configured key is removed first.
        let redactor = ws
            .models()
            .map_or_else(sre_core::redact::Redactor::standard, |m| m.redactor());
        decision.approver_name = redactor.redact(&decision.approver_name);
        decision.comment = decision.comment.map(|c| redactor.redact(&c));
        let (gate, run_id) = ws.project_gate(&project_id).map_err(|e| match e {
            WorkspaceError::NoRun(_) => Box::new(ApiError::conflict(
                "nothing_to_approve",
                "No stage has run in this project yet.",
            )),
            e => workspace_error(e),
        })?;
        let after = approve_step(&gate, &run_id, step, &decision, now()).map_err(step_error)?;
        Ok(json!(after))
    };
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(v)) => (StatusCode::OK, Json(v)).into_response(),
        Ok(Err(e)) => (*e).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}
