//! The models a person may choose from: those with a price, because a model with no price cannot be
//! called (the cost cap would be unenforceable).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use llm::config::ProviderId;
use llm::price::PriceTable;

#[test]
fn the_catalogue_lists_every_priced_model_by_provider_then_name() {
    let list = PriceTable::bundled().unwrap().catalogue();
    let names: Vec<(ProviderId, &str)> = list
        .iter()
        .map(|m| (m.provider, m.model.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            (ProviderId::OpenAi, "gpt-4o"),
            (ProviderId::OpenAi, "gpt-4o-mini"),
            (ProviderId::Mistral, "mistral-large-latest"),
            (ProviderId::Mistral, "mistral-small-latest"),
        ]
    );
    let mini = list.iter().find(|m| m.model == "gpt-4o-mini").unwrap();
    assert!((mini.input - 0.15).abs() < 1e-9 && (mini.output - 0.60).abs() < 1e-9);
}

#[test]
fn a_model_not_in_the_catalogue_is_not_in_it() {
    let t = PriceTable::bundled().unwrap();
    assert!(t.has(ProviderId::OpenAi, "gpt-4o"));
    assert!(!t.has(ProviderId::OpenAi, "gpt-9"));
    assert!(
        !t.has(ProviderId::Mistral, "gpt-4o"),
        "the provider matters"
    );
}
