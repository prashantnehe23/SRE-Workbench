use std::fmt;
use std::net::SocketAddr;

use axum::Json;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{Value, json};

/// The one error shape of the API: `{code, message, detail}` (schema `Error` in `openapi.yaml`).
#[derive(Debug, Clone, Serialize)]
pub struct ApiError {
    #[serde(skip)]
    pub status: StatusCode,
    /// Stable machine-readable code in snake_case.
    pub code: String,
    /// A sentence a person can read.
    pub message: String,
    /// Anything that helps; `null` when there is nothing to add.
    pub detail: Value,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &str, message: impl Into<String>, detail: Value) -> Self {
        Self {
            status,
            code: code.to_owned(),
            message: message.into(),
            detail,
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message, Value::Null)
    }

    pub fn method_not_allowed(method: &Method, path: &str) -> Self {
        Self::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            format!("{method} is not allowed on {path}"),
            Value::Null,
        )
    }

    pub fn forbidden(code: &str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, code, message, Value::Null)
    }

    /// The request was not understood. `issues` says what is wrong and where.
    pub fn invalid_request(message: impl Into<String>, issues: &[(&str, String)]) -> Self {
        let issues: Vec<Value> = issues
            .iter()
            .map(|(path, msg)| json!({ "path": path, "message": msg }))
            .collect();
        Self::new(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            message,
            json!({ "issues": issues }),
        )
    }

    pub fn conflict(code: &str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, message, Value::Null)
    }

    /// Something failed inside the server. The cause is deliberately not echoed to the client.
    pub fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "something went wrong inside the workbench",
            Value::Null,
        )
    }

    /// A response was withheld because it could not be shown to be free of secrets (R12).
    pub fn unsafe_response(message: &str) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unsafe_response",
            message,
            Value::Null,
        )
    }

    /// The route is in the contract but its epic has not built it yet.
    pub fn not_implemented(operation_id: &str) -> Self {
        Self::new(
            StatusCode::NOT_IMPLEMENTED,
            "not_implemented",
            format!("`{operation_id}` is part of the API contract but is not implemented yet"),
            json!({ "operation_id": operation_id }),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self)).into_response()
    }
}

/// Failures starting the server.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerError {
    /// R19: only loopback addresses are allowed.
    NotLoopback {
        addr: SocketAddr,
    },
    Bind {
        addr: SocketAddr,
        message: String,
    },
    /// Anything else that stopped the server or the receiver from starting or running.
    Other(String),
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotLoopback { addr } => write!(
                f,
                "refusing to listen on {addr}: the workbench only listens on loopback (127.0.0.1 or ::1)"
            ),
            Self::Bind { addr, message } => write!(f, "cannot bind {addr}: {message}"),
            Self::Other(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ServerError {}
