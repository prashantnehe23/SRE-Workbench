//! The dashboard (S10.1): the journey, the service view and a marker on each component where an
//! SLI is measured, coloured by how its SLO's budget is doing. And the trail from an SLI back to its
//! SLO, the failure modes it detects and the evidence under them (invariant: every number is
//! traceable). All figures come from `core` through `pipeline::slo_status` (R13).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use graph::{Direction, EdgeKind, GraphStore, NodeKind, StoredFact};
use serde_json::{Value, json};
use sre_core::{Id, Status};

use crate::components::node_json;
use crate::error::ApiError;
use crate::topology::evidence_name;
use crate::workspace::{Workspace, WorkspaceError};

type Failure = Box<ApiError>;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn internal<E>(_: E) -> Failure {
    Box::new(ApiError::internal())
}

fn workspace_error(e: WorkspaceError) -> Failure {
    Box::new(match e {
        WorkspaceError::NoSuchProject(_) | WorkspaceError::NoRun(_) => {
            ApiError::not_found(e.to_string())
        }
        WorkspaceError::Failed { .. } => ApiError::internal(),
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

fn name_of(body: &Value, id: &str) -> String {
    body["name"].as_str().unwrap_or(id).to_owned()
}

/// Not rejected: enough for a citation or a link a person can follow.
fn live(status: Status) -> bool {
    status != Status::Rejected
}

/// Verified or approved: what a later stage may rest on (R4). Only these are shown as measurement
/// points or traced, so a proposed SLI never looks like an agreed one.
fn usable(status: Status) -> bool {
    matches!(status, Status::Verified | Status::Approved)
}

/// The SLIs that have a MEASURED_AT edge to a component, with that component.
fn measured(
    graph: &dyn GraphStore,
) -> Result<Vec<(graph::NodeRecord, graph::NodeRecord)>, Failure> {
    let mut slis = Vec::new();
    for st in [Status::Verified, Status::Approved] {
        for f in graph.list_by_status(st).map_err(internal)? {
            if let StoredFact::Node(n) = f
                && n.kind == NodeKind::Sli
            {
                slis.push(n);
            }
        }
    }
    slis.sort_by(|a, b| a.id.cmp(&b.id));
    let mut out = Vec::new();
    for sli in slis {
        let mut comp = None;
        for nb in graph
            .neighbours(&sli.id, Direction::Outgoing, Some(EdgeKind::MeasuredAt))
            .map_err(internal)?
        {
            if usable(nb.edge.status)
                && usable(nb.node.status)
                && nb.node.kind == NodeKind::Component
            {
                comp = Some(nb.node);
                break;
            }
        }
        if let Some(c) = comp {
            out.push((sli, c));
        }
    }
    Ok(out)
}

pub async fn get(State(ws): State<Arc<dyn Workspace>>, Path(project_id): Path<String>) -> Response {
    blocking(move || {
        let graph = ws.project_graph(&project_id).map_err(workspace_error)?;
        let journey = crate::journey::view(graph.as_ref())?.ok_or_else(|| {
            Box::new(ApiError::not_found(
                "no journey has been described for this project yet",
            ))
        })?;
        let (service_view, _) = crate::service_view::build(ws.as_ref(), &project_id)?;
        let (gate, _) = ws.project_gate(&project_id).map_err(workspace_error)?;
        let (statuses, synthetic) =
            pipeline::slo_status::for_project(gate.engine(), &project_id, now_secs())
                .map_err(internal)?;
        let mut markers = Vec::new();
        for (sli, comp) in measured(graph.as_ref())? {
            let service_id = comp.body["service_id"].as_str().unwrap_or("").to_owned();
            let service_name = Id::new(&service_id)
                .ok()
                .and_then(|id| graph.get_node(&id).ok().flatten())
                .map_or_else(
                    || service_id.trim_start_matches("service:").to_owned(),
                    |n| name_of(&n.body, n.id.as_str()),
                );
            let status = statuses.iter().find(|s| s.sli_id == sli.id.as_str());
            markers.push(json!({
                "component_id": comp.id.as_str(),
                "component_name": name_of(&comp.body, comp.id.as_str()),
                "service_id": service_id,
                "service_name": service_name,
                "sli_id": sli.id.as_str(),
                "slo_id": status.map(|s| s.slo_id.clone()),
                "state": status.map_or("no_data", |s| pipeline::slo_status::state_text(s.state)),
            }));
        }
        Ok(json!({
            "contains_synthetic_data": synthetic,
            "journey": journey,
            "service_view": service_view,
            "markers": markers,
            "slo_status": statuses.into_iter().map(|s| s.json).collect::<Vec<_>>(),
        }))
    })
    .await
}

/// From an SLI back to its SLO, the failure modes it detects and the evidence beneath them.
pub async fn evidence_trail(
    State(ws): State<Arc<dyn Workspace>>,
    Path((project_id, sli_id)): Path<(String, String)>,
) -> Response {
    blocking(move || {
        let graph = ws.project_graph(&project_id).map_err(workspace_error)?;
        let none = || Box::new(ApiError::not_found(format!("no SLI `{sli_id}`")));
        let id = Id::new(&sli_id).map_err(|_| none())?;
        let sli = graph
            .get_node(&id)
            .map_err(internal)?
            .filter(|n| n.kind == NodeKind::Sli && usable(n.status))
            .ok_or_else(none)?;
        let mut evidence_ids: BTreeSet<String> = BTreeSet::new();
        let cite = |ids: &mut BTreeSet<String>, n: &graph::NodeRecord| {
            if let Some(e) = n.body["envelope"]["evidence_ref"].as_str() {
                ids.insert(e.to_owned());
            }
        };
        cite(&mut evidence_ids, &sli);
        // The agreed SLO that targets it: an incoming TARGETS edge.
        let mut slo = None;
        for nb in graph
            .neighbours(&id, Direction::Incoming, Some(EdgeKind::Targets))
            .map_err(internal)?
        {
            if nb.node.kind == NodeKind::Slo && usable(nb.edge.status) && usable(nb.node.status) {
                slo = Some(nb.node);
                break;
            }
        }
        let mut modes = Vec::new();
        for nb in graph
            .neighbours(&id, Direction::Outgoing, Some(EdgeKind::Detects))
            .map_err(internal)?
        {
            if nb.node.kind == NodeKind::FailureMode
                && usable(nb.edge.status)
                && usable(nb.node.status)
            {
                cite(&mut evidence_ids, &nb.node);
                for s in graph
                    .neighbours(
                        &nb.node.id,
                        Direction::Outgoing,
                        Some(EdgeKind::SupportedBy),
                    )
                    .map_err(internal)?
                {
                    if s.node.kind == NodeKind::Evidence && live(s.edge.status) {
                        evidence_ids.insert(s.node.id.as_str().to_owned());
                    }
                }
                modes.push(nb.node);
            }
        }
        modes.sort_by(|a, b| a.id.cmp(&b.id));
        let mut evidence = Vec::new();
        for e in evidence_ids {
            if let Ok(eid) = Id::new(&e)
                && let Some(n) = graph.get_node(&eid).map_err(internal)?
                && n.kind == NodeKind::Evidence
                && live(n.status)
            {
                evidence.push(node_json(
                    "evidence",
                    evidence_name(&n.body, n.id.as_str()),
                    &n,
                ));
            }
        }
        Ok(json!({
            "sli": node_json("sli", name_of(&sli.body, sli.id.as_str()), &sli),
            "slo": slo.as_ref().map(|n| node_json("slo", name_of(&n.body, n.id.as_str()), n)),
            "failure_modes": modes
                .iter()
                .map(|n| node_json("failure_mode", name_of(&n.body, n.id.as_str()), n))
                .collect::<Vec<_>>(),
            "evidence": evidence,
        }))
    })
    .await
}
