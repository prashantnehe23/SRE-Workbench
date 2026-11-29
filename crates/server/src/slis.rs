//! The SLI endpoints (S7.4): the SLIs with where they are measured, what they detect and what
//! telemetry they need, and a person's edit or drop of one. The instrumentation plan is worked out
//! from the span store on every read (S7.3).

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use graph::{Direction, EdgeKind, GraphStore, NodeKind, StoredFact};
use pipeline::instrumentation::{AddKind, Instrumentation, plan_all};
use pipeline::sli::{SliEdit, SliEditError, SliError, drop_sli, edit_sli};
use pipeline::stage::{StageEngine, StageError};
use pipeline::validator::{CodeSource, GitSource};
use serde_json::{Value, json};
use sre_core::redact::Redactor;
use sre_core::{GoodEvents, Id, Sli, SliScope, Status, Threshold, ValidEvents};

use crate::error::ApiError;
use crate::fmea::NoCode;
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

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// A stage failure (running the SLI stage) as an API error.
pub(crate) fn stage_failure(e: SliError) -> Failure {
    Box::new(match e {
        SliError::CostCap => ApiError::conflict("cost_cap", e.to_string()),
        SliError::InvalidOutput(_) | SliError::NoBoundary => ApiError::new(
            StatusCode::BAD_GATEWAY,
            "model_output_invalid",
            e.to_string(),
            Value::Null,
        ),
        SliError::Stage(StageError::Blocked { .. }) => {
            ApiError::conflict("stage_blocked", e.to_string())
        }
        SliError::Stage(StageError::IllegalTransition { .. }) => {
            ApiError::conflict("illegal_transition", e.to_string())
        }
        SliError::NoJourney => ApiError::not_found(e.to_string()),
        _ => ApiError::internal(),
    })
}

