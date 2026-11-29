//! The journey endpoints (S1.1): describe the journey (the model proposes its steps), read it, and
//! edit a step. A step the model wrote is `proposed` with `source = llm`; an edited one is
//! `source = human`. Nothing here approves anything: that is the stage gate (S1.2).

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use graph::{GraphStore, NodeKind};
use llm::structured::ValidityTally;
use pipeline::journey::{
    DescribeConfig, JourneyError, JourneyForm, StepEdit, describe as run_describe, edit_step,
};
use pipeline::stage::StageError;
use serde::Deserialize;
use serde_json::{Value, json};
use sre_core::{Id, JourneyKind, Stage, Status};

use crate::error::ApiError;
use crate::workspace::{Workspace, WorkspaceError};

type Failure = Box<ApiError>;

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

fn workspace_error(e: WorkspaceError) -> Failure {
    Box::new(match e {
        WorkspaceError::NoSuchProject(_) | WorkspaceError::NoRun(_) => {
            ApiError::not_found(e.to_string())
        }
        WorkspaceError::Failed { .. } => ApiError::internal(),
    })
}

fn journey_error(e: JourneyError) -> Failure {
    Box::new(match e {
        JourneyError::Invalid(m) => {
            ApiError::invalid_request("the journey is not valid", &[("body", m)])
        }
        JourneyError::NotEditable(_) => ApiError::conflict("conflict", e.to_string()),
        JourneyError::NotFound(_) => ApiError::not_found(e.to_string()),
        JourneyError::CostCap => ApiError::conflict("cost_cap", e.to_string()),
        JourneyError::InvalidOutput(_) => ApiError::new(
            StatusCode::BAD_GATEWAY,
            "model_output_invalid",
            e.to_string(),
            Value::Null,
        ),
        JourneyError::Stage(StageError::IllegalTransition { .. }) => {
            ApiError::conflict("illegal_transition", e.to_string())
        }
        JourneyError::Stage(_) | JourneyError::Graph(_) | JourneyError::Skill(_) => {
            ApiError::internal()
        }
    })
}

/// The project's journey and its live steps in order, from the graph.
pub(crate) fn view(graph: &dyn GraphStore) -> Result<Option<Value>, Failure> {
    let internal = |_| Box::new(ApiError::internal());
    let mut journey: Option<graph::NodeRecord> = None;
    let mut steps: Vec<(u64, Value)> = Vec::new();
    for status in [Status::Proposed, Status::Verified, Status::Approved] {
        for f in graph.list_by_status(status).map_err(internal)? {
            if let graph::StoredFact::Node(n) = f {
                match n.kind {
                    NodeKind::Journey if journey.is_none() => journey = Some(n),
                    NodeKind::Step => steps.push((
                        n.body["position"].as_u64().unwrap_or(u64::MAX),
                        n.body.clone(),
                    )),
                    _ => {}
                }
            }
        }
    }
    steps.sort_by_key(|(p, _)| *p);
    Ok(journey.map(|j| json!({"journey": j.body, "steps": steps.into_iter().map(|(_, s)| s).collect::<Vec<_>>()})))
}

pub async fn get(State(ws): State<Arc<dyn Workspace>>, Path(project_id): Path<String>) -> Response {
    blocking(move || {
        let graph = ws.project_graph(&project_id).map_err(workspace_error)?;
        view(graph.as_ref())?.ok_or_else(|| {
            Box::new(ApiError::not_found(
                "no journey has been described for this project yet",
            ))
        })
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Description {
    name: String,
    kind: JourneyKind,
    description: String,
    business_impact: String,
    entry_point: String,
}

pub async fn describe(
    State(ws): State<Arc<dyn Workspace>>,
    Path(project_id): Path<String>,
    body: Bytes,
) -> Response {
    blocking(move || {
        let d: Description = serde_json::from_slice(&body).map_err(|e| {
            Box::new(ApiError::invalid_request(
                "the journey is not valid",
                &[("body", e.to_string())],
            ))
        })?;
        let now = now();
        let (gate, run_id, journey) = ws
            .project_gate_for_journey(&project_id, now)
            .map_err(workspace_error)?;
        let models = ws.models().ok_or_else(|| {
            Box::new(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "model_not_configured",
                "no model is configured: set OPENAI_API_KEY or MISTRAL_API_KEY and restart the server",
                Value::Null,
            ))
        })?;
        let engine = gate.engine_arc().clone();
        let stage_model = models
            .for_stage(&engine, &run_id, Stage::Journey)
            .map_err(|e| {
                Box::new(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "model_not_configured",
                    e.to_string(),
                    Value::Null,
                ))
            })?;
        let redactor = models.redactor();
        let tally = ValidityTally::default();
        run_describe(
            &DescribeConfig {
                engine: &engine,
                run_id: &run_id,
                journey: &journey,
                provider: stage_model.provider.as_ref(),
                model: &stage_model.model,
                redactor: &redactor,
                tally: &tally,
                now,
            },
            &JourneyForm {
                name: d.name,
                kind: d.kind,
                description: d.description,
                business_impact: d.business_impact,
                entry_point: d.entry_point,
            },
        )
        .map_err(journey_error)?;
        view(engine.graph().as_ref())?.ok_or_else(|| Box::new(ApiError::internal()))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StepBody {
    name: String,
    description: String,
    actor: String,
}

pub async fn update_step(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, position)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    blocking(move || {
        let b: StepBody = serde_json::from_slice(&body).map_err(|e| {
            Box::new(ApiError::invalid_request(
                "the step is not valid",
                &[("body", e.to_string())],
            ))
        })?;
        let position: u32 = position.parse().map_err(|_| {
            Box::new(ApiError::invalid_request(
                "the step is not valid",
                &[("position", "must be a whole number from 1".to_owned())],
            ))
        })?;
        let (gate, run_id) = ws.project_gate(&project_id).map_err(workspace_error)?;
        let engine = gate.engine_arc().clone();
        let redactor = ws
            .models()
            .map_or_else(sre_core::redact::Redactor::standard, |m| m.redactor());
        // The step's id is built from the run's journey id and its position.
        let journey_id = {
            let v = view(engine.graph().as_ref())?;
            v.and_then(|v| v["journey"]["id"].as_str().map(str::to_owned))
                .ok_or_else(|| Box::new(ApiError::not_found("no journey has been described yet")))?
        };
        let step = Id::new(format!("step:{journey_id}:{position}"))
            .map_err(|_| Box::new(ApiError::internal()))?;
        let node = edit_step(
            &engine,
            &run_id,
            &step,
            &StepEdit {
                name: b.name,
                description: b.description,
            },
            &b.actor,
            &redactor,
            now(),
        )
        .map_err(journey_error)?;
        Ok(node.body)
    })
    .await
}
