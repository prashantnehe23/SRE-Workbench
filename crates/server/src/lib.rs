//! HTTP server for the workbench: the JSON API described by `api/openapi.yaml` and the embedded UI.
//!
//! R19: the server only binds to loopback. [`bind`] refuses any other address.

mod components;
mod dashboard;
mod error;
mod fmea;
mod guard;
mod journey;
pub mod logging;
pub mod models;
pub mod otlp;
mod projects;
mod protect;
pub mod redaction;
mod routes;
mod service_map;
mod service_view;
pub mod settings;
mod settings_http;
mod simulations;
mod slis;
mod slo_options;
mod slos;
mod stages;
mod steps;
mod topology;
pub mod ui;
pub mod workspace;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter};
use sre_core::redact::Redactor;
use tokio::net::TcpListener;

pub use error::{ApiError, ServerError};
pub use protect::{protect, protect_shared};
pub use routes::{ROUTES, Route};
use workspace::{EmptyWorkspace, Workspace};

/// Default listen address: loopback only (R19).
pub const DEFAULT_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 7878);

/// Listen on `addr`, but only if it is a loopback address (R19).
pub async fn bind(addr: SocketAddr) -> Result<TcpListener, ServerError> {
    if !addr.ip().is_loopback() {
        return Err(ServerError::NotLoopback { addr });
    }
    TcpListener::bind(addr)
        .await
        .map_err(|e| ServerError::Bind {
            addr,
            message: e.to_string(),
        })
}

fn filter(method: &str) -> MethodFilter {
    match method {
        "GET" => MethodFilter::GET,
        "POST" => MethodFilter::POST,
        "PUT" => MethodFilter::PUT,
        "PATCH" => MethodFilter::PATCH,
        _ => MethodFilter::DELETE,
    }
}

/// Everything that is not an API route: embedded UI files, or the standard 404.
async fn fallback(method: Method, uri: Uri) -> Response {
    let path = uri.path();
    if path.starts_with("/api/") || path == "/api" {
        return ApiError::not_found(format!("no such API path: {path}")).into_response();
    }
    if method != Method::GET && method != Method::HEAD {
        return ApiError::method_not_allowed(&method, path).into_response();
    }
    let name = match path.trim_start_matches('/') {
        "" => "index.html",
        other => other,
    };
    let found = ui::asset(name).map(|asset| (name, asset)).or_else(|| {
        // The UI routes on the client, so a reload or a shared link to a screen such as
        // `/stages/fmea` must serve the app. Only extension-less paths qualify: a missing `.js`
        // or `.ico` is a real 404, so a bad asset URL is not hidden behind the app.
        let last = name.rsplit('/').next().unwrap_or(name);
        (!last.contains('.'))
            .then(|| ui::asset("index.html"))
            .flatten()
            .map(|asset| ("index.html", asset))
    });
    match found {
        Some((_, asset)) => (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, asset.mime)],
            asset.bytes,
        )
            .into_response(),
        None => ApiError::not_found(format!("no such file: {path}")).into_response(),
    }
}

/// Build the application router with the built-in redaction patterns only (no known keys): for
/// tests. The server runs [`build_app`]. Every route in [`ROUTES`] (all answering 501 `not_implemented`
/// until its epic builds it), the embedded UI, and JSON errors for everything else.
pub fn app() -> Router {
    app_with(Arc::new(Redactor::standard()))
}

/// The application as `main` runs it: its redactor knows the configured keys, so none can leave in a
/// response, and it serves the projects in `workspace`. Prefer this to [`app`], which has neither.
pub fn build_app(keys: &llm::config::ProviderKeys, workspace: Arc<dyn Workspace>) -> Router {
    app_with_shared(redaction::SharedRedactor::new(keys.redactor()), workspace)
}

/// Everything `main` does before it listens: open the data directory, recover what a crash left half
/// done (`now` is unix milliseconds), and build the app. Returns the app and what was recovered.
pub fn startup(
    data_dir: &std::path::Path,
    keys: &llm::config::ProviderKeys,
    now: i64,
) -> Result<(Router, Vec<(String, pipeline::stage::Recovered)>), workspace::WorkspaceError> {
    startup_shared(
        data_dir,
        redaction::SharedRedactor::new(keys.redactor()),
        now,
    )
}

/// [`startup`] with the redactor `main` also gives its logger. Settings keeps it up to date, so a
/// key typed in Settings is covered in responses and log lines from the moment it is saved.
pub fn startup_shared(
    data_dir: &std::path::Path,
    shared: redaction::SharedRedactor,
    now: i64,
) -> Result<(Router, Vec<(String, pipeline::stage::Recovered)>), workspace::WorkspaceError> {
    let workspace = Arc::new(workspace::FsWorkspace::open(data_dir)?);
    let recovered = workspace.recover_all(now)?;
    // Model settings: keys typed in Settings (encrypted when WORKBENCH_SECRET_KEY is set) and the
    // environment's, and each project's model choice, all resolved on every call. With no key
    // anywhere the stages that need a model answer 503 `model_not_configured`.
    let env = |name: &str| std::env::var(name).ok();
    let vault =
        llm::secrets::Vault::from_env(env).map_err(|e| workspace::WorkspaceError::Failed {
            context: "read the secret key".into(),
            message: e.to_string(),
        })?;
    let settings = Arc::new(
        settings::SettingsService::new(workspace.db_path(), vault, Arc::new(env)).map_err(|e| {
            workspace::WorkspaceError::Failed {
                context: "open model settings".into(),
                message: e.to_string(),
            }
        })?,
    );
    let settings = Arc::new(
        Arc::try_unwrap(settings)
            .map_err(|_| workspace::WorkspaceError::Failed {
                context: "open model settings".into(),
                message: "settings were shared too early".into(),
            })?
            .with_shared_redactor(shared.clone()),
    );
    workspace.set_settings(settings.clone())?;
    workspace.set_models(Arc::new(models::StoredModels::new(settings)))?;
    Ok((app_with_shared(shared, workspace), recovered))
}