fn edit_failure(e: SliEditError) -> Failure {
    Box::new(match e {
        SliEditError::Invalid(m) => {
            ApiError::invalid_request("the SLI is not valid", &[("body", m)])
        }
        SliEditError::NotEditable(_) => ApiError::conflict("conflict", e.to_string()),
        SliEditError::NotFound(_) => ApiError::not_found(e.to_string()),
        SliEditError::Stage(StageError::NotFound { .. }) => ApiError::not_found(e.to_string()),
        _ => ApiError::internal(),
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

fn plan_json(p: &Instrumentation) -> Value {
    json!({
        "existing": p.existing,
        "existing_spans": p.existing_spans,
        "to_add": p.to_add.iter().map(|a| json!({
            "kind": match a.kind { AddKind::Span => "span", AddKind::Attribute => "attribute", AddKind::Metric => "metric" },
            "name": a.name,
            "where": a.location,
            "note": a.note,
        })).collect::<Vec<_>>(),
    })
}

/// One SLI as the API's `SliView`.
fn view(
    graph: &dyn GraphStore,
    node: &graph::NodeRecord,
    plan: Option<&Instrumentation>,
) -> Result<Value, Failure> {
    let internal = |_| Box::new(ApiError::internal());
    let mut measured_at = String::new();
    let mut position = json!({"service": "", "component": "", "calls": [], "called_by": []});
    let mut failure_modes: Vec<String> = Vec::new();
    for nb in graph
        .neighbours(&node.id, Direction::Outgoing, None)
        .map_err(internal)?
    {
        if nb.edge.status == Status::Rejected {
            continue;
        }
        match nb.edge.kind {
            EdgeKind::MeasuredAt => {
                measured_at = nb.node.id.as_str().to_owned();
                let calls: Vec<String> = graph
                    .neighbours(&nb.node.id, Direction::Outgoing, Some(EdgeKind::Calls))
                    .map_err(internal)?
                    .into_iter()
                    .map(|c| c.node.id.as_str().trim_start_matches("service:").to_owned())
                    .collect();
                // The services that call the service this component belongs to, so the card can show
                // what is upstream as well as downstream.
                let service_id = nb.node.body["service_id"].as_str().unwrap_or("");
                let mut called_by: Vec<String> = match Id::new(service_id) {
                    Ok(sid) => graph
                        .neighbours(&sid, Direction::Incoming, Some(EdgeKind::Calls))
                        .map_err(internal)?
                        .into_iter()
                        .filter(|c| {
                            c.node.kind == NodeKind::Service && c.edge.status != Status::Rejected
                        })
                        .map(|c| c.node.id.as_str().trim_start_matches("service:").to_owned())
                        .collect(),
                    Err(_) => vec![],
                };
                called_by.sort();
                called_by.dedup();
                position = json!({
                    "service": service_id.trim_start_matches("service:"),
                    "component": nb.node.body["name"].as_str().unwrap_or(""),
                    "calls": calls,
                    "called_by": called_by,
                });
            }
            EdgeKind::Detects => failure_modes.push(nb.node.id.as_str().to_owned()),
            _ => {}
        }
    }
    failure_modes.sort();
    let none = Instrumentation {
        existing: false,
        existing_spans: vec![],
        to_add: vec![],
    };
    Ok(json!({
        "sli": node.body,
        "measured_at": measured_at,
        "position": position,
        "failure_modes": failure_modes,
        "instrumentation": plan_json(plan.unwrap_or(&none)),
    }))
}

/// Every SLI that is not rejected, boundary first, then by id.
fn views(ws: &dyn Workspace, project_id: &str) -> Result<Vec<(Id, Value)>, Failure> {
    let (gate, _) = ws.project_gate(project_id).map_err(workspace_error)?;
    let engine = gate.engine();
    let redactor = ws
        .models()
        .map_or_else(Redactor::standard, |m| m.redactor());
    let plans = plan_all(engine, &redactor).map_err(|_| Box::new(ApiError::internal()))?;
    let mut nodes: Vec<(SliScope, graph::NodeRecord)> = Vec::new();
    for st in [Status::Proposed, Status::Verified, Status::Approved] {
        for f in engine
            .graph()
            .list_by_status(st)
            .map_err(|_| Box::new(ApiError::internal()))?
        {
            if let StoredFact::Node(n) = f
                && n.kind == NodeKind::Sli
                && let Ok(s) = serde_json::from_value::<Sli>(n.body.clone())
            {
                nodes.push((s.scope, n));
            }
        }
    }
    nodes.sort_by(|a, b| {
        let rank = |s: &SliScope| u8::from(*s == SliScope::Component);
        rank(&a.0)
            .cmp(&rank(&b.0))
            .then_with(|| a.1.id.cmp(&b.1.id))
    });
    let mut out = Vec::new();
    for (_, n) in nodes {
        let plan = plans.iter().find(|(id, _)| *id == n.id).map(|(_, p)| p);
        out.push((n.id.clone(), view(engine.graph().as_ref(), &n, plan)?));
    }
    Ok(out)
}

pub async fn list(
    State(ws): State<Arc<dyn Workspace>>,
    Path(project_id): Path<String>,
) -> Response {
    blocking(move || {
        let v: Vec<Value> = views(ws.as_ref(), &project_id)?
            .into_iter()
            .map(|x| x.1)
            .collect();
        Ok(json!({"slis": v}))
    })
    .await
}

fn bad(m: impl Into<String>) -> Failure {
    Box::new(ApiError::invalid_request(
        "the SLI is not valid",
        &[("body", m.into())],
    ))
}

pub async fn update(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, sli_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    blocking(move || {
        let v: Value = serde_json::from_slice(&body).map_err(|e| bad(e.to_string()))?;
        let obj = v
            .as_object()
            .ok_or_else(|| bad("the body must be an object"))?;
        const KNOWN: [&str; 8] = [
            "actor",
            "name",
            "scope",
            "valid",
            "good",
            "threshold",
            "dropped",
            "reason",
        ];
        if let Some(k) = obj.keys().find(|k| !KNOWN.contains(&k.as_str())) {
            return Err(bad(format!("unknown field `{k}`")));
        }
        let actor = obj
            .get("actor")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("`actor` is required"))?
            .to_owned();
        let id = Id::new(sli_id.clone()).map_err(|_| bad("the SLI id is not valid"))?;
        let (gate, run_id) = ws.project_gate(&project_id).map_err(workspace_error)?;
        let engine: &StageEngine = gate.engine();
        let redactor = ws
            .models()
            .map_or_else(Redactor::standard, |m| m.redactor());
        if obj.get("dropped").and_then(Value::as_bool) == Some(true) {
            if obj
                .keys()
                .any(|k| !["actor", "dropped", "reason"].contains(&k.as_str()))
            {
                return Err(bad("a dropped SLI takes no other change"));
            }
            let reason = obj.get("reason").and_then(Value::as_str).unwrap_or("");
            drop_sli(engine, &run_id, &id, &actor, reason, &redactor, now())
                .map_err(edit_failure)?;
        } else {
            if obj.contains_key("reason") {
                return Err(bad("`reason` is for dropping an SLI"));
            }
            let field = |k: &str| obj.get(k).filter(|v| !v.is_null());
            let edit = SliEdit {
                name: field("name").and_then(Value::as_str).map(str::to_owned),
                scope: field("scope")
                    .map(|v| {
                        serde_json::from_value::<SliScope>(v.clone())
                            .map_err(|e| bad(e.to_string()))
                    })
                    .transpose()?,
                valid: field("valid")
                    .map(|v| {
                        serde_json::from_value::<ValidEvents>(v.clone())
                            .map_err(|e| bad(e.to_string()))
                    })
                    .transpose()?,
                good: field("good")
                    .map(|v| {
                        serde_json::from_value::<GoodEvents>(v.clone())
                            .map_err(|e| bad(e.to_string()))
                    })
                    .transpose()?,
                threshold: match obj.get("threshold") {
                    None => None,
                    Some(Value::Null) => Some(None),
                    Some(t) => Some(Some(
                        serde_json::from_value::<Threshold>(t.clone())
                            .map_err(|e| bad(e.to_string()))?,
                    )),
                },
            };
            let git = ws
                .project_repo(&project_id)
                .map_err(workspace_error)?
                .map(GitSource::new);
            let no_code = NoCode;
            let code: &dyn CodeSource = match &git {
                Some(g) => g,
                None => &no_code,
            };
            edit_sli(
                engine,
                &run_id,
                &id,
                &edit,
                &actor,
                &redactor,
                Some(code),
                now(),
            )
            .map_err(edit_failure)?;
        }
        let node = engine
            .graph()
            .get_node(&id)
            .map_err(|_| Box::new(ApiError::internal()))?
            .ok_or_else(|| Box::new(ApiError::not_found("no such SLI")))?;
        let plans = plan_all(engine, &redactor).map_err(|_| Box::new(ApiError::internal()))?;
        view(
            engine.graph().as_ref(),
            &node,
            plans.iter().find(|(i, _)| *i == id).map(|(_, p)| p),
        )
    })
    .await
}
