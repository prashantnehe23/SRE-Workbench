//! S0.8 / R12: provider keys come from the environment only, and a missing key says which variable.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::cell::RefCell;
use std::collections::HashMap;

use llm::config::{ConfigError, ProviderId, ProviderKeys};

fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    move |name| map.get(name).cloned()
}

const OPENAI: &str = "sk-proj-FAKEFAKEFAKEFAKE1234567890";
const MISTRAL: &str = "Zq9XfAKEmistralKEY0123456789abcdEFghij";

#[test]
fn keys_are_read_from_the_two_documented_variables() {
    let keys = ProviderKeys::from_env(env(&[
        ("OPENAI_API_KEY", OPENAI),
        ("MISTRAL_API_KEY", MISTRAL),
    ]));
    assert_eq!(keys.key(ProviderId::OpenAi).unwrap().expose(), OPENAI);
    assert_eq!(keys.key(ProviderId::Mistral).unwrap().expose(), MISTRAL);
    assert_eq!(ProviderId::OpenAi.env_var(), "OPENAI_API_KEY");
    assert_eq!(ProviderId::Mistral.env_var(), "MISTRAL_API_KEY");
}

#[test]
fn only_those_two_variables_are_ever_asked_for() {
    // Nothing else (no `.env` file, no other variable) is a source of keys.
    let asked = RefCell::new(Vec::new());
    let _ = ProviderKeys::from_env(|name| {
        asked.borrow_mut().push(name.to_owned());
        None
    });
    let mut asked = asked.into_inner();
    asked.sort();
    assert_eq!(asked, ["MISTRAL_API_KEY", "OPENAI_API_KEY"]);
}

#[test]
fn a_missing_key_is_an_error_that_names_the_variable() {
    let keys = ProviderKeys::from_env(env(&[("MISTRAL_API_KEY", MISTRAL)]));
    let err = keys.key(ProviderId::OpenAi).unwrap_err();
    assert!(matches!(
        err,
        ConfigError::MissingKey {
            provider: ProviderId::OpenAi,
            variable: "OPENAI_API_KEY"
        }
    ));
    let message = err.to_string();
    assert!(message.contains("OPENAI_API_KEY"), "{message}");
    assert!(message.contains("not set"), "{message}");
    // The other provider is unaffected, and its error would name its own variable.
    assert!(keys.key(ProviderId::Mistral).is_ok());
    let none = ProviderKeys::from_env(env(&[]));
    assert!(
        none.key(ProviderId::Mistral)
            .unwrap_err()
            .to_string()
            .contains("MISTRAL_API_KEY")
    );
}

#[test]
fn blank_values_count_as_missing_and_surrounding_whitespace_is_trimmed() {
    let keys = ProviderKeys::from_env(env(&[
        ("OPENAI_API_KEY", "   \n"),
        ("MISTRAL_API_KEY", &format!("  {MISTRAL}\n")),
    ]));
    assert!(keys.key(ProviderId::OpenAi).is_err());
    assert_eq!(keys.key(ProviderId::Mistral).unwrap().expose(), MISTRAL);
}

#[test]
fn which_providers_are_configured_can_be_listed_without_the_keys() {
    let keys = ProviderKeys::from_env(env(&[("OPENAI_API_KEY", OPENAI)]));
    assert_eq!(keys.configured(), vec![ProviderId::OpenAi]);
}

#[test]
fn a_key_never_shows_in_debug_output() {
    let keys = ProviderKeys::from_env(env(&[
        ("OPENAI_API_KEY", OPENAI),
        ("MISTRAL_API_KEY", MISTRAL),
    ]));
    let shown = format!(
        "{keys:?} {:?} {:#?}",
        keys.key(ProviderId::OpenAi).unwrap(),
        keys
    );
    assert!(
        !shown.contains(OPENAI) && !shown.contains(MISTRAL),
        "{shown}"
    );
    assert!(
        !shown.contains("sk-proj") && !shown.contains("Zq9X"),
        "{shown}"
    );
}

#[test]
fn the_redactor_built_from_the_keys_removes_them_from_any_text() {
    let keys = ProviderKeys::from_env(env(&[
        ("OPENAI_API_KEY", OPENAI),
        ("MISTRAL_API_KEY", MISTRAL),
    ]));
    let out = keys.redactor().redact(&format!("a {OPENAI} b {MISTRAL} c"));
    assert!(!out.contains(OPENAI) && !out.contains(MISTRAL), "{out}");
    assert!(out.starts_with("a ") && out.ends_with(" c"));
}