/// [`app`] with a redactor that also knows the configured keys, and no projects.
pub fn app_with(redactor: Arc<Redactor>) -> Router {
    app_with_workspace(redactor, Arc::new(EmptyWorkspace))
}

/// The full application: every route in [`ROUTES`], the operations built so far answering for
/// real from `workspace` and the rest answering 501, the embedded UI, and JSON errors.
pub fn app_with_workspace(redactor: Arc<Redactor>, workspace: Arc<dyn Workspace>) -> Router {
    app_with_shared(
        redaction::SharedRedactor::new((*redactor).clone()),
        workspace,
    )
}

/// [`app_with_workspace`] with a redactor that can change while the server runs, so a key typed
/// into Settings is covered in every response from the moment it is saved.
pub fn app_with_shared(
    redactor: redaction::SharedRedactor,
    workspace: Arc<dyn Workspace>,
) -> Router {
    let mut by_path: std::collections::BTreeMap<&str, MethodRouter<Arc<dyn Workspace>>> =
        std::collections::BTreeMap::new();
    for route in ROUTES {
        let operation_id = route.operation_id;
        let router = by_path.remove(route.path).unwrap_or_default();
        let method = filter(route.method);
        let router = match operation_id {
            "listSlis" => router.on(method, slis::list),
            "updateSli" => router.on(method, slis::update),
            "getFmea" => router.on(method, fmea::get),
            "updateFmeaScores" => router.on(method, fmea::update_scores),
            "getServiceView" => router.on(method, service_view::get),
            "overrideServiceLabel" => router.on(method, service_view::override_label),
            "listStages" => router.on(method, stages::list),
            "listSteps" => router.on(method, steps::list),
            "getServiceMap" => router.on(method, service_map::get),
            "evaluateSloTarget" => router.on(method, slo_options::evaluate_target),
            "approveStep" => router.on(method, steps::approve),
            "createSlo" => router.on(method, slos::create),
            "listSlos" => router.on(method, slos::list),
            "getSlo" => router.on(method, slos::get),
            "updateSlo" => router.on(method, slos::update),
            "getPolicyDraft" => router.on(method, slos::policy_draft),
            "exportSlo" => router.on(method, slos::export),
            "getDashboard" => router.on(method, dashboard::get),
            "getEvidenceTrail" => router.on(method, dashboard::evidence_trail),
            "approveSloPolicy" => router.on(method, slos::approve),
            "listProviders" => router.on(method, settings_http::providers),
            "getModelCatalogue" => router.on(method, settings_http::catalogue),
            "putProviderKey" => router.on(method, settings_http::put_key),
            "deleteProviderKey" => router.on(method, settings_http::delete_key),
            "verifyProviderKey" => router.on(method, settings_http::verify),
            "getModelConfig" => router.on(method, settings_http::get_model_config),
            "putModelConfig" => router.on(method, settings_http::put_model_config),
            "startStage" => router.on(method, stages::start),
            "approveStage" => router.on(method, stages::approve),
            "rejectStage" => router.on(method, stages::reject),
            "getTopology" => router.on(method, topology::get),
            "listProjects" => router.on(method, projects::list),
            "createProject" => router.on(method, projects::create),
            "getProject" => router.on(method, projects::get),
            "getJourney" => router.on(method, journey::get),
            "describeJourney" => router.on(method, journey::describe),
            "updateJourneyStep" => router.on(method, journey::update_step),
            "listComponents" => router.on(method, components::list),
            "getEvidence" => router.on(method, components::evidence),
            "getComponent" => router.on(method, components::get),
            "getSloOptions" => router.on(method, slo_options::get),
            "createSimulation" => router.on(method, simulations::create),
            "getSimulation" => router.on(method, simulations::get),
            "updateRule" => router.on(method, components::update_rule),
            "rejectRule" => router.on(method, components::reject_rule),
            _ => router.on(method, move || async move {
                ApiError::not_implemented(operation_id).into_response()
            }),
        };
        by_path.insert(route.path, router);
    }
    let mut router = Router::new();
    for (path, method_router) in by_path {
        router = router.route(path, method_router);
    }
    let router = router
        .method_not_allowed_fallback(|method: Method, uri: Uri| async move {
            ApiError::method_not_allowed(&method, uri.path()).into_response()
        })
        .fallback(fallback)
        .with_state(workspace);
    protect_shared(router, redactor).layer(axum::middleware::from_fn(guard::guard))
}
