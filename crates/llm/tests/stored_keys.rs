//! Keys the person typed into Settings: they take priority over the environment, are reported by
//! where they came from, are masked for display and are known to the redactor (R12). A key is also
//! checked with a cheap call to the provider before it is kept.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Mock, Reply};
use llm::config::{KeySource, ProviderId, ProviderKeys};
use llm::openai::Profile;
use llm::verify::{KeyStatus, verify_key};

fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
    move |name| {
        pairs
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| (*v).to_owned())
    }
}

#[test]
fn a_stored_key_beats_the_environment_and_each_says_where_it_came_from() {
    let keys = ProviderKeys::resolve(
        env(&[
            ("OPENAI_API_KEY", "sk-env-openai-111111"),
            ("MISTRAL_API_KEY", "env-mistral-222222"),
        ]),
        [(ProviderId::OpenAi, "sk-stored-openai-999999".to_owned())],
    );
    assert_eq!(
        keys.key(ProviderId::OpenAi).unwrap().expose(),
        "sk-stored-openai-999999"
    );
    assert_eq!(keys.source(ProviderId::OpenAi), Some(KeySource::Stored));
    assert_eq!(
        keys.key(ProviderId::Mistral).unwrap().expose(),
        "env-mistral-222222"
    );
    assert_eq!(
        keys.source(ProviderId::Mistral),
        Some(KeySource::Environment)
    );
}

#[test]
fn a_provider_with_no_key_anywhere_has_no_source_and_a_blank_stored_key_does_not_count() {
    let keys = ProviderKeys::resolve(env(&[]), [(ProviderId::Mistral, "   ".to_owned())]);
    assert_eq!(keys.source(ProviderId::Mistral), None);
    assert!(keys.key(ProviderId::Mistral).is_err());
    assert!(keys.configured().is_empty());
}

#[test]
fn the_redactor_knows_stored_and_environment_keys_alike() {
    let keys = ProviderKeys::resolve(
        env(&[("MISTRAL_API_KEY", "env-mistral-222222")]),
        [(ProviderId::OpenAi, "sk-stored-openai-999999".to_owned())],
    );
    let r = keys.redactor();
    let text = r.redact("a sk-stored-openai-999999 b env-mistral-222222 c");
    assert!(
        !text.contains("999999") && !text.contains("222222"),
        "{text}"
    );
}

#[test]
fn a_key_is_shown_as_dots_and_its_last_four_characters_only() {
    let keys = ProviderKeys::resolve(
        env(&[]),
        [(ProviderId::OpenAi, "sk-stored-openai-abcd".to_owned())],
    );
    let k = keys.key(ProviderId::OpenAi).unwrap();
    assert_eq!(k.hint(), "\u{2022}\u{2022}\u{2022}\u{2022}abcd");
    // Too short to show any of it safely.
    let short = ProviderKeys::resolve(env(&[]), [(ProviderId::OpenAi, "abcd1234".to_owned())]);
    assert_eq!(
        short.key(ProviderId::OpenAi).unwrap().hint(),
        "\u{2022}\u{2022}\u{2022}\u{2022}"
    );
    assert!(!format!("{keys:?}").contains("abcd"), "{keys:?}");
}

fn profile_for(mock: &Mock) -> Profile {
    Profile {
        base_url: mock.base_url.clone(),
        ..Profile::openai()
    }
}

fn keys_with(secret: &str) -> ProviderKeys {
    ProviderKeys::resolve(env(&[]), [(ProviderId::OpenAi, secret.to_owned())])
}

#[test]
fn a_key_the_provider_accepts_is_valid_and_is_sent_only_as_the_bearer_token() {
    let mock = Mock::start(vec![Reply::Json(200, r#"{"data":[]}"#.into())]);
    let keys = keys_with("sk-stored-openai-999999");
    let status = verify_key(
        &profile_for(&mock),
        keys.key(ProviderId::OpenAi).unwrap(),
        false,
    );
    assert_eq!(status, KeyStatus::Valid);
    let seen = mock.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/v1/models");
    assert_eq!(
        seen[0].authorization.as_deref(),
        Some("Bearer sk-stored-openai-999999")
    );
}

#[test]
fn a_key_the_provider_rejects_is_invalid() {
    for code in [401, 403] {
        let mock = Mock::start(vec![Reply::Json(
            code,
            r#"{"error":{"message":"bad key"}}"#.into(),
        )]);
        let keys = keys_with("sk-stored-openai-999999");
        assert_eq!(
            verify_key(
                &profile_for(&mock),
                keys.key(ProviderId::OpenAi).unwrap(),
                false
            ),
            KeyStatus::Invalid,
            "{code}"
        );
    }
}

#[test]
fn when_it_cannot_tell_the_key_is_unverified_not_rejected() {
    // A server error, a restricted key that may not list models (404), and a connection that fails.
    for reply in [
        Reply::Json(500, "{}".into()),
        Reply::Json(404, "{}".into()),
        Reply::Json(429, "{}".into()),
    ] {
        let mock = Mock::start(vec![reply]);
        let keys = keys_with("sk-stored-openai-999999");
        assert_eq!(
            verify_key(
                &profile_for(&mock),
                keys.key(ProviderId::OpenAi).unwrap(),
                false
            ),
            KeyStatus::Unverified
        );
    }
    let dead = Profile {
        base_url: "http://127.0.0.1:9/v1".into(),
        ..Profile::openai()
    };
    let keys = keys_with("sk-stored-openai-999999");
    assert_eq!(
        verify_key(&dead, keys.key(ProviderId::OpenAi).unwrap(), false),
        KeyStatus::Unverified
    );
}

#[test]
fn with_live_calls_switched_off_a_key_is_never_sent_anywhere_but_loopback() {
    let keys = keys_with("sk-stored-openai-999999");
    // The real OpenAI address: refused before any connection is opened, so nothing is sent.
    let status = verify_key(
        &Profile::openai(),
        keys.key(ProviderId::OpenAi).unwrap(),
        true,
    );
    assert_eq!(status, KeyStatus::Unverified);
}

#[test]
fn a_key_has_a_short_identifier_that_changes_with_the_key_and_reveals_nothing_of_it() {
    let a = keys_with("sk-stored-openai-aaaaaaaa");
    let b = keys_with("sk-stored-openai-bbbbbbbb");
    let ida = a.key(ProviderId::OpenAi).unwrap().id();
    assert_eq!(ida.len(), 12);
    assert_eq!(ida, a.key(ProviderId::OpenAi).unwrap().id(), "stable");
    assert_ne!(ida, b.key(ProviderId::OpenAi).unwrap().id());
    assert!(ida.chars().all(|c| c.is_ascii_hexdigit()));
    assert!(!"sk-stored-openai-aaaaaaaa".contains(&ida));
}

#[test]
fn a_redirect_is_not_followed_so_the_key_never_goes_to_another_address() {
    let elsewhere = Mock::start(vec![Reply::Json(200, r#"{"data":[]}"#.into())]);
    let mock = Mock::start(vec![Reply::Redirect(format!(
        "{}/models",
        elsewhere.base_url
    ))]);
    let keys = keys_with("sk-stored-openai-999999");
    let status = verify_key(
        &profile_for(&mock),
        keys.key(ProviderId::OpenAi).unwrap(),
        false,
    );
    assert_eq!(
        status,
        KeyStatus::Unverified,
        "a redirect is not an answer about the key"
    );
    assert_eq!(mock.requests().len(), 1);
    assert!(
        elsewhere.requests().is_empty(),
        "the redirect target must never be contacted"
    );
}
