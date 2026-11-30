//! The component detail view's endpoints (S4.4): list components, read one with its rules, calls and
//! evidence, and edit or reject a rule. The facts shown include `proposed` ones, each with its
//! source, confidence and status in `body.envelope`: a rule whose citation did not verify is shown
//! as such, never hidden. Edits go through `pipeline::rules`, which writes `human` facts that the
//! validator checks (R2).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use graph::{EdgeKind, GraphStore, NodeKind, NodeRecord, StoredFact};
use pipeline::rules::{RuleEdit, RuleEditError, edit_rule, reject_rule as reject};
use pipeline::stage::StageError;
use pipeline::validator::{CodeSource, GitSource};
use serde::Deserialize;
use serde_json::{Value, json};
use sre_core::redact::Redactor;
use sre_core::{Id, RuleKind, Status};

use crate::error::ApiError;
use crate::topology::evidence_name;
use crate::workspace::{Workspace, WorkspaceError};

type Failure = Box<ApiError>;

async fn blocking<F>(work: F) -> Response
where
    F: FnOnce() -> Result<Value, Failure> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(body)) => (StatusCode::OK, Json(body)).into_response(),
        Ok(Err(error)) => (*error).into_response(),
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

pub(crate) fn node_json(kind: &str, name: String, n: &NodeRecord) -> Value {
    json!({"kind": kind, "id": n.id.as_str(), "name": name, "body": n.body})
}

/// Every non-rejected fact, as `proposed`, `verified` and `approved` ones.
fn live_facts(graph: &dyn GraphStore) -> Result<Vec<StoredFact>, Failure> {
    let mut out = Vec::new();
    for status in [Status::Proposed, Status::Verified, Status::Approved] {
        out.extend(
            graph
                .list_by_status(status)
                .map_err(|_| Box::new(ApiError::internal()))?,
        );
    }
    Ok(out)
}

pub async fn list(
    State(workspace): State<Arc<dyn Workspace>>,
    Path(project_id): Path<String>,
) -> Response {
    blocking(move || {
        let graph = workspace
            .project_graph(&project_id)
            .map_err(workspace_error)?;
        let mut components: Vec<Value> = live_facts(graph.as_ref())?
            .into_iter()
            .filter_map(|f| match f {
                StoredFact::Node(n) if n.kind == NodeKind::Component => {
                    let name = n.body["name"].as_str().unwrap_or(n.id.as_str()).to_owned();
                    Some(node_json("component", name, &n))
                }
                _ => None,
            })
            .collect();
        components.sort_by_key(|c| c["id"].as_str().unwrap_or("").to_owned());
        Ok(json!({"components": components}))
    })
    .await
}

