//! S13.4: `getServiceMap`, the one map every design step adds to. For each service on the chosen lens
//! ("journey": the service view; "all": everything seen) it serves what the overlays show, so the UI
//! does no counting or arithmetic of its own (R3, R13):
//!
//! * criticality: the service view's label and criticality score (R20), journey services only;
//! * requests, error rate and p95 latency from the stored spans of the service's server and consumer
//!   spans (p95 is for display only, R6);
//! * failure modes in the High and Critical bands (`core::priority`), readable ones only (R4);
//! * SLI measurement points: readable SLIs measured at one of the service's components.
//!
//! Calls carry their mode (sync or async) and whether a source conflict touches them (R5).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use graph::{EdgeKind, NodeKind, StoredFact};
use serde::Deserialize;
use serde_json::{Value, json};
use sre_core::priority::Band;
use sre_core::{FailureMode, Status};

use crate::error::ApiError;
use crate::workspace::{Workspace, WorkspaceError};

type Failure = Box<ApiError>;

#[derive(Deserialize)]
pub struct Params {
    lens: Option<String>,
}

fn workspace_error(e: WorkspaceError) -> Failure {
    Box::new(match e {
        WorkspaceError::NoSuchProject(_) | WorkspaceError::NoRun(_) => {
            ApiError::not_found(e.to_string())
        }
        WorkspaceError::Failed { .. } => ApiError::internal(),
    })
}

fn status_text(s: Status) -> &'static str {
    match s {
        Status::Proposed => "proposed",
        Status::Verified => "verified",
        Status::Approved => "approved",
        Status::Rejected => "rejected",
    }
}

fn internal<E>(_: E) -> Failure {
    Box::new(ApiError::internal())
}

