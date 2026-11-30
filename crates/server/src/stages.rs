//! The stage endpoints that are built so far: approve and reject, the same for every stage (S2.2).

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use pipeline::gate::{Decision, GateError, Role, Verdict};
use pipeline::stage::{StageError, StageState, parse_stage};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::ApiError;
use crate::workspace::{Workspace, WorkspaceError};

/// The request body of `approveStage` and `rejectStage` (schema `Decision`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionBody {
    approver_name: String,
    approver_role: String,
    #[serde(default)]
    comment: Option<String>,
}

pub async fn approve(
    state: State<Arc<dyn Workspace>>,
    path: Path<(String, String)>,
    body: Bytes,
) -> Response {
    decide(state.0, Verdict::Approve, path.0, body).await
}

pub async fn reject(
    state: State<Arc<dyn Workspace>>,
    path: Path<(String, String)>,
    body: Bytes,
) -> Response {
    decide(state.0, Verdict::Reject, path.0, body).await
}

async fn decide(
    workspace: Arc<dyn Workspace>,
    verdict: Verdict,
    (project_id, stage): (String, String),
    body: Bytes,
) -> Response {
    // Storage calls block, so they run off the async threads.
    let work = move || decide_blocking(workspace.as_ref(), verdict, &project_id, &stage, &body);
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(state)) => (StatusCode::OK, Json(state)).into_response(),
        Ok(Err(error)) => (*error).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}

fn decide_blocking(
    workspace: &dyn Workspace,
    verdict: Verdict,
    project_id: &str,
    stage: &str,
    body: &[u8],
) -> Result<Value, Box<ApiError>> {
    let stage = parse_stage(stage).ok_or_else(|| {
        ApiError::invalid_request(
            "unknown stage",
            &[("stage", format!("`{stage}` is not one of the nine stages"))],
        )
    })?;
    // R12: the name and comment are stored in `approvals` and `audit_log`, so a configured key typed
    // into either is removed first, with the redactor that knows the keys.
    let redactor = workspace
        .models()
        .map_or_else(sre_core::redact::Redactor::standard, |m| m.redactor());
    let mut decision = parse_decision(verdict, body)?;
    decision.approver_name = redactor.redact(&decision.approver_name);
    decision.comment = decision.comment.map(|c| redactor.redact(&c));
    let (gate, run_id) = workspace
        .project_gate(project_id)
        .map_err(workspace_error)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let state = gate
        .decide(&run_id, stage, &decision, now)
        .map_err(gate_error)?;
    Ok(state_json(&run_id, &state))
}

/// `startStage`: the gate is real (R4): a stage whose predecessor is not approved is a 409
/// `stage_blocked`. Topology, code, service view, FMEA and SLI run here; the others answer 501.
pub async fn start(
    State(workspace): State<Arc<dyn Workspace>>,
    Path((project_id, stage)): Path<(String, String)>,
) -> Response {
    let work = move || -> Result<Value, Box<ApiError>> {
        let stage = parse_stage(&stage).ok_or_else(|| {
            ApiError::invalid_request(
                "unknown stage",
                &[("stage", format!("`{stage}` is not one of the nine stages"))],
            )
        })?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        let (gate, run_id, _) = workspace
            .project_gate_for_journey(&project_id, now)
            .map_err(workspace_error)?;
        gate.engine()
            .ensure_can_start(&run_id, stage)
            .map_err(|e| match e {
                StageError::Blocked { .. } => {
                    Box::new(ApiError::conflict("stage_blocked", e.to_string()))
                }
                StageError::NotFound { .. } => Box::new(ApiError::not_found(e.to_string())),
                _ => Box::new(ApiError::internal()),
            })?;
        // The service view is arithmetic over stored facts, so it is the one stage that runs here.
        if stage == sre_core::Stage::ServiceView {
            pipeline::service_view::run_stage(gate.engine(), &run_id, now).map_err(
                |e| match e {
                    pipeline::service_view::ServiceViewError::Stage(StageError::Blocked {
                        ..
                    }) => Box::new(ApiError::conflict("stage_blocked", e.to_string())),
                    pipeline::service_view::ServiceViewError::Stage(
                        StageError::IllegalTransition { .. },
                    ) => Box::new(ApiError::conflict("illegal_transition", e.to_string())),
                    _ => Box::new(ApiError::internal()),
                },
            )?;
            let state = gate
                .engine()
                .status(&run_id, stage)
                .map_err(|_| Box::new(ApiError::internal()))?;
            return Ok(state_json(&run_id, &state));
        }
        if stage == sre_core::Stage::Topology {
            return start_topology(workspace.as_ref(), &project_id, &gate, &run_id, now);
        }
        if stage == sre_core::Stage::Code {
            return start_code(workspace.as_ref(), &project_id, &gate, &run_id, now);
        }
        if stage == sre_core::Stage::Fmea {
            return start_fmea(workspace.as_ref(), &project_id, &gate, &run_id, now);
        }
        if stage == sre_core::Stage::Sli {
            return start_sli(workspace.as_ref(), &project_id, &gate, &run_id, now);
        }
        Err(Box::new(ApiError::not_implemented("startStage")))
    };
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(body)) => (StatusCode::ACCEPTED, Json(body)).into_response(),
        Ok(Err(error)) => (*error).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}

