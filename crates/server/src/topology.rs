//! `getTopology` (S3.6): the project's service graph as the UI draws it: services, `CALLS` edges,
//! the evidence nodes they cite, and the open conflicts between sources (R5).
//!
//! Facts that are `proposed`, `verified` or `approved` are shown; `rejected` ones are not. The
//! screen exists so a person can check the graph against what they know before approving it, so
//! `proposed` facts must be visible here. Each fact keeps its envelope (source, confidence,
//! evidence reference, status) in `body.envelope` (R1).

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use graph::{GraphStore, NodeKind, StoredFact};
use serde_json::{Value, json};
use sre_core::Status;

use crate::error::ApiError;
use crate::workspace::{Workspace, WorkspaceError};

pub async fn get(
    State(workspace): State<Arc<dyn Workspace>>,
    Path(project_id): Path<String>,
) -> Response {
    let work = move || build(workspace.as_ref(), &project_id);
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(body)) => (StatusCode::OK, Json(body)).into_response(),
        Ok(Err(error)) => (*error).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}

fn workspace_error(e: WorkspaceError) -> Box<ApiError> {
    Box::new(match e {
        WorkspaceError::NoSuchProject(_) | WorkspaceError::NoRun(_) => {
            ApiError::not_found(e.to_string())
        }
        WorkspaceError::Failed { .. } => ApiError::internal(),
    })
}

/// A name for an evidence node, in the style of the contract's example.
pub(crate) fn evidence_name(body: &Value, id: &str) -> String {
    let locator = &body["locator"];
    let text = |k: &str| locator[k].as_str().unwrap_or("").to_owned();
    let short = |s: String| s.chars().take(8).collect::<String>();
    match locator["type"].as_str() {
        Some("code") => format!(
            "{}:{}-{}",
            text("file"),
            locator["line_start"],
            locator["line_end"]
        ),
        Some("trace") => format!(
            "trace {} span {}",
            short(text("trace_id")),
            short(text("span_id"))
        ),
        Some("manifest") => format!("{}: {}", text("file"), text("key")),
        Some("doc") => text("reference"),
        _ => id.to_owned(),
    }
}

/// `type:id` as stored in `conflicts`, as the API's `FactRef`.
fn fact_ref(stored: &str) -> Value {
    match stored.split_once(':') {
        Some((kind @ ("node" | "edge"), id)) => json!({"type": kind, "id": id}),
        _ => json!({"type": "node", "id": stored}),
    }
}

fn build(workspace: &dyn Workspace, project_id: &str) -> Result<Value, Box<ApiError>> {
    let graph: Arc<dyn GraphStore> = workspace
        .project_graph(project_id)
        .map_err(workspace_error)?;
    let conflicts = workspace
        .project_conflicts(project_id)
        .map_err(workspace_error)?;

    let mut services = Vec::new();
    let mut edges = Vec::new();
    let mut evidence: Vec<(String, Value)> = Vec::new();
    for status in [Status::Proposed, Status::Verified, Status::Approved] {
        let facts = graph
            .list_by_status(status)
            .map_err(|_| Box::new(ApiError::internal()))?;
        for fact in facts {
            match fact {
                StoredFact::Node(n) if n.kind == NodeKind::Service => {
                    let name = n.body["name"].as_str().unwrap_or(n.id.as_str()).to_owned();
                    services.push(json!({"kind": "service", "id": n.id.as_str(), "name": name, "body": n.body}));
                }
                StoredFact::Node(n) if n.kind == NodeKind::Evidence => {
                    evidence.push((n.id.as_str().to_owned(), n.body));
                }
                // Service to service only: the code stage's component-to-service edges belong to a
                // component's detail, not to the service graph.
                StoredFact::Edge(e)
                    if e.kind == graph::EdgeKind::Calls
                        && e.from.as_str().starts_with("service:") =>
                {
                    edges.push(json!({
                        "kind": "CALLS",
                        "id": format!("CALLS|{}|{}", e.from.as_str(), e.to.as_str()),
                        "from": e.from.as_str(),
                        "to": e.to.as_str(),
                        "body": e.body,
                    }));
                }
                _ => {}
            }
        }
    }

    // Only the evidence that a returned fact (or a conflict) points at.
    let mut wanted: BTreeSet<String> = BTreeSet::new();
    for f in services.iter().chain(edges.iter()) {
        if let Some(r) = f["body"]["envelope"]["evidence_ref"].as_str() {
            wanted.insert(r.to_owned());
        }
    }
    for c in &conflicts {
        if let Some(id) = c.losing_fact.strip_prefix("node:") {
            wanted.insert(id.to_owned());
        }
    }
    let mut nodes = services;
    evidence.sort_by(|a, b| a.0.cmp(&b.0));
    for (id, body) in evidence {
        if wanted.contains(&id) {
            let name = evidence_name(&body, &id);
            nodes.push(json!({"kind": "evidence", "id": id, "name": name, "body": body}));
        }
    }
    let key = |v: &Value| {
        (
            v["kind"].as_str().unwrap_or("").to_owned(),
            v["id"].as_str().unwrap_or("").to_owned(),
        )
    };
    nodes.sort_by_key(key);
    edges.sort_by_key(|v| v["id"].as_str().unwrap_or("").to_owned());

    let conflicts: Vec<Value> = conflicts
        .iter()
        .map(|c| {
            json!({
                "id": c.id,
                "winning_fact": fact_ref(&c.winning_fact),
                "losing_fact": fact_ref(&c.losing_fact),
                "reason": c.reason,
            })
        })
        .collect();
    Ok(json!({"nodes": nodes, "edges": edges, "conflicts": conflicts}))
}
