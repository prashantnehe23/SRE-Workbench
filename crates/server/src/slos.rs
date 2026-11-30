//! The agreement record over HTTP (S9.3): create an SLO from an approved SLI with named approvers,
//! list the agreed SLOs and read one. The window is not a field: it is always 30 days rolling (R7).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use pipeline::gate::Role;
use pipeline::slo::{
    Approver, NewSlo, SloError, agree, approve_policy, edit_policy, get as get_slo,
    list as list_slos, origin_for, sli_of,
};
use pipeline::slo_export::{self, ExportError, Format};
use serde_json::{Value, json};
use sre_core::redact::Redactor;
use sre_core::{Id, Sli, Target};

use crate::error::ApiError;
use crate::workspace::{Workspace, WorkspaceError};

type Failure = Box<ApiError>;

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn workspace_error(e: WorkspaceError) -> Failure {
    Box::new(match e {
        WorkspaceError::NoSuchProject(_) | WorkspaceError::NoRun(_) => {
            ApiError::not_found(e.to_string())
        }
        WorkspaceError::Failed { .. } => ApiError::internal(),
    })
}

fn bad(field: &str, m: impl Into<String>) -> Failure {
    Box::new(ApiError::invalid_request(
        "the SLO is not valid",
        &[(field, m.into())],
    ))
}

fn failure(e: SloError) -> Failure {
    let message = e.to_string();
    Box::new(match e {
        SloError::NoSuchSli(_) | SloError::NoSuchSlo(_) => ApiError::not_found(message),
        SloError::NoPolicy => ApiError::conflict("conflict", message),
        SloError::Invalid(_) => {
            ApiError::invalid_request("the request is not valid", &[("body", message.clone())])
        }
        SloError::SliNotApproved => ApiError::conflict("sli_not_approved", message),
        SloError::ApproverRequired => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "approver_required",
            message,
            Value::Null,
        ),
        SloError::AlreadyAgreed(_) => ApiError::conflict("conflict", message),
        SloError::Store(_) => ApiError::internal(),
    })
}

async fn blocking<F>(status: StatusCode, work: F) -> Response
where
    F: FnOnce() -> Result<Value, Failure> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(body)) => (status, Json(body)).into_response(),
        Ok(Err(e)) => (*e).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}

/// Read the approvals: a name and a role each. A missing, empty or nameless list is
/// `approver_required`; something that is not shaped like an approval is a 400.
fn approvers(v: Option<&Value>) -> Result<Vec<Approver>, Failure> {
    let list = match v {
        None | Some(Value::Null) => return Err(failure(SloError::ApproverRequired)),
        Some(Value::Array(a)) => a,
        Some(_) => return Err(bad("approvals", "must be a list of {name, role}")),
    };
    let mut out = Vec::new();
    let mut nameless = false;
    for (i, a) in list.iter().enumerate() {
        let field = format!("approvals[{i}]");
        let o = a
            .as_object()
            .ok_or_else(|| bad(&field, "must be {name, role}"))?;
        if let Some(k) = o.keys().find(|k| !["name", "role"].contains(&k.as_str())) {
            return Err(bad(&field, format!("unknown field `{k}`")));
        }
        let name = o
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| bad(&field, "needs a name"))?;
        let role = o
            .get("role")
            .and_then(Value::as_str)
            .and_then(Role::parse)
            .ok_or_else(|| bad(&field, "role must be sre, development or business"))?;
        if name.trim().is_empty() {
            nameless = true;
        }
        out.push(Approver {
            name: name.to_owned(),
            role,
        });
    }
    if out.is_empty() || nameless {
        return Err(failure(SloError::ApproverRequired));
    }
    Ok(out)
}

/// The project's gate, or `None` when it exists but has not started a run: it then has no SLIs and
/// so no agreements (not an error).
fn gate_of(
    ws: &Arc<dyn Workspace>,
    project_id: &str,
) -> Result<Option<Arc<pipeline::gate::Gate>>, Failure> {
    match ws.project_gate(project_id) {
        Ok((gate, _)) => Ok(Some(gate)),
        Err(WorkspaceError::NoRun(_)) => Ok(None),
        Err(e) => Err(workspace_error(e)),
    }
}