/// What a stage that asks the model needs: the model, the journey, the commit the code facts cite and
/// where the cited code can be read. Without a model that is 503, so the message says what to set.
pub(crate) struct ModelInputs {
    pub(crate) models: std::sync::Arc<dyn crate::models::Models>,
    pub(crate) model: crate::models::StageModel,
    pub(crate) journey: sre_core::Id,
    pub(crate) commit: String,
    pub(crate) git: Option<pipeline::validator::GitSource>,
}

pub(crate) fn model_inputs(
    workspace: &dyn Workspace,
    project_id: &str,
    gate: &pipeline::gate::Gate,
    run_id: &str,
    stage: sre_core::Stage,
) -> Result<ModelInputs, Box<ApiError>> {
    let not_configured = |m: String| {
        Box::new(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "model_not_configured",
            m,
            Value::Null,
        ))
    };
    let models = workspace.models().ok_or_else(|| {
        not_configured(
            "no model is configured: set OPENAI_API_KEY or MISTRAL_API_KEY and restart the server"
                .into(),
        )
    })?;
    let engine = gate.engine_arc();
    let model = models
        .for_stage(engine, run_id, stage)
        .map_err(|e| not_configured(e.to_string()))?;
    let journey = crate::journey::view(engine.graph().as_ref())?
        .and_then(|v| v["journey"]["id"].as_str().map(str::to_owned))
        .and_then(|id| sre_core::Id::new(id).ok())
        .ok_or_else(|| Box::new(ApiError::not_found("no journey has been described yet")))?;
    // The commit the code facts cite.
    let commit = [sre_core::Status::Verified, sre_core::Status::Approved]
        .into_iter()
        .filter_map(|s| engine.graph().list_by_status(s).ok())
        .flatten()
        .find_map(|f| match f {
            graph::StoredFact::Node(n) if n.kind == graph::NodeKind::Component => {
                n.body["envelope"]["commit"].as_str().map(str::to_owned)
            }
            _ => None,
        })
        .unwrap_or_default();
    let git = workspace
        .project_repo(project_id)
        .map_err(workspace_error)?
        .map(pipeline::validator::GitSource::new);
    Ok(ModelInputs {
        models,
        model,
        journey,
        commit,
        git,
    })
}

