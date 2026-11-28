//! HTTP server for the workbench.
//!
//! R19: the server binds to loopback only. The default address is a constant so
//! a test can assert it; later stories add the API and embedded UI (S0.5).

use std::net::{Ipv4Addr, SocketAddr};

use axum::Router;
use axum::response::Html;
use axum::routing::get;

/// Default listen address: loopback only (R19).
pub const DEFAULT_ADDR: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), 7878);

const PLACEHOLDER_PAGE: &str = "<!doctype html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\"><title>SRE Workbench</title></head>\n<body><h1>SRE Workbench</h1><p>Placeholder page. The UI is added in a later story.</p></body>\n</html>\n";

/// Build the application router.
pub fn app() -> Router {
    Router::new().route("/", get(|| async { Html(PLACEHOLDER_PAGE) }))
}
