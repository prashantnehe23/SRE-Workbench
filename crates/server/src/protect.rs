//! Keeps secrets out of API responses (R12): every body under `/api` is redacted before it leaves.

use crate::error::ApiError;
use crate::redaction::SharedRedactor;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::header::CONTENT_LENGTH;
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};

/// The largest API response that will be inspected (and so the largest the server will send).
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

fn is_api(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
}

async fn redact_api_responses(
    State(redactor): State<SharedRedactor>,
    request: Request,
    next: Next,
) -> Response {
    let api = is_api(request.uri().path());
    let response = next.run(request).await;
    if !api {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    // If the body cannot be checked, it is not sent: failing closed is the safe direction.
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return ApiError::unsafe_response("the response was too large to check for secrets")
            .into_response();
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return ApiError::unsafe_response(
            "the response was not text, so it could not be checked for secrets",
        )
        .into_response();
    };
    let clean = redactor.redact(text);
    parts.headers.remove(CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(clean))
}

/// Wrap `router` so that every `/api` response body is redacted.
pub fn protect(router: Router, redactor: std::sync::Arc<sre_core::redact::Redactor>) -> Router {
    protect_shared(router, SharedRedactor::new((*redactor).clone()))
}

/// [`protect`] with a redactor that can change while the server runs.
pub fn protect_shared(router: Router, redactor: SharedRedactor) -> Router {
    router.layer(from_fn_with_state(redactor, redact_api_responses))
}
