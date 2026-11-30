//! S10.2: the SLO status the dashboard shows, worked out by `core` for fixed counts and kept in
//! `fixtures/slo-status.json`. The UI test renders the panel from that same file, so a change in
//! `core`'s figures fails here until the fixture is regenerated and fails the UI test if the panel
//! no longer shows them. Regenerate with `UPDATE_FIXTURES=1 cargo test -p pipeline --test
//! slo_status_fixture`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use pipeline::slo_status::figures;
use serde_json::{Value, json};
use sre_core::Target;
use sre_core::budget::Counts;

const NOW: i64 = 1_800_000_000;

fn cases() -> Value {
    let t = Target::new(0.99).unwrap();
    let c = |good, valid| Counts { good, valid };
    let one = |name: &str, window: Counts, recent: Counts, origin: &str| {
        let (_, status) = figures(&format!("slo:{name}"), t, window, recent, NOW, origin);
        json!({"case": name, "now": NOW, "status": status})
    };
    json!([
        one("healthy", c(9_990, 10_000), c(100, 100), "observed"),
        one("burning", c(10_080, 10_100), c(90, 100), "synthetic"),
        one("exhausted", c(950, 1_000), c(100, 100), "synthetic"),
        one("no-data", c(0, 0), c(0, 0), "synthetic"),
    ])
}

#[test]
fn the_fixture_is_what_core_gives_for_these_counts() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/slo-status.json");
    let want = serde_json::to_string_pretty(&cases()).unwrap() + "\n";
    if std::env::var_os("UPDATE_FIXTURES").is_some() {
        std::fs::write(&path, &want).unwrap();
    }
    let have = std::fs::read_to_string(&path).expect("fixtures/slo-status.json exists");
    assert_eq!(have, want, "run with UPDATE_FIXTURES=1 to regenerate");
}

#[test]
fn the_cases_cover_every_state_and_no_data_is_never_a_number() {
    let v = cases();
    let states: Vec<&str> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["status"]["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["healthy", "burning", "exhausted", "no_data"]);
    let nd = &v[3]["status"];
    for k in [
        "compliance",
        "budget_remaining_ratio",
        "budget_remaining_events",
        "burn_rate",
        "projected_exhaustion",
    ] {
        assert!(nd[k].is_null(), "{k}: {nd}");
    }
}