pub async fn get(
    State(workspace): State<Arc<dyn Workspace>>,
    Path((project_id, component_id)): Path<(String, String)>,
) -> Response {
    blocking(move || {
        let graph = workspace
            .project_graph(&project_id)
            .map_err(workspace_error)?;
        let facts = live_facts(graph.as_ref())?;
        let mut component = None;
        let mut rules = Vec::new();
        let mut calls = Vec::new();
        // What the returned facts cite, and every evidence node there is.
        let mut wanted: BTreeSet<String> = BTreeSet::new();
        let mut all_evidence: Vec<NodeRecord> = Vec::new();
        let mut cite = |body: &Value| {
            if let Some(r) = body["envelope"]["evidence_ref"].as_str() {
                wanted.insert(r.to_owned());
            }
        };
        for f in facts {
            match f {
                StoredFact::Node(n)
                    if n.kind == NodeKind::Component && n.id.as_str() == component_id =>
                {
                    cite(&n.body);
                    let name = n.body["name"].as_str().unwrap_or(n.id.as_str()).to_owned();
                    component = Some(node_json("component", name, &n));
                }
                StoredFact::Node(n)
                    if n.kind == NodeKind::Rule
                        && n.body["component_id"] == component_id.as_str() =>
                {
                    cite(&n.body);
                    let name = n.body["statement"]
                        .as_str()
                        .unwrap_or(n.id.as_str())
                        .to_owned();
                    rules.push(node_json("rule", name, &n));
                }
                StoredFact::Node(n) if n.kind == NodeKind::Evidence => all_evidence.push(n),
                StoredFact::Edge(e)
                    if e.kind == EdgeKind::Calls && e.from.as_str() == component_id =>
                {
                    cite(&e.body);
                    calls.push(json!({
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
        let component = component.ok_or_else(|| {
            Box::new(ApiError::not_found(format!(
                "component `{component_id}` does not exist"
            )))
        })?;
        let mut cited: Vec<Value> = all_evidence
            .iter()
            .filter(|n| wanted.contains(n.id.as_str()))
            .map(|n| node_json("evidence", evidence_name(&n.body, n.id.as_str()), n))
            .collect();
        cited.sort_by_key(|c| c["id"].as_str().unwrap_or("").to_owned());
        rules.sort_by_key(|c| c["id"].as_str().unwrap_or("").to_owned());
        calls.sort_by_key(|c| c["id"].as_str().unwrap_or("").to_owned());
        Ok(json!({"component": component, "calls": calls, "rules": rules, "evidence": cited}))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditBody {
    editor_name: String,
    kind: RuleKind,
    statement: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RejectBody {
    editor_name: String,
    reason: Option<String>,
}

fn invalid(issue: &str, why: String) -> Failure {
    Box::new(ApiError::invalid_request(
        "the request is not valid",
        &[(issue, why)],
    ))
}

fn rule_error(e: RuleEditError) -> Failure {
    Box::new(match e {
        RuleEditError::Invalid(m) => {
            ApiError::invalid_request("the request is not valid", &[("body", m)])
        }
        RuleEditError::NotFound(_) => ApiError::not_found(e.to_string()),
        RuleEditError::NotEditable(_) => ApiError::conflict("conflict", e.to_string()),
        RuleEditError::Stage(StageError::NotFound { .. }) => ApiError::not_found(e.to_string()),
        _ => ApiError::internal(),
    })
}

/// The redactor that knows the configured keys (R12), or the built-in patterns without a model.
fn keyed_redactor(workspace: &dyn Workspace) -> Redactor {
    workspace
        .models()
        .map_or_else(Redactor::standard, |m| m.redactor())
}

fn rule_id(raw: &str) -> Result<Id, Failure> {
    Id::new(raw).map_err(|_| Box::new(ApiError::not_found(format!("rule `{raw}` does not exist"))))
}

pub async fn update_rule(
    State(workspace): State<Arc<dyn Workspace>>,
    Path((project_id, rule)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    blocking(move || {
        let mut parsed: EditBody =
            serde_json::from_slice(&body).map_err(|e| invalid("body", e.to_string()))?;
        // R12: what a person types is stored and audited; a configured key is removed first.
        let redactor = keyed_redactor(workspace.as_ref());
        parsed.statement = redactor.redact(&parsed.statement);
        parsed.editor_name = redactor.redact(&parsed.editor_name);
        let id = rule_id(&rule)?;
        let (gate, run_id) = workspace
            .project_gate(&project_id)
            .map_err(workspace_error)?;
        let repo = workspace
            .project_repo(&project_id)
            .map_err(workspace_error)?;
        let git = repo.map(GitSource::new);
        let edited = edit_rule(
            gate.engine(),
            &run_id,
            &id,
            &RuleEdit {
                statement: parsed.statement,
                kind: parsed.kind,
            },
            &parsed.editor_name,
            git.as_ref()
                .map(|g| g as &dyn pipeline::validator::CodeSource),
            now(),
        )
        .map_err(rule_error)?;
        let name = edited.rule.body["statement"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        Ok(json!({
            "rule": node_json("rule", name, &edited.rule),
            "unverified_reason": edited.unverified,
        }))
    })
    .await
}

pub async fn reject_rule(
    State(workspace): State<Arc<dyn Workspace>>,
    Path((project_id, rule)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    blocking(move || {
        let mut parsed: RejectBody =
            serde_json::from_slice(&body).map_err(|e| invalid("body", e.to_string()))?;
        // R12: what a person types is stored and audited; a configured key is removed first.
        let redactor = keyed_redactor(workspace.as_ref());
        parsed.reason = parsed.reason.map(|r| redactor.redact(&r));
        parsed.editor_name = redactor.redact(&parsed.editor_name);
        let id = rule_id(&rule)?;
        let (gate, run_id) = workspace
            .project_gate(&project_id)
            .map_err(workspace_error)?;
        let node = reject(
            gate.engine(),
            &run_id,
            &id,
            &parsed.editor_name,
            parsed.reason.as_deref(),
            now(),
        )
        .map_err(rule_error)?;
        let name = node.body["statement"].as_str().unwrap_or("").to_owned();
        Ok(node_json("rule", name, &node))
    })
    .await
}

/// Most lines of a cited span returned.
const MAX_EXCERPT: usize = 200;

/// `getEvidence`: an evidence node and, for code, the cited lines at the commit the fact cites.
pub async fn evidence(
    State(workspace): State<Arc<dyn Workspace>>,
    Path((project_id, evidence_id)): Path<(String, String)>,
) -> Response {
    blocking(move || {
        let graph = workspace
            .project_graph(&project_id)
            .map_err(workspace_error)?;
        let repo = workspace
            .project_repo(&project_id)
            .map_err(workspace_error)?;
        let not_found = || {
            Box::new(ApiError::not_found(format!(
                "evidence `{evidence_id}` does not exist"
            )))
        };
        let id = Id::new(&evidence_id).map_err(|_| not_found())?;
        let node = graph
            .get_node(&id)
            .map_err(|_| Box::new(ApiError::internal()))?
            .filter(|n| n.kind == NodeKind::Evidence && n.status != Status::Rejected)
            .ok_or_else(not_found)?;
        let name = evidence_name(&node.body, node.id.as_str());
        let locator = &node.body["locator"];
        let excerpt: Option<String> = if locator["type"] == "code" {
            let (file, a, b) = (
                locator["file"].as_str().unwrap_or(""),
                locator["line_start"].as_u64().unwrap_or(0) as usize,
                locator["line_end"].as_u64().unwrap_or(0) as usize,
            );
            let commit = node.body["envelope"]["commit"].as_str().unwrap_or("");
            repo.and_then(|r| GitSource::new(r).file_at(commit, file).ok().flatten())
                .map(|text| {
                    text.lines()
                        .enumerate()
                        .skip(a.saturating_sub(1))
                        .take(b.saturating_sub(a.saturating_sub(1)).min(MAX_EXCERPT))
                        .map(|(i, l)| format!("{}: {l}", i + 1))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .filter(|t| !t.is_empty())
                // R12: source lines can hold a key; none reaches the browser.
                .map(|t| Redactor::standard().redact(&t))
        } else {
            Some(name.clone())
        };
        Ok(json!({"evidence": node_json("evidence", name, &node), "excerpt": excerpt}))
    })
    .await
}
