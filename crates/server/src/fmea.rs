//! The FMEA endpoints (S6.3): the failure modes with their scores and RPN, and a person's edit of
//! the scores. The RPN is `core::rpn`, computed here on read and never by the UI (R13).

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use graph::{Direction, EdgeKind, GraphStore, NodeKind, StoredFact};
use pipeline::fmea::{FmeaError, ScoreEdit, edit_scores};
use pipeline::stage::StageError;
use pipeline::validator::{CodeSource, GitSource, ValidatorError};
use serde::Deserialize;
use serde_json::{Value, json};
use sre_core::{FailureMode, Id, Status, rpn};

use crate::error::ApiError;
use crate::topology::evidence_name;
use crate::workspace::{Workspace, WorkspaceError};

type Failure = Box<ApiError>;

/// What the validator reads when no repository is registered: nothing, so nothing verifies.
pub(crate) struct NoCode;

impl CodeSource for NoCode {
    fn file_at(&self, _: &str, _: &str) -> Result<Option<String>, ValidatorError> {
        Ok(None)
    }
}

pub(crate) fn failure(e: FmeaError) -> Failure {
    Box::new(match e {
        FmeaError::Invalid(m) => {
            ApiError::invalid_request("the scores are not valid", &[("body", m)])
        }
        FmeaError::NotEditable(_) => ApiError::conflict("conflict", e.to_string()),
        FmeaError::NotFound(_) => ApiError::not_found(e.to_string()),
        FmeaError::CostCap => ApiError::conflict("cost_cap", e.to_string()),
        FmeaError::InvalidOutput(_) => ApiError::new(
            StatusCode::BAD_GATEWAY,
            "model_output_invalid",
            e.to_string(),
            Value::Null,
        ),
        FmeaError::Stage(StageError::Blocked { .. }) => {
            ApiError::conflict("stage_blocked", e.to_string())
        }
        FmeaError::Stage(StageError::IllegalTransition { .. }) => {
            ApiError::conflict("illegal_transition", e.to_string())
        }
        _ => ApiError::internal(),
    })
}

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

/// One failure mode as the API's `FmeaRow`.
fn row(
    graph: &dyn GraphStore,
    node: &graph::NodeRecord,
    fm: &FailureMode,
) -> Result<Value, Failure> {
    let internal = |_| Box::new(ApiError::internal());
    let mut evidence: Vec<String> = Vec::new();
    for nb in graph
        .neighbours(&node.id, Direction::Outgoing, Some(EdgeKind::SupportedBy))
        .map_err(internal)?
    {
        if nb.node.kind == NodeKind::Evidence && nb.node.status != Status::Rejected {
            evidence.push(evidence_name(&nb.node.body, nb.node.id.as_str()));
        }
    }
    evidence.sort();
    evidence.dedup();
    Ok(json!({
        "failure_mode": {"kind": "failure_mode", "id": node.id.as_str(), "name": fm.name, "body": node.body},
        "component_id": fm.component_id.as_str(),
        "effect": fm.effect,
        "cause": fm.cause,
        "tenet": fm.tenet,
        "severity": fm.severity.get(),
        "occurrence": fm.occurrence.get(),
        "detection": fm.detection.get(),
        "rpn": rpn(fm.severity, fm.occurrence, fm.detection),
        "priority": {"band": fm.priority().band, "reason": fm.priority().reason},
        "watchlist": sre_core::priority::on_watchlist(fm.severity),
        "rationale": fm.rationale,
        "score_sources": fm.score_sources,
        "evidence": evidence,
    }))
}

/// Every live failure mode, highest RPN first (ties by id).
fn rows(graph: &dyn GraphStore) -> Result<Vec<(u16, String, Value)>, Failure> {
    let mut out = Vec::new();
    for status in [Status::Proposed, Status::Verified, Status::Approved] {
        for f in graph
            .list_by_status(status)
            .map_err(|_| Box::new(ApiError::internal()))?
        {
            if let StoredFact::Node(n) = f
                && n.kind == NodeKind::FailureMode
                && let Ok(fm) = serde_json::from_value::<FailureMode>(n.body.clone())
            {
                out.push((
                    rpn(fm.severity, fm.occurrence, fm.detection),
                    n.id.as_str().to_owned(),
                    row(graph, &n, &fm)?,
                ));
            }
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(out)
}

pub async fn get(State(ws): State<Arc<dyn Workspace>>, Path(project_id): Path<String>) -> Response {
    blocking(move || {
        let graph = ws.project_graph(&project_id).map_err(workspace_error)?;
        let rows: Vec<Value> = rows(graph.as_ref())?.into_iter().map(|r| r.2).collect();
        Ok(json!({"rows": rows}))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    actor: String,
    severity: Option<u8>,
    occurrence: Option<u8>,
    detection: Option<u8>,
    justification: Option<String>,
}

pub async fn update_scores(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, failure_mode)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    blocking(move || {
        let b: Body = serde_json::from_slice(&body).map_err(|e| {
            Box::new(ApiError::invalid_request(
                "the scores are not valid",
                &[("body", e.to_string())],
            ))
        })?;
        let (gate, run_id) = ws.project_gate(&project_id).map_err(workspace_error)?;
        let engine = gate.engine();
        let id = Id::new(failure_mode).map_err(|_| {
            Box::new(ApiError::invalid_request(
                "the scores are not valid",
                &[("failureModeId", "is not an id".to_owned())],
            ))
        })?;
        let redactor = ws
            .models()
            .map_or_else(sre_core::redact::Redactor::standard, |m| m.redactor());
        let git = ws
            .project_repo(&project_id)
            .map_err(workspace_error)?
            .map(GitSource::new);
        let code: Option<&dyn CodeSource> = git.as_ref().map(|g| g as &dyn CodeSource);
        let done = edit_scores(
            engine,
            &run_id,
            &id,
            &ScoreEdit {
                severity: b.severity,
                occurrence: b.occurrence,
                detection: b.detection,
                justification: b.justification,
            },
            &b.actor,
            &redactor,
            code,
            now(),
        )
        .map_err(failure)?;
        let fm: FailureMode = serde_json::from_value(done.node.body.clone())
            .map_err(|_| Box::new(ApiError::internal()))?;
        row(engine.graph().as_ref(), &done.node, &fm)
    })
    .await
}
