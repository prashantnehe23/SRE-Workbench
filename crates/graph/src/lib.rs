//! Graph store (S0.3): the [`GraphStore`] trait, its record types, a conformance suite
//! every implementation must pass, and the implementations.
//!
//! Facts are stored as JSON documents of the `core` types, keyed on natural keys (R18):
//! a node by its [`Id`](sre_core::Id), an edge by [`EdgeKey`] (kind, from, to). Node ids are
//! unique across node kinds (ids such as `service:checkout` carry the kind).

pub mod conformance;
mod record;
pub mod sqlite;
mod store;

#[cfg(feature = "relate")]
pub mod relate_store;

pub use record::{
    Batch, Direction, EdgeKey, EdgeKind, EdgeRecord, FactKey, GraphError, Neighbour, NodeKind,
    NodeRecord, StoredFact, Subgraph,
};
pub use store::GraphStore;

/// The graph store the workbench uses by default: Relate when the `relate` feature is on (it is by
/// default), otherwise SQLite + petgraph. See `docs/adr/0001-graph-store.md`.
#[cfg(feature = "relate")]
pub type DefaultStore = relate_store::RelateGraph;
/// See the `relate` variant.
#[cfg(not(feature = "relate"))]
pub type DefaultStore = sqlite::SqliteGraph;

/// The file name [`DefaultStore`] uses inside a project's folder.
#[cfg(feature = "relate")]
pub const DEFAULT_STORE_FILE: &str = "graph.rl";
/// See the `relate` variant.
#[cfg(not(feature = "relate"))]
pub const DEFAULT_STORE_FILE: &str = "graph.sqlite";
