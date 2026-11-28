//! Protections for a loopback-only server that has no authentication.
//!
//! Binding to 127.0.0.1 keeps other machines out, but a web page open in the user's browser can
//! still reach it. Two checks close that:
//! - `Host` must be a loopback name. A DNS-rebinding attacker reaches the server under their own
//!   name, which fails this check.
//! - `Origin`, when a browser sends one, must be the server's own origin. This stops another
//!   site (or another local app on a different port) from firing requests, including bodiless
//!   POSTs that browsers send without asking first.
//!
//! A `Host` that is not text, or more than one `Host` or `Origin` header, is refused. The authority
//! of an absolute-form or HTTP/2 request line is checked like a `Host` header. Requests with no
//! `Host`, authority or `Origin` (curl, tests) are not browser requests and pass.

use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::error::ApiError;

/// The host part of an authority (`host`, `host:port`, `[v6]`, `[v6]:port`), lower-cased.
fn host_of(authority: &str) -> String {
    let authority = authority.to_ascii_lowercase();
    if let Some(rest) = authority.strip_prefix('[') {
        return match rest.find(']') {
            Some(end) => format!("[{}]", &rest[..end]),
            None => authority,
        };
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host.to_owned(),
        _ => authority,
    }
}

fn is_loopback_name(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

/// `scheme://authority` to `authority`, or `None` for `null` and anything unparseable.
fn origin_authority(origin: &str) -> Option<String> {
    let (scheme, rest) = origin.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split('/').next().unwrap_or(rest);
    (!authority.is_empty()).then(|| authority.to_ascii_lowercase())
}

fn forbidden_host(detail: &str) -> Box<ApiError> {
    Box::new(ApiError::forbidden(
        "forbidden_host",
        format!("{detail}; the workbench only answers on 127.0.0.1, localhost or [::1] (loopback)"),
    ))
}

/// `uri_authority` is the authority of the request line, set for absolute-form requests and for
/// HTTP/2 (`:authority`), where there may be no `Host` header at all.
fn check(headers: &HeaderMap, uri_authority: Option<&str>) -> Result<(), Box<ApiError>> {
    let mut hosts = headers.get_all(header::HOST).iter();
    let header_host = match (hosts.next(), hosts.next()) {
        (None, _) => None,
        (Some(value), None) => Some(
            value
                .to_str()
                .map_err(|_| forbidden_host("the Host header is not text"))?,
        ),
        (Some(_), Some(_)) => return Err(forbidden_host("more than one Host header")),
    };
    for candidate in [header_host, uri_authority].into_iter().flatten() {
        if !is_loopback_name(&host_of(candidate)) {
            return Err(forbidden_host(&format!(
                "Host `{candidate}` is not a loopback name"
            )));
        }
    }
    let host = header_host.or(uri_authority);

    let mut origins = headers.get_all(header::ORIGIN).iter();
    let origin = (origins.next(), origins.next());
    if let (Some(first), second) = origin {
        let text = first.to_str().unwrap_or("");
        let refused = || {
            Box::new(ApiError::forbidden(
                "forbidden_origin",
                format!(
                    "Origin `{text}` is not the workbench's own origin; requests from other sites are refused"
                ),
            ))
        };
        if second.is_some() {
            return Err(refused());
        }
        let authority = origin_authority(text).ok_or_else(refused)?;
        if !is_loopback_name(&host_of(&authority)) {
            return Err(refused());
        }
        if let Some(host) = host
            && host.to_ascii_lowercase() != authority
        {
            return Err(refused());
        }
    }
    Ok(())
}

fn add_security_headers(response: &mut Response) {
    let h = response.headers_mut();
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
}

/// Middleware: refuse foreign hosts and origins, and add anti-framing and anti-sniffing headers to
/// every response.
pub async fn guard(request: Request, next: Next) -> Response {
    let authority = request.uri().authority().map(|a| a.as_str().to_owned());
    let mut response = match check(request.headers(), authority.as_deref()) {
        Ok(()) => next.run(request).await,
        Err(error) => (*error).into_response(),
    };
    add_security_headers(&mut response);
    response
}
