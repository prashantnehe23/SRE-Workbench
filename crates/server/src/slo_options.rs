//! `getSloOptions` (S9.2): three candidate targets for an approved SLI, worked out in `core` from
//! its baseline. A model, if one is configured, only adds words to the explanation (R3); with none
//! the explanation is the code-written text and the numbers are the same.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use pipeline::baseline::{RunStatus, get as get_simulation, latest_done};
use pipeline::slo_options::{BaselineFacts, ExplainRun, explain};
use serde::Deserialize;
use serde_json::{Value, json};
use sre_core::budget::Counts;
use sre_core::slo_options::propose;
use sre_core::{Id, Sli, Status};

use crate::error::ApiError;
use crate::workspace::{Workspace, WorkspaceError};

type Failure = Box<ApiError>;

fn workspace_error(e: WorkspaceError) -> Failure {
    Box::new(match e {
        WorkspaceError::NoSuchProject(_) | WorkspaceError::NoRun(_) => {
            ApiError::not_found(e.to_string())
        }
        WorkspaceError::Failed { .. } => ApiError::internal(),
    })
}

fn internal<E>(_: E) -> Failure {
    Box::new(ApiError::internal())
}

#[derive(Deserialize)]
pub struct Params {
    simulation_id: Option<String>,
}

pub async fn get(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, sli_id)): Path<(String, String)>,
    Query(params): Query<Params>,
) -> Response {
    let r = tokio::task::spawn_blocking(move || -> Result<Value, Failure> {
        let conn = ws
            .project_spans(&project_id)
            .map_err(workspace_error)?
            .ok_or_else(|| Box::new(ApiError::internal()))?;
        let graph = ws.project_graph(&project_id).map_err(workspace_error)?;
        let id = Id::new(sli_id.clone())
            .map_err(|_| Box::new(ApiError::not_found(format!("no SLI `{sli_id}`"))))?;
        let node = graph
            .get_node(&id)
            .map_err(internal)?
            .ok_or_else(|| Box::new(ApiError::not_found(format!("no SLI `{sli_id}`"))))?;
        let sli: Sli = serde_json::from_value(node.body)
            .map_err(|_| Box::new(ApiError::not_found(format!("`{sli_id}` is not an SLI"))))?;
        if sli.envelope.status != Status::Approved {
            return Err(Box::new(ApiError::conflict(
                "sli_not_approved",
                "the SLI is not approved yet; approve the SLI stage before choosing a target",
            )));
        }

        let sim = match &params.simulation_id {
            Some(sid) => get_simulation(&conn, &project_id, sid)
                .map_err(internal)?
                .filter(|s| s.sli_id == sli_id)
                .ok_or_else(|| {
                    Box::new(ApiError::not_found(format!(
                        "no simulation `{sid}` of this SLI"
                    )))
                })?,
            None => latest_done(&conn, &project_id, &sli_id)
                .map_err(internal)?
                .ok_or_else(|| {
                    Box::new(ApiError::conflict(
                        "conflict",
                        "this SLI has no finished baseline yet; run a baseline first",
                    ))
                })?,
        };
        let baseline = match (sim.status, sim.baseline.as_ref()) {
            (RunStatus::Done, Some(b)) => b,
            _ => {
                return Err(Box::new(ApiError::conflict(
                    "conflict",
                    "that simulation has no finished baseline report",
                )));
            }
        };
        let counts = Counts {
            good: baseline.good,
            valid: baseline.valid,
        };
        let options = propose(counts).ok_or_else(|| {
            Box::new(ApiError::conflict(
                "conflict",
                "the baseline has no valid events, so no target can be worked out from it",
            ))
        })?;
        let observed_valid = baseline
            .observed
            .as_ref()
            .map(|o| o.valid)
            .filter(|n| *n > 0);
        let facts = BaselineFacts {
            baseline: counts,
            observed_valid,
        };

        // The model only adds words. If there is none, or anything about it fails, the numbers and
        // the code-written explanation stand.
        let explained = ws
            .project_gate(&project_id)
            .ok()
            .and_then(|(gate, run_id)| {
                let i = crate::stages::model_inputs(
                    ws.as_ref(),
                    &project_id,
                    &gate,
                    &run_id,
                    sre_core::Stage::Slo,
                )
                .ok()?;
                let redactor = i.models.redactor();
                let tally = llm::structured::ValidityTally::default();
                let run = ExplainRun {
                    graph: gate.engine().graph().as_ref(),
                    journey: &i.journey,
                    provider: i.model.provider.as_ref(),
                    model: &i.model.model,
                    redactor: &redactor,
                    tally: &tally,
                    budget_tokens: pipeline::context::DEFAULT_BUDGET_TOKENS,
                };
                Some(explain(Some(&run), &options, &facts))
            });
        let explained = explained.unwrap_or_else(|| explain(None, &options, &facts));

        Ok(json!({
            "sli_id": sli_id,
            "simulation_id": sim.id,
            "origin": "synthetic",
            "requires_production_observation": observed_valid.is_none(),
            "options": options.iter().map(|o| json!({
                "name": o.name.as_str(),
                "target": o.target.get(),
                "budget_events": o.budget_events,
                "budget_minutes": o.budget_minutes,
                "baseline_outcome": {
                    "met": o.baseline_met,
                    "ratio": o.baseline_ratio,
                    "budget_consumed_ratio": o.consumed,
                },
            })).collect::<Vec<_>>(),
            "explanation": explained.text,
        }))
    })
    .await;
    match r {
        Ok(Ok(v)) => (StatusCode::OK, Json(v)).into_response(),
        Ok(Err(e)) => (*e).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}

#[derive(Deserialize)]
pub struct TargetParams {
    target: f64,
    simulation_id: Option<String>,
}

/// `evaluateSloTarget` (S13.9): what any target from 98% to 99.99% would have meant against the
/// SLI's baseline, worked out by `core` (R13) for the fine-tune control. The SLI and baseline are
/// found as `getSloOptions` finds them.
pub async fn evaluate_target(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, sli_id)): Path<(String, String)>,
    Query(q): Query<TargetParams>,
) -> Response {
    let params = Params {
        simulation_id: q.simulation_id.clone(),
    };
    let wanted = q.target;
    let r = tokio::task::spawn_blocking(move || -> Result<Value, Failure> {
        if !(0.98..=0.9999).contains(&wanted) {
            return Err(Box::new(ApiError::invalid_request(
                "the target is out of range",
                &[("target", "must be from 0.98 to 0.9999".to_owned())],
            )));
        }
        let conn = ws
            .project_spans(&project_id)
            .map_err(workspace_error)?
            .ok_or_else(|| Box::new(ApiError::internal()))?;
        let graph = ws.project_graph(&project_id).map_err(workspace_error)?;
        let id = Id::new(sli_id.clone())
            .map_err(|_| Box::new(ApiError::not_found(format!("no SLI `{sli_id}`"))))?;
        let node = graph
            .get_node(&id)
            .map_err(internal)?
            .ok_or_else(|| Box::new(ApiError::not_found(format!("no SLI `{sli_id}`"))))?;
        let sli: Sli = serde_json::from_value(node.body)
            .map_err(|_| Box::new(ApiError::not_found(format!("`{sli_id}` is not an SLI"))))?;
        if sli.envelope.status != Status::Approved {
            return Err(Box::new(ApiError::conflict(
                "sli_not_approved",
                "the SLI is not approved yet; approve the SLI stage before choosing a target",
            )));
        }

        let sim = match &params.simulation_id {
            Some(sid) => get_simulation(&conn, &project_id, sid)
                .map_err(internal)?
                .filter(|s| s.sli_id == sli_id)
                .ok_or_else(|| {
                    Box::new(ApiError::not_found(format!(
                        "no simulation `{sid}` of this SLI"
                    )))
                })?,
            None => latest_done(&conn, &project_id, &sli_id)
                .map_err(internal)?
                .ok_or_else(|| {
                    Box::new(ApiError::conflict(
                        "conflict",
                        "this SLI has no finished baseline yet; run a baseline first",
                    ))
                })?,
        };
        let baseline = match (sim.status, sim.baseline.as_ref()) {
            (RunStatus::Done, Some(b)) => b,
            _ => {
                return Err(Box::new(ApiError::conflict(
                    "conflict",
                    "that simulation has no finished baseline report",
                )));
            }
        };
        let counts = Counts {
            good: baseline.good,
            valid: baseline.valid,
        };
        let target = sre_core::Target::new(wanted).map_err(|_| {
            Box::new(ApiError::invalid_request(
                "the target is not valid",
                &[("target", "must be a ratio below 1".to_owned())],
            ))
        })?;
        let f = sre_core::slo_options::evaluate(target, counts).ok_or_else(|| {
            Box::new(ApiError::conflict(
                "conflict",
                "the baseline has no valid events, so no target can be worked out from it",
            ))
        })?;
        Ok(json!({
            "target": f.target.get(),
            "budget_events": f.budget_events,
            "budget_minutes": f.budget_minutes,
            "baseline_ratio": f.baseline_ratio,
            "baseline_met": f.baseline_met,
            "consumed": f.consumed,
            "simulation_id": sim.id,
        }))
    })
    .await;
    match r {
        Ok(Ok(v)) => (axum::http::StatusCode::OK, Json(v)).into_response(),
        Ok(Err(e)) => (*e).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}
