//! Checking a key before it is kept: a cheap call to the provider's model list. The owner's
//! `fmea-automation` repository does the same, with the same three answers.
//!
//! * `Valid`: the provider accepted it.
//! * `Invalid`: the provider rejected it (401 or 403). It is not stored.
//! * `Unverified`: could not tell: the provider was unreachable, rate-limited or answered something
//!   else (a restricted key may not be allowed to list models). The key is not rejected for that.
//!
//! The key goes only to the profile's own address, as a bearer token, and never into an error.

use std::time::Duration;

use crate::config::Secret;
use crate::live::{check_target, live_calls_disabled};
use crate::openai::Profile;

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStatus {
    Valid,
    Invalid,
    Unverified,
}

impl KeyStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            KeyStatus::Valid => "valid",
            KeyStatus::Invalid => "invalid",
            KeyStatus::Unverified => "unverified",
        }
    }
}

/// Ask the provider whether `key` is accepted. With live calls switched off (`live_disabled`) a
/// target that is not loopback is not contacted at all, and the answer is `Unverified`.
pub fn verify_key(profile: &Profile, key: &Secret, live_disabled: bool) -> KeyStatus {
    let url = format!("{}/models", profile.base_url.trim_end_matches('/'));
    if check_target(live_disabled, &url).is_err() {
        return KeyStatus::Unverified;
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    match agent
        .get(&url)
        .header("Authorization", &format!("Bearer {}", key.expose()))
        .call()
    {
        Ok(response) => match response.status().as_u16() {
            200..=299 => KeyStatus::Valid,
            401 | 403 => KeyStatus::Invalid,
            _ => KeyStatus::Unverified,
        },
        Err(_) => KeyStatus::Unverified,
    }
}

/// Whether live calls are switched off in this process (`WORKBENCH_NO_LIVE_LLM=1`).
pub fn live_disabled() -> bool {
    live_calls_disabled()
}
