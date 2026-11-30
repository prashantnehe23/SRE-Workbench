//! The service view endpoints (S5.3): the journey's services ranked by criticality score, and a
//! person's override of a label. The ranking is computed from the graph and the spans on each
//! request (a query, not a copy); only the overrides are stored.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use pipeline::criticality::CriticalityConfig;
use pipeline::projection::ProjectionConfig;
use pipeline::service_view::{
    OverrideRequest, RankedService, ServiceViewError, rank, set_override,
};
use pipeline::stage::StageError;
use serde::Deserialize;
use serde_json::{Value, json};
use sre_core::{CriticalityLabel, Id};

use crate::error::ApiError;
use crate::journey::view as journey_view;
use crate::workspace::{Workspace, WorkspaceError};

type Failure = Box<ApiError>;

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

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn error(e: ServiceViewError) -> Failure {
    Box::new(match e {
        ServiceViewError::Invalid(m) => {
            ApiError::invalid_request("the override is not valid", &[("body", m)])
        }
        ServiceViewError::NotEditable(_) => ApiError::conflict("conflict", e.to_string()),
        ServiceViewError::NotFound(_) => ApiError::not_found(e.to_string()),
        ServiceViewError::Stage(StageError::IllegalTransition { .. }) => {
            ApiError::conflict("illegal_transition", e.to_string())
        }
        ServiceViewError::Stage(StageError::Blocked { .. }) => {
            ApiError::conflict("stage_blocked", e.to_string())
        }
        ServiceViewError::Stage(_) | ServiceViewError::Graph(_) | ServiceViewError::Query(_) => {
            ApiError::internal()
        }
    })
}

fn label_json(l: CriticalityLabel) -> Value {
    json!(l)
}

fn input_json(i: &pipeline::criticality::Input) -> Value {
    json!({"value": i.value, "basis": i.basis, "evidence": i.evidence})
}

fn service_json(r: &RankedService) -> Value {
    let i = &r.scored.inputs;
    let evidence: BTreeSet<&String> = [
        &i.share,
        &i.synchronous,
        &i.failure_propagates,
        &i.no_alternative_path,
    ]
    .into_iter()
    .flat_map(|x| x.evidence.iter())
    .collect();
    let name = r.node.body["name"].as_str().unwrap_or(r.node.id.as_str());
    json!({
        "service": {"kind": "service", "id": r.node.id.as_str(), "name": name, "body": r.node.body},
        "score": r.scored.score,
        "label": label_json(r.label),
        "computed_label": label_json(r.computed_label),
        "overridden": r.override_fact.is_some(),
        "label_override": r.override_fact.as_ref().map_or(Value::Null, |n| n.body.clone()),
        "traces": r.traces,
        "inputs": {
            "share": input_json(&i.share),
            "synchronous": input_json(&i.synchronous),
            "failure_propagates": input_json(&i.failure_propagates),
            "no_alternative_path": input_json(&i.no_alternative_path),
        },
        "evidence": evidence,
    })
}

/// The ranked view, as the API's `ServiceView`.
pub(crate) fn build(
    ws: &dyn Workspace,
    project_id: &str,
) -> Result<(Value, Vec<RankedService>), Failure> {
    let graph = ws.project_graph(project_id).map_err(workspace_error)?;
    let journey = journey_view(graph.as_ref())?.ok_or_else(|| {
        Box::new(ApiError::not_found(
            "no journey has been described for this project yet",
        ))
    })?;
    let entry = journey["journey"]["entry_point"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let spans = ws
        .project_spans(project_id)
        .map_err(workspace_error)?
        .ok_or_else(|| Box::new(ApiError::internal()))?;
    let ranked = rank(
        graph.as_ref(),
        &spans,
        &entry,
        &ProjectionConfig::default(),
        &CriticalityConfig::default(),
    )
    .map_err(|e| match e {
        // An entry point that is not `<service> <span name>` is the person's to fix.
        ServiceViewError::Query(m) if m.contains("entry point") => {
            Box::new(ApiError::invalid_request(
                "the journey's entry point cannot be used",
                &[("entry_point", m)],
            ))
        }
        other => error(other),
    })?;
    let edges: Vec<Value> = ranked
        .view
        .calls
        .iter()
        .map(|c| {
            json!({
                "kind": "CALLS",
                "id": format!("CALLS|{}|{}", c.edge.from.as_str(), c.edge.to.as_str()),
                "from": c.edge.from.as_str(),
                "to": c.edge.to.as_str(),
                "body": c.edge.body,
            })
        })
        .collect();
    let body = json!({
        "journey_id": journey["journey"]["id"],
        "entry_point": entry,
        "traces": ranked.view.traces,
        "steps": journey["steps"],
        "services": ranked.services.iter().map(service_json).collect::<Vec<_>>(),
        "edges": edges,
        "excluded": ranked.view.excluded,
        "unreadable_services": ranked.view.unreadable_services,
    });
    Ok((body, ranked.services))
}

pub async fn get(State(ws): State<Arc<dyn Workspace>>, Path(project_id): Path<String>) -> Response {
    blocking(move || build(ws.as_ref(), &project_id).map(|(v, _)| v)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    label: CriticalityLabel,
    reason: String,
    actor: String,
}

pub async fn override_label(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, service)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    blocking(move || {
        let b: Body = serde_json::from_slice(&body).map_err(|e| {
            Box::new(ApiError::invalid_request(
                "the override is not valid",
                &[("body", e.to_string())],
            ))
        })?;
        let (gate, run_id) = ws.project_gate(&project_id).map_err(workspace_error)?;
        let engine = gate.engine();
        let journey = journey_view(engine.graph().as_ref())?
            .ok_or_else(|| Box::new(ApiError::not_found("no journey has been described yet")))?;
        let entry = journey["journey"]["entry_point"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let id = if service.starts_with("service:") {
            service.clone()
        } else {
            format!("service:{service}")
        };
        let service_id = Id::new(id.clone()).map_err(|_| {
            Box::new(ApiError::invalid_request(
                "the override is not valid",
                &[("serviceId", "is not a service id".to_owned())],
            ))
        })?;
        let redactor = ws
            .models()
            .map_or_else(sre_core::redact::Redactor::standard, |m| m.redactor());
        set_override(
            engine,
            &run_id,
            &OverrideRequest {
                service: service_id,
                label: b.label,
                reason: b.reason,
                actor: b.actor,
            },
            &redactor,
            &entry,
            now(),
        )
        .map_err(error)?;
        let (_, ranked) = build(ws.as_ref(), &project_id)?;
        let mine = ranked
            .iter()
            .find(|r| r.node.id.as_str() == id)
            .ok_or_else(|| Box::new(ApiError::internal()))?;
        Ok(service_json(mine))
    })
    .await
}