/// Run the FMEA stage: it asks the model, so it needs one (503 otherwise). Without a registered
/// repository nothing it cites can be checked, so its failure modes stay `proposed`.
fn start_fmea(
    workspace: &dyn Workspace,
    project_id: &str,
    gate: &pipeline::gate::Gate,
    run_id: &str,
    now: i64,
) -> Result<Value, Box<ApiError>> {
    use pipeline::fmea::{FmeaConfig, FmeaRun, run_fmea_stage};
    let i = model_inputs(workspace, project_id, gate, run_id, sre_core::Stage::Fmea)?;
    let engine = gate.engine_arc();
    let no_code = crate::fmea::NoCode;
    let code: &dyn pipeline::validator::CodeSource = match &i.git {
        Some(g) => g,
        None => &no_code,
    };
    let redactor = i.models.redactor();
    let tally = llm::structured::ValidityTally::default();
    run_fmea_stage(&FmeaRun {
        engine,
        run_id,
        journey: &i.journey,
        provider: i.model.provider.as_ref(),
        model: &i.model.model,
        redactor: &redactor,
        code,
        commit: &i.commit,
        now,
        budget_tokens: pipeline::context::DEFAULT_BUDGET_TOKENS,
        tally: &tally,
        config: FmeaConfig::bundled().unwrap_or_default(),
    })
    .map_err(crate::fmea::failure)?;
    let state = engine
        .status(run_id, sre_core::Stage::Fmea)
        .map_err(|_| Box::new(ApiError::internal()))?;
    Ok(state_json(run_id, &state))
}

/// Run the SLI stage: the same shape as the FMEA stage.
fn start_sli(
    workspace: &dyn Workspace,
    project_id: &str,
    gate: &pipeline::gate::Gate,
    run_id: &str,
    now: i64,
) -> Result<Value, Box<ApiError>> {
    use pipeline::sli::{SliRun, run_sli_stage};
    let i = model_inputs(workspace, project_id, gate, run_id, sre_core::Stage::Sli)?;
    let engine = gate.engine_arc();
    let no_code = crate::fmea::NoCode;
    let code: &dyn pipeline::validator::CodeSource = match &i.git {
        Some(g) => g,
        None => &no_code,
    };
    let redactor = i.models.redactor();
    let tally = llm::structured::ValidityTally::default();
    run_sli_stage(&SliRun {
        engine,
        run_id,
        journey: &i.journey,
        provider: i.model.provider.as_ref(),
        model: &i.model.model,
        redactor: &redactor,
        code,
        commit: &i.commit,
        now,
        budget_tokens: pipeline::context::DEFAULT_BUDGET_TOKENS,
        tally: &tally,
    })
    .map_err(crate::slis::stage_failure)?;
    let state = engine
        .status(run_id, sre_core::Stage::Sli)
        .map_err(|_| Box::new(ApiError::internal()))?;
    Ok(state_json(run_id, &state))
}

pub(crate) fn parse_decision(verdict: Verdict, body: &[u8]) -> Result<Decision, Box<ApiError>> {
    let invalid =
        |issues: &[(&str, String)]| ApiError::invalid_request("the decision is not valid", issues);
    let parsed: DecisionBody =
        serde_json::from_slice(body).map_err(|e| invalid(&[("body", e.to_string())]))?;
    let mut issues = Vec::new();
    if parsed.approver_name.trim().is_empty() {
        issues.push(("approver_name", "the approver must be named".to_owned()));
    }
    let role = Role::parse(&parsed.approver_role);
    if role.is_none() {
        issues.push((
            "approver_role",
            "must be one of sre, development, business".to_owned(),
        ));
    }
    match (role, issues.is_empty()) {
        (Some(role), true) => Ok(Decision {
            verdict,
            approver_name: parsed.approver_name,
            approver_role: role,
            comment: parsed.comment,
        }),
        _ => Err(invalid(&issues).into()),
    }
}

fn state_json(run_id: &str, state: &StageState) -> Value {
    json!({
        "stage": pipeline::stage::stage_str(state.stage),
        "run_id": run_id,
        "status": state.status.as_str(),
        "failure_reason": state.failure_reason,
        "updated_at": state.updated_at,
    })
}

pub(crate) fn workspace_error(e: WorkspaceError) -> Box<ApiError> {
    Box::new(match e {
        WorkspaceError::NoSuchProject(_) | WorkspaceError::NoRun(_) => {
            ApiError::not_found(e.to_string())
        }
        WorkspaceError::Failed { .. } => ApiError::internal(),
    })
}