pub async fn create(
    State(ws): State<Arc<dyn Workspace>>,
    Path(project_id): Path<String>,
    body: Bytes,
) -> Response {
    blocking(StatusCode::CREATED, move || {
        let v: Value = serde_json::from_slice(&body).map_err(|e| bad("body", e.to_string()))?;
        let obj = v
            .as_object()
            .ok_or_else(|| bad("body", "the body must be an object"))?;
        // No `window` or `window_days`: the window is 30 days rolling and not a choice (R7).
        if let Some(k) = obj.keys().find(|k| {
            !["sli_id", "target", "approvals", "error_budget_policy"].contains(&k.as_str())
        }) {
            return Err(bad("body", format!("unknown field `{k}`")));
        }
        let sli_id = obj
            .get("sli_id")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("sli_id", "is required"))?;
        let sli_id = Id::new(sli_id).map_err(|_| bad("sli_id", "is not a valid id"))?;
        let target = obj
            .get("target")
            .and_then(Value::as_f64)
            .ok_or_else(|| bad("target", "must be a number"))?;
        let target =
            Target::new(target).map_err(|_| bad("target", "must be above 0 and below 1"))?;
        let policy = match obj.get("error_budget_policy") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err(bad("error_budget_policy", "must be text or null")),
        };
        let approvers = approvers(obj.get("approvals"))?;

        let gate = ws.project_gate(&project_id).map_err(workspace_error)?.0;
        let redactor = ws
            .models()
            .map_or_else(Redactor::standard, |m| m.redactor());
        let conn = ws
            .project_spans(&project_id)
            .map_err(workspace_error)?
            .ok_or_else(|| Box::new(ApiError::internal()))?;
        // What backs it, for the label (R8), read from the SLI as it stands.
        let origin = match gate.engine().graph().get_node(&sli_id) {
            Ok(Some(n)) => serde_json::from_value::<Sli>(n.body)
                .map(|s| origin_for(&conn, &project_id, &s))
                .unwrap_or(pipeline::slo::Origin::Synthetic),
            _ => pipeline::slo::Origin::Synthetic,
        };
        let record = agree(
            gate.engine(),
            NewSlo {
                project_id: &project_id,
                sli_id: &sli_id,
                target,
                approvers,
                error_budget_policy: policy,
                origin,
                now: now(),
            },
            &redactor,
        )
        .map_err(failure)?;
        Ok(record.json())
    })
    .await
}

pub async fn list(
    State(ws): State<Arc<dyn Workspace>>,
    Path(project_id): Path<String>,
) -> Response {
    blocking(StatusCode::OK, move || {
        let Some(gate) = gate_of(&ws, &project_id)? else {
            return Ok(json!({"slos": []}));
        };
        let slos = list_slos(gate.engine(), &project_id).map_err(failure)?;
        Ok(json!({"slos": slos.iter().map(pipeline::slo::SloRecord::json).collect::<Vec<_>>()}))
    })
    .await
}

pub async fn get(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, slo_id)): Path<(String, String)>,
) -> Response {
    blocking(StatusCode::OK, move || {
        let none = || Box::new(ApiError::not_found(format!("no SLO `{slo_id}`")));
        let Some(gate) = gate_of(&ws, &project_id)? else {
            return Err(none());
        };
        let id = Id::new(slo_id.clone())
            .map_err(|_| Box::new(ApiError::not_found(format!("no SLO `{slo_id}`"))))?;
        get_slo(gate.engine(), &project_id, &id)
            .map_err(failure)?
            .map(|r| r.json())
            .ok_or_else(|| Box::new(ApiError::not_found(format!("no SLO `{slo_id}`"))))
    })
    .await
}

/// The SLO an id names, or 404. A project with no run has none.
fn find(
    ws: &Arc<dyn Workspace>,
    project_id: &str,
    slo_id: &str,
) -> Result<(Arc<pipeline::gate::Gate>, Id), Failure> {
    let none = || Box::new(ApiError::not_found(format!("no SLO `{slo_id}`")));
    let gate = gate_of(ws, project_id)?.ok_or_else(none)?;
    let id = Id::new(slo_id).map_err(|_| none())?;
    get_slo(gate.engine(), project_id, &id)
        .map_err(failure)?
        .ok_or_else(none)?;
    Ok((gate, id))
}