/// Requests, error rate and p95 (ms) of a service's server and consumer spans. `None` without spans.
fn span_figures(
    conn: &rusqlite::Connection,
    service: &str,
) -> Result<Option<(u64, f64, f64)>, Failure> {
    let mut st = conn
        .prepare(
            "SELECT end_unix_nano - start_unix_nano, status_code FROM spans \
             WHERE service = ?1 AND kind IN ('server', 'consumer')",
        )
        .map_err(internal)?;
    let rows = st
        .query_map([service], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .map_err(internal)?;
    let mut durations: Vec<i64> = Vec::new();
    let mut errors: u64 = 0;
    for row in rows {
        let (d, status) = row.map_err(internal)?;
        durations.push(d.max(0));
        errors += u64::from(status.as_deref() == Some("ERROR"));
    }
    if durations.is_empty() {
        return Ok(None);
    }
    durations.sort_unstable();
    let n = durations.len();
    // Nearest rank: the smallest value at or above 95% of the spans. Display only (R6).
    let rank = (n * 95).div_ceil(100).max(1) - 1;
    let p95_ms = durations[rank.min(n - 1)] as f64 / 1_000_000.0;
    Ok(Some((n as u64, errors as f64 / n as f64, p95_ms)))
}

fn build(ws: &dyn Workspace, project_id: &str, lens: &str) -> Result<Value, Failure> {
    let graph = ws.project_graph(project_id).map_err(workspace_error)?;

    // The journey's services, with their criticality, when the service view can be built.
    let journey = crate::service_view::build(ws, project_id)
        .ok()
        .map(|(v, _)| v);
    let mut criticality: BTreeMap<String, Value> = BTreeMap::new();
    let mut journey_edges: Vec<Value> = Vec::new();
    if let Some(v) = &journey {
        for s in v["services"].as_array().into_iter().flatten() {
            if let Some(id) = s["service"]["id"].as_str() {
                criticality.insert(
                    id.to_owned(),
                    json!({"label": s["label"], "score": s["score"]}),
                );
            }
        }
        journey_edges = v["edges"].as_array().cloned().unwrap_or_default();
    }

    // Every fact the map may show, and which are readable (R4).
    let mut services: BTreeMap<String, (String, Status)> = BTreeMap::new();
    let mut calls: BTreeMap<String, (String, String, Value, Status)> = BTreeMap::new();
    let mut component_service: BTreeMap<String, String> = BTreeMap::new();
    let mut failure_modes: Vec<FailureMode> = Vec::new();
    let mut slis: BTreeSet<String> = BTreeSet::new();
    let mut measured: Vec<(String, String)> = Vec::new();
    for status in [Status::Proposed, Status::Verified, Status::Approved] {
        let readable = status != Status::Proposed;
        for fact in graph.list_by_status(status).map_err(internal)? {
            match fact {
                StoredFact::Node(n) if n.kind == NodeKind::Service => {
                    let name = n.body["name"].as_str().unwrap_or(n.id.as_str()).to_owned();
                    services.insert(n.id.as_str().to_owned(), (name, status));
                }
                StoredFact::Node(n) if n.kind == NodeKind::Component && readable => {
                    if let Some(svc) = n.body["service_id"].as_str() {
                        component_service.insert(n.id.as_str().to_owned(), svc.to_owned());
                    }
                }
                StoredFact::Node(n) if n.kind == NodeKind::FailureMode && readable => {
                    if let Ok(fm) = serde_json::from_value::<FailureMode>(n.body) {
                        failure_modes.push(fm);
                    }
                }
                StoredFact::Node(n) if n.kind == NodeKind::Sli && readable => {
                    slis.insert(n.id.as_str().to_owned());
                }
                StoredFact::Edge(e) if e.kind == EdgeKind::MeasuredAt && readable => {
                    measured.push((e.from.as_str().to_owned(), e.to.as_str().to_owned()));
                }
                StoredFact::Edge(e)
                    if e.kind == EdgeKind::Calls && e.from.as_str().starts_with("service:") =>
                {
                    let id = format!("CALLS|{}|{}", e.from.as_str(), e.to.as_str());
                    calls.insert(
                        id,
                        (
                            e.from.as_str().to_owned(),
                            e.to.as_str().to_owned(),
                            e.body,
                            status,
                        ),
                    );
                }
                _ => {}
            }
        }
    }

    let on_journey: BTreeSet<String> = criticality.keys().cloned().collect();
    let shown: Vec<String> = if lens == "all" {
        services.keys().cloned().collect()
    } else {
        services
            .keys()
            .filter(|id| on_journey.contains(*id))
            .cloned()
            .collect()
    };
    let shown_set: BTreeSet<&str> = shown.iter().map(String::as_str).collect();

    // Failure modes and SLI points by service.
    let mut fm_counts: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for fm in &failure_modes {
        let Some(svc) = component_service.get(fm.component_id.as_str()) else {
            continue;
        };
        let c = fm_counts.entry(svc.clone()).or_default();
        match fm.priority().band {
            Band::Critical => c.0 += 1,
            Band::High => c.1 += 1,
            _ => {}
        }
    }
    let mut sli_points: BTreeMap<String, u64> = BTreeMap::new();
    for (sli, at) in &measured {
        if !slis.contains(sli) {
            continue;
        }
        if let Some(svc) = component_service.get(at) {
            *sli_points.entry(svc.clone()).or_default() += 1;
        }
    }

    let spans = ws.project_spans(project_id).map_err(workspace_error)?;
    let mut nodes = Vec::new();
    for id in &shown {
        let (name, status) = &services[id];
        let figures = match &spans {
            Some(conn) => span_figures(conn, name)?,
            None => None,
        };
        let (fc, fh) = fm_counts.get(id).copied().unwrap_or_default();
        nodes.push(json!({
            "id": id,
            "name": name,
            "status": status_text(*status),
            "on_journey": on_journey.contains(id),
            "criticality": criticality.get(id).cloned().unwrap_or(Value::Null),
            "requests": figures.map(|f| f.0),
            "error_rate": figures.map(|f| f.1),
            "p95_ms": figures.map(|f| f.2),
            "failure_modes": {"critical": fc, "high": fh},
            "sli_points": sli_points.get(id).copied().unwrap_or(0),
        }));
    }

    // Calls: the journey's from the service view, or every service-to-service call seen.
    let conflicted: BTreeSet<String> = ws
        .project_conflicts(project_id)
        .map_err(workspace_error)?
        .iter()
        .flat_map(|c| [c.winning_fact.clone(), c.losing_fact.clone()])
        .filter_map(|f| f.strip_prefix("edge:").map(str::to_owned))
        .collect();
    let mut edges = Vec::new();
    let mut add_edge = |id: &str, from: &str, to: &str, body: &Value, status: &str| {
        if !shown_set.contains(from) || !shown_set.contains(to) {
            return;
        }
        let mode = if body["mode"].as_str() == Some("async") {
            "async"
        } else {
            "sync"
        };
        edges.push(json!({
            "id": id,
            "from": from,
            "to": to,
            "mode": mode,
            "protocol": body["protocol"].as_str().unwrap_or(""),
            "status": status,
            "conflicted": conflicted.contains(id),
        }));
    };
    if lens == "all" {
        for (id, (from, to, body, status)) in &calls {
            add_edge(id, from, to, body, status_text(*status));
        }
    } else {
        for e in &journey_edges {
            let (Some(id), Some(from), Some(to)) =
                (e["id"].as_str(), e["from"].as_str(), e["to"].as_str())
            else {
                continue;
            };
            let status = e["body"]["envelope"]["status"]
                .as_str()
                .unwrap_or("verified");
            add_edge(id, from, to, &e["body"], status);
        }
    }

    Ok(json!({
        "lens": lens,
        "journey_available": journey.is_some(),
        "nodes": nodes,
        "edges": edges,
    }))
}

/// `getServiceMap`.
pub async fn get(
    State(ws): State<Arc<dyn Workspace>>,
    Path(project_id): Path<String>,
    Query(params): Query<Params>,
) -> Response {
    let lens = params.lens.unwrap_or_else(|| "journey".into());
    if lens != "journey" && lens != "all" {
        return ApiError::invalid_request(
            "unknown lens",
            &[("lens", format!("`{lens}` is not journey or all"))],
        )
        .into_response();
    }
    let work = move || build(ws.as_ref(), &project_id, &lens);
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(v)) => (StatusCode::OK, Json(v)).into_response(),
        Ok(Err(e)) => (*e).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}