pub(crate) fn gate_error(e: GateError) -> Box<ApiError> {
    Box::new(match e {
        GateError::InvalidDecision { reason } => {
            ApiError::invalid_request("the decision is not valid", &[("body", reason)])
        }
        GateError::NotApprovable { .. } => ApiError::conflict("conflict", e.to_string()),
        GateError::Stage(StageError::IllegalTransition { .. }) => {
            ApiError::conflict("illegal_transition", e.to_string())
        }
        GateError::Stage(StageError::NotFound { .. }) => ApiError::not_found(e.to_string()),
        GateError::Stage(_) => ApiError::internal(),
    })
}

/// `listStages`: where each of the nine stages stands in the project's current run, in pipeline
/// order. A project with no run yet has nine pending stages. Every stage screen reads this to know
/// whether its edit and approve controls apply.
pub async fn list(
    State(ws): State<Arc<dyn Workspace>>,
    Path(project_id): Path<String>,
) -> Response {
    let r = tokio::task::spawn_blocking(move || -> Result<Value, Box<ApiError>> {
        let states = match ws.project_gate(&project_id) {
            Ok((gate, run_id)) => {
                let states = gate
                    .engine()
                    .stages(&run_id)
                    .map_err(|_| Box::new(ApiError::internal()))?;
                states
                    .iter()
                    .map(|s| state_json(&run_id, s))
                    .collect::<Vec<_>>()
            }
            // The project exists but has not started a run: nothing has happened yet.
            Err(WorkspaceError::NoRun(_)) => pipeline::stage::ORDER
                .iter()
                .map(|stage| {
                    json!({
                        "stage": pipeline::stage::stage_str(*stage),
                        "run_id": Value::Null,
                        "status": "pending",
                        "failure_reason": Value::Null,
                        "updated_at": Value::Null,
                    })
                })
                .collect(),
            Err(e) => return Err(workspace_error(e)),
        };
        Ok(json!({"stages": states}))
    })
    .await;
    match r {
        Ok(Ok(v)) => (StatusCode::OK, Json(v)).into_response(),
        Ok(Err(e)) => (*e).into_response(),
        Err(_) => ApiError::internal().into_response(),
    }
}

// ---- Topology and code from the UI (owner request, 30 Nov 2026) -------------------------------
//
// The demo build reads one local checkout (`WORKBENCH_REPO`) and, if no spans are stored yet, one
// OTLP JSON file of recorded traces (`WORKBENCH_TRACES`); spans sent to the OTLP receiver count too.
// TRADEOFF (PROGRESS): how a project registers its repository and traces is X1's design.

fn stage_failed(what: &str, e: impl std::fmt::Display) -> Box<ApiError> {
    Box::new(ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "stage_failed",
        format!("{what}: {e}"),
        Value::Null,
    ))
}

/// The compose files at the top of the checkout.
fn compose_files(
    repo: &std::path::Path,
) -> Result<Vec<ingest::manifest::ComposeFile>, Box<ApiError>> {
    let mut out = Vec::new();
    for name in [
        "compose.yaml",
        "compose.full.yaml",
        "docker-compose.yml",
        "docker-compose.yaml",
    ] {
        let path = repo.join(name);
        if let Ok(text) = std::fs::read_to_string(&path) {
            out.push(
                ingest::manifest::parse_compose(&text, name)
                    .map_err(|e| stage_failed(&format!("read {name}"), e))?,
            );
        }
    }
    Ok(out)
}

/// The `.proto` files in the checkout's `pb`, `proto` or `protos` folder.
fn proto_files(repo: &std::path::Path) -> Result<Vec<ingest::manifest::ProtoFile>, Box<ApiError>> {
    let mut out = Vec::new();
    for dir in ["pb", "proto", "protos"] {
        let Ok(entries) = std::fs::read_dir(repo.join(dir)) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".proto"))
            .collect();
        names.sort();
        for name in names {
            let rel = format!("{dir}/{name}");
            if let Ok(text) = std::fs::read_to_string(repo.join(&rel)) {
                out.push(
                    ingest::manifest::parse_proto(&text, &rel)
                        .map_err(|e| stage_failed(&format!("read {rel}"), e))?,
                );
            }
        }
    }
    Ok(out)
}

