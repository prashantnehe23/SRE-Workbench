//! The offline switch (S2.10). Under `make check` the environment has `WORKBENCH_NO_LIVE_LLM=1`,
//! and an adapter then refuses any target that is not loopback before it opens a connection, so no
//! test can reach a real model by accident.

use crate::provider::ProviderError;

/// The environment variable that turns live calls off.
pub const NO_LIVE_VAR: &str = "WORKBENCH_NO_LIVE_LLM";

/// Whether live calls are switched off in this process.
pub fn live_calls_disabled() -> bool {
    std::env::var(NO_LIVE_VAR).is_ok_and(|v| v == "1")
}

/// The host of an http(s) URL, without userinfo or port.
fn host(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    if let Some(v6) = authority.strip_prefix('[') {
        return v6.split(']').next();
    }
    authority.split(':').next()
}

/// Whether `url` points at this machine.
pub fn is_loopback(url: &str) -> bool {
    matches!(host(url), Some("localhost" | "127.0.0.1" | "::1"))
}

/// Refuse a non-loopback `url` when live calls are `disabled`.
pub fn check_target(disabled: bool, url: &str) -> Result<(), ProviderError> {
    if disabled && !is_loopback(url) {
        return Err(ProviderError::LiveCallBlocked {
            url: url.to_owned(),
        });
    }
    Ok(())
}
