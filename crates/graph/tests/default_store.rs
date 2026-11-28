//! The default store is Relate (ADR 0001) and it opens through the shared trait.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use graph::{DefaultStore, GraphStore};

#[test]
#[cfg(feature = "relate")]
fn default_store_is_relate() {
    assert!(std::any::type_name::<DefaultStore>().ends_with("RelateGraph"));
}

#[test]
fn default_store_opens_and_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(feature = "relate")]
    let path = dir.path().join("graph.rl");
    #[cfg(not(feature = "relate"))]
    let path = dir.path().join("graph.sqlite");
    let store = DefaultStore::open(&path).unwrap();
    let id = sre_core::Id::new("service:none").unwrap();
    assert_eq!(store.get_node(&id).unwrap(), None);
}
