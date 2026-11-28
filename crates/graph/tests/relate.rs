//! Relate implementation against the conformance suite (spike, S0.3).
#![cfg(feature = "relate")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use graph::GraphError;
use graph::relate_store::RelateGraph;

fn open(path: &Path) -> Result<RelateGraph, GraphError> {
    RelateGraph::open(path)
}

graph::conformance_suite!("rl", open);
