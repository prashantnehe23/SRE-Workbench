//! SQLite + petgraph implementation against the conformance suite.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use graph::GraphError;
use graph::sqlite::SqliteGraph;

fn open(path: &Path) -> Result<SqliteGraph, GraphError> {
    SqliteGraph::open(path)
}

graph::conformance_suite!("sqlite", open);
