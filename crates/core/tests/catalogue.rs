//! S6.1: the failure-mode catalogue. A fixed list by component type, each entry mapped to one
//! reliability tenet, so analysis is consistent across services.

use std::collections::{BTreeMap, BTreeSet};

use sre_core::catalogue::{BUNDLED, CatalogueError, failure_modes, find, for_kind, parse};
use sre_core::{ComponentKind, Tenet};

const KINDS: [ComponentKind; 5] = [
    ComponentKind::SynchronousCall,
    ComponentKind::Queue,
    ComponentKind::Datastore,
    ComponentKind::Compute,
    ComponentKind::DataPipeline,
];

fn names(kind: ComponentKind) -> Vec<&'static str> {
    for_kind(kind).map(|e| e.name.as_str()).collect()
}

#[test]
fn the_bundled_data_file_parses() {
    assert!(parse(BUNDLED).is_ok(), "{:?}", parse(BUNDLED).err());
    assert!(!failure_modes().is_empty(), "the catalogue loaded");
}

#[test]
fn each_component_type_has_exactly_the_failure_modes_the_backlog_lists() {
    assert_eq!(
        names(ComponentKind::SynchronousCall),
        ["slow", "timeout", "error", "unavailable", "wrong response"]
    );
    assert_eq!(
        names(ComponentKind::Queue),
        ["lost", "duplicated", "delayed", "out of order"]
    );
    assert_eq!(
        names(ComponentKind::Datastore),
        ["unavailable", "slow", "stale", "lost write"]
    );
    assert_eq!(names(ComponentKind::Compute), ["saturation", "crash"]);
    assert_eq!(
        names(ComponentKind::DataPipeline),
        ["late", "incomplete", "incorrect"]
    );
    assert_eq!(failure_modes().len(), 5 + 4 + 4 + 2 + 3);
}

#[test]
fn every_entry_maps_to_one_tenet_and_says_what_it_is() {
    for e in failure_modes() {
        // `tenet` is a `Tenet`, so it is one of the eight by construction; the data file's word is
        // checked by `parse`. What is left to check is that each entry is described.
        assert!(
            !e.description.trim().is_empty(),
            "{} has no description",
            e.id
        );
        assert!(!e.name.trim().is_empty());
        let _: Tenet = e.tenet;
    }
}

#[test]
fn the_mapping_to_tenets_is_the_one_documented() {
    use Tenet::*;
    let t = |kind, name: &str| for_kind(kind).find(|e| e.name == name).unwrap().tenet;
    assert_eq!(t(ComponentKind::SynchronousCall, "slow"), Latency);
    assert_eq!(t(ComponentKind::SynchronousCall, "timeout"), Latency);
    assert_eq!(t(ComponentKind::SynchronousCall, "error"), Availability);
    assert_eq!(
        t(ComponentKind::SynchronousCall, "unavailable"),
        Availability
    );
    assert_eq!(
        t(ComponentKind::SynchronousCall, "wrong response"),
        Correctness
    );
    assert_eq!(t(ComponentKind::Queue, "lost"), Durability);
    assert_eq!(t(ComponentKind::Queue, "duplicated"), Correctness);
    assert_eq!(t(ComponentKind::Queue, "delayed"), Freshness);
    assert_eq!(t(ComponentKind::Queue, "out of order"), Correctness);
    assert_eq!(t(ComponentKind::Datastore, "unavailable"), Availability);
    assert_eq!(t(ComponentKind::Datastore, "slow"), Latency);
    assert_eq!(t(ComponentKind::Datastore, "stale"), Freshness);
    assert_eq!(t(ComponentKind::Datastore, "lost write"), Durability);
    assert_eq!(t(ComponentKind::Compute, "saturation"), Throughput);
    assert_eq!(t(ComponentKind::Compute, "crash"), Availability);
    assert_eq!(t(ComponentKind::DataPipeline, "late"), Freshness);
    assert_eq!(t(ComponentKind::DataPipeline, "incomplete"), Coverage);
    assert_eq!(t(ComponentKind::DataPipeline, "incorrect"), Correctness);
}

#[test]
fn ids_are_unique_stable_and_findable() {
    let ids: BTreeSet<&str> = failure_modes().iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids.len(), failure_modes().len(), "ids are unique");
    let e = find("sync_call.timeout").unwrap();
    assert_eq!(
        (e.kind, e.name.as_str()),
        (ComponentKind::SynchronousCall, "timeout")
    );
    assert!(find("sync_call.nope").is_none());
    // Within a kind the id carries the name, so a recorded analysis keeps meaning if entries are added.
    for kind in KINDS {
        let by_name: BTreeMap<&str, &str> = for_kind(kind)
            .map(|e| (e.name.as_str(), e.id.as_str()))
            .collect();
        assert_eq!(
            by_name.len(),
            for_kind(kind).count(),
            "{kind:?}: names are unique"
        );
    }
}

#[test]
fn a_malformed_data_file_is_refused_with_the_line_and_the_reason() {
    let bad = |text: &str| parse(text).unwrap_err().to_string();
    assert!(
        bad("sync_call\tx\tname\tlatency\n").contains("line 1"),
        "too few columns"
    );
    assert!(bad("nope\tid\tn\tlatency\tdesc\n").contains("component type"));
    assert!(bad("sync_call\tid\tn\tspeed\tdesc\n").contains("tenet"));
    assert!(bad("sync_call\tid\tn\tlatency\t \n").contains("description"));
    assert!(bad("sync_call\tid\tn\tlatency\td\nqueue\tid\tn\tlatency\td\n").contains("duplicate"));
    // Comments and blank lines are fine.
    let ok = parse("# a comment\n\nsync_call\tid\tn\tlatency\td\n").unwrap();
    assert_eq!(ok.len(), 1);
}

#[test]
fn windows_line_ends_and_stray_spaces_are_tolerated_and_a_tab_in_a_description_is_loud() {
    let crlf = parse("sync_call\tid\t name \tlatency\t d \r\n").unwrap();
    assert_eq!(
        (crlf[0].name.as_str(), crlf[0].description.as_str()),
        ("name", "d")
    );
    let e = parse("sync_call\tid\tn\tlatency\ta\tb\n").unwrap_err();
    assert!(e.to_string().contains("5 tab-separated columns"), "{e}");
}
