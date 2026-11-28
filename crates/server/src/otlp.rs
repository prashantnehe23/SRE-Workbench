//! The live OTLP receiver (S3.3): `POST /v1/traces` on port 4318, loopback only (R19).
//!
//! It is the same storage path as the file import (S3.2): the body goes to
//! `telemetry::import::import_bytes`, so a request is checked, written in one transaction and
//! de-duplicated on trace id + span id exactly as a file is.
//!
//! Supported: OTLP/HTTP with a JSON body. Not supported yet, each refused with 415 and a hint:
//! protobuf bodies (the collector default) and gzip. Point a collector's `otlphttp` exporter at it
//! with `encoding: json` and `compression: none`.
//!
//! The listener has the same `Host` and `Origin` checks as the API, so a web page in the user's
//! browser cannot post telemetry, and a request body is limited in size because the importer holds
//! a parsed copy of it in memory.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use rusqlite::Connection;
use telemetry::import::{ImportError, ImportReport, import_bytes};

use crate::error::{ApiError, ServerError};

/// Default listen address of the receiver: the OTLP/HTTP port, loopback only.
pub const DEFAULT_OTLP_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4318);

/// Largest request body accepted: 16 MiB.
pub const DEFAULT_BODY_LIMIT: usize = 16 * 1024 * 1024;

/// Where received spans go. The database implements it; tests can swap it.
pub trait SpanSink: Send + Sync {
    fn ingest(&self, body: &[u8]) -> Result<ImportReport, ImportError>;
}

/// Spans go into the `spans` table of the workbench database.
pub struct DbSpanSink {
    conn: Mutex<Connection>,
}

impl DbSpanSink {
    pub fn new(conn: Connection) -> Self {
        Self {
            conn: Mutex::new(conn),
        }
    }

    /// Open the workbench database in `data_dir` (migrating it if needed).
    pub fn open(data_dir: &Path) -> Result<Self, ServerError> {
        std::fs::create_dir_all(data_dir).map_err(|e| ServerError::Other(e.to_string()))?;
        let conn = pipeline::store::open(&pipeline::store::StoreFiles {
            db: &data_dir.join("workbench.db"),
            graph: None,
            backup_dir: &data_dir.join("backups"),
        })
        .map_err(|e| ServerError::Other(e.to_string()))?;
        Ok(Self::new(conn))
    }
}

impl SpanSink for DbSpanSink {
    fn ingest(&self, body: &[u8]) -> Result<ImportReport, ImportError> {
        let mut conn = self.conn.lock().map_err(|_| ImportError::Db {
            file: "OTLP request".into(),
            message: "the database lock is poisoned".into(),
        })?;
        import_bytes(&mut conn, body, "OTLP request")
    }
}

#[derive(Clone)]
struct State_ {
    sink: Arc<dyn SpanSink>,
    limit: usize,
}

/// The receiver's router with the default body limit.
pub fn otlp_app(sink: Arc<dyn SpanSink>) -> Router {
    otlp_app_with_limit(sink, DEFAULT_BODY_LIMIT)
}

/// The receiver's router with a chosen body limit in bytes.
pub fn otlp_app_with_limit(sink: Arc<dyn SpanSink>, limit: usize) -> Router {
    Router::new()
        .route("/v1/traces", post(traces))
        .method_not_allowed_fallback(|method: Method, uri: axum::http::Uri| async move {
            ApiError::method_not_allowed(&method, uri.path()).into_response()
        })
        .fallback(|uri: axum::http::Uri| async move {
            ApiError::not_found(format!(
                "no such path: {}; the receiver serves POST /v1/traces",
                uri.path()
            ))
            .into_response()
        })
        .with_state(State_ { sink, limit })
        .layer(axum::middleware::from_fn(crate::guard::guard))
}

fn unsupported(message: &str) -> Response {
    ApiError::new(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unsupported_media_type",
        message,
        serde_json::Value::Null,
    )
    .into_response()
}

async fn traces(State(state): State<State_>, request: Request<Body>) -> Response {
    let (parts, body) = request.into_parts();
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_json = content_type
        .split(';')
        .next()
        .is_some_and(|t| t.trim() == "application/json");
    if !is_json {
        return unsupported(
            "only OTLP/HTTP with a JSON body is supported: set the exporter's encoding to json (protobuf is not supported yet)",
        );
    }
    if let Some(enc) = parts.headers.get(header::CONTENT_ENCODING) {
        let enc = enc.to_str().unwrap_or("").trim().to_ascii_lowercase();
        if !enc.is_empty() && enc != "identity" {
            return unsupported(
                "compressed bodies are not supported yet: set the exporter's compression to none",
            );
        }
    }
    let Ok(bytes) = to_bytes(body, state.limit).await else {
        return ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            format!(
                "the request body is larger than {} bytes; send smaller batches",
                state.limit
            ),
            serde_json::Value::Null,
        )
        .into_response();
    };
    let sink = state.sink.clone();
    let result = tokio::task::spawn_blocking(move || sink.ingest(&bytes)).await;
    match result {
        Ok(Ok(_report)) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"partialSuccess":{}}"#,
        )
            .into_response(),
        Ok(Err(e @ (ImportError::Record { .. } | ImportError::Json { .. }))) => ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            e.to_string(),
            serde_json::Value::Null,
        )
        .into_response(),
        // A storage failure: say so without echoing database internals.
        // 503, not 500: an OTLP client retries a 503 and drops a 500, and a busy or briefly
        // failing database is worth a retry (the whole request is re-sent, nothing was kept).
        Ok(Err(_)) | Err(_) => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "storage_failed",
            "the spans could not be stored; nothing from this request was kept, try again",
            serde_json::Value::Null,
        )
        .into_response(),
    }
}

/// Listen on `addr` (loopback only, R19) and serve the receiver until the process ends.
pub async fn serve_otlp(addr: SocketAddr, sink: Arc<dyn SpanSink>) -> Result<(), ServerError> {
    let listener = crate::bind(addr).await?;
    axum::serve(listener, otlp_app(sink))
        .await
        .map_err(|e| ServerError::Other(e.to_string()))
}