fn start_topology(
    workspace: &dyn Workspace,
    project_id: &str,
    gate: &pipeline::gate::Gate,
    run_id: &str,
    now: i64,
) -> Result<Value, Box<ApiError>> {
    let repo = workspace
        .project_repo(project_id)
        .map_err(workspace_error)?;
    let mut sql = workspace
        .project_spans(project_id)
        .map_err(workspace_error)?
        .ok_or_else(|| Box::new(ApiError::internal()))?;
    let stored: i64 = sql
        .query_row("SELECT COUNT(*) FROM spans", [], |r| r.get(0))
        .map_err(|e| stage_failed("count the stored spans", e))?;
    if stored == 0 {
        if let Some(file) = std::env::var_os("WORKBENCH_TRACES") {
            telemetry::import::import_file(&mut sql, std::path::Path::new(&file))
                .map_err(|e| stage_failed("import WORKBENCH_TRACES", e))?;
        }
    }
    let (compose, protos) = match &repo {
        Some(r) => (compose_files(r)?, proto_files(r)?),
        None => (Vec::new(), Vec::new()),
    };
    let derived = telemetry::topology::derive(&sql, sre_core::Timestamp(now))
        .map_err(|e| stage_failed("derive the topology from the spans", e))?;
    if derived.services.is_empty() && compose.is_empty() && protos.is_empty() {
        return Err(Box::new(ApiError::conflict(
            "nothing_to_read",
            "No traces and no manifests: set WORKBENCH_TRACES to an OTLP JSON file (or send traces to the OTLP receiver) and WORKBENCH_REPO to the local checkout, then restart the server.",
        )));
    }
    let manifests = ingest::manifest::declared(&compose, &protos, sre_core::Timestamp(now));
    let engine = gate.engine();
    pipeline::reconcile::run_topology_stage(engine, run_id, project_id, &manifests, &derived, now)
        .map_err(|e| stage_failed("run the topology stage", e))?;
    if let Some(r) = &repo {
        engine
            .validate_stage(
                run_id,
                sre_core::Stage::Topology,
                &pipeline::validator::GitSource::new(r),
                now,
            )
            .map_err(|e| stage_failed("check the topology's evidence", e))?;
    }
    let state = engine
        .status(run_id, sre_core::Stage::Topology)
        .map_err(|_| Box::new(ApiError::internal()))?;
    Ok(state_json(run_id, &state))
}

fn start_code(
    workspace: &dyn Workspace,
    project_id: &str,
    gate: &pipeline::gate::Gate,
    run_id: &str,
    now: i64,
) -> Result<Value, Box<ApiError>> {
    let repo = workspace
        .project_repo(project_id)
        .map_err(workspace_error)?
        .ok_or_else(|| {
            Box::new(ApiError::conflict(
                "no_repository",
                "No repository: set WORKBENCH_REPO to the local checkout of the code and restart the server.",
            ))
        })?;
    let compose = compose_files(&repo)?;
    let scanned =
        ingest::repo::scan(&repo, &compose).map_err(|e| stage_failed("scan the repository", e))?;
    let engine = gate.engine();
    pipeline::code_stage::run_code_stage(engine, run_id, &repo, &scanned, now)
        .map_err(|e| stage_failed("run the code stage", e))?;
    engine
        .validate_stage(
            run_id,
            sre_core::Stage::Code,
            &pipeline::validator::GitSource::new(&repo),
            now,
        )
        .map_err(|e| stage_failed("check the code's evidence", e))?;
    let state = engine
        .status(run_id, sre_core::Stage::Code)
        .map_err(|_| Box::new(ApiError::internal()))?;
    Ok(state_json(run_id, &state))
}
