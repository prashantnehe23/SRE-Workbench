//! HTTP server for the workbench: the JSON API described by `api/openapi.yaml` and the embedded UI.
//!
//! R19: the server only binds to loopback. [`bind`] refuses any other address.

mod error;
mod guard;
pub mod logging;
mod protect;
mod routes;
pub mod ui;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter};
use sre_core::redact::Redactor;
use tokio::net::TcpListener;

pub use error::{ApiError, ServerError};
pub use protect::protect;
pub use routes::{ROUTES, Route};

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
/// response. Prefer this to [`app`], which only knows the built-in patterns.
pub fn build_app(keys: &llm::config::ProviderKeys) -> Router {
    app_with(Arc::new(keys.redactor()))
}

/// [`app`] with a redactor that also knows the configured keys, so none can leave in a response.
pub fn app_with(redactor: Arc<Redactor>) -> Router {
    let mut by_path: std::collections::BTreeMap<&str, MethodRouter> =
        std::collections::BTreeMap::new();
    for route in ROUTES {
        let operation_id = route.operation_id;
        let handler =
            move || async move { ApiError::not_implemented(operation_id).into_response() };
        let router = by_path.remove(route.path).unwrap_or_default();
        by_path.insert(route.path, router.on(filter(route.method), handler));
    }
    let mut router = Router::new();
    for (path, method_router) in by_path {
        router = router.route(path, method_router);
    }
    let router = router
        .method_not_allowed_fallback(|method: Method, uri: Uri| async move {
            ApiError::method_not_allowed(&method, uri.path()).into_response()
        })
        .fallback(fallback);
    protect(router, redactor).layer(axum::middleware::from_fn(guard::guard))
}