/// A draft error budget policy, written from the SLO's own numbers and the people who agreed it.
pub async fn policy_draft(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, slo_id)): Path<(String, String)>,
) -> Response {
    blocking(StatusCode::OK, move || {
        let (gate, id) = find(&ws, &project_id, &slo_id)?;
        let record = get_slo(gate.engine(), &project_id, &id)
            .map_err(failure)?
            .ok_or_else(|| Box::new(ApiError::not_found(format!("no SLO `{slo_id}`"))))?;
        Ok(json!({"draft": pipeline::slo_policy::draft(&record)}))
    })
    .await
}

/// Edit the error budget policy (audited). Nothing else about the SLO can be changed here.
pub async fn update(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, slo_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    blocking(StatusCode::OK, move || {
        let v: Value = serde_json::from_slice(&body).map_err(|e| bad("body", e.to_string()))?;
        let obj = v
            .as_object()
            .ok_or_else(|| bad("body", "the body must be an object"))?;
        if let Some(k) = obj
            .keys()
            .find(|k| !["actor", "error_budget_policy"].contains(&k.as_str()))
        {
            return Err(bad("body", format!("unknown field `{k}`")));
        }
        let actor = obj
            .get("actor")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("actor", "is required"))?;
        let policy = obj
            .get("error_budget_policy")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("error_budget_policy", "is required and must be text"))?;
        let (gate, id) = find(&ws, &project_id, &slo_id)?;
        let redactor = ws
            .models()
            .map_or_else(Redactor::standard, |m| m.redactor());
        edit_policy(
            gate.engine(),
            &project_id,
            &id,
            actor,
            policy,
            &redactor,
            now(),
        )
        .map(|r| r.json())
        .map_err(failure)
    })
    .await
}

/// A named person approves the policy as it now stands.
pub async fn approve(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, slo_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    blocking(StatusCode::OK, move || {
        let v: Value = serde_json::from_slice(&body).map_err(|e| bad("body", e.to_string()))?;
        let obj = v
            .as_object()
            .ok_or_else(|| bad("body", "the body must be an object"))?;
        if let Some(k) = obj.keys().find(|k| !["name", "role"].contains(&k.as_str())) {
            return Err(bad("body", format!("unknown field `{k}`")));
        }
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("name", "is required"))?;
        let role = obj
            .get("role")
            .and_then(Value::as_str)
            .and_then(Role::parse)
            .ok_or_else(|| bad("role", "must be sre, development or business"))?;
        let (gate, id) = find(&ws, &project_id, &slo_id)?;
        let redactor = ws
            .models()
            .map_or_else(Redactor::standard, |m| m.redactor());
        approve_policy(
            gate.engine(),
            &project_id,
            &id,
            &Approver {
                name: name.to_owned(),
                role,
            },
            &redactor,
            now(),
        )
        .map(|r| r.json())
        .map_err(failure)
    })
    .await
}

/// An SLO as OpenSLO YAML or Prometheus rules (R15).
pub async fn export(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, slo_id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let format = match q.get("format").map(String::as_str) {
        Some("openslo") => Format::OpenSlo,
        Some("prometheus") => Format::Prometheus,
        _ => {
            return (*bad("format", "must be `openslo` or `prometheus`")).into_response();
        }
    };
    let work = move || -> Result<String, Failure> {
        let (gate, id) = find(&ws, &project_id, &slo_id)?;
        let record = get_slo(gate.engine(), &project_id, &id)
            .map_err(failure)?
            .ok_or_else(|| Box::new(ApiError::not_found(format!("no SLO `{slo_id}`"))))?;
        let sli = sli_of(gate.engine(), &record).map_err(failure)?;
        slo_export::export(&record, &sli, format).map_err(|e| {
            Box::new(match e {
                ExportError::NotExportable(_) => {
                    ApiError::conflict("not_exportable", e.to_string())
                }
                ExportError::Render(_) => ApiError::internal(),
            })
        })
    };
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(text)) => (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "application/yaml")],
            text,
        )
            .into_response(),
        Ok(Err(e)) => (*e).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}
