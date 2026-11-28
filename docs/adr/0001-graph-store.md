# ADR 0001: Graph store

Status: accepted (S0.3 spike passed; Relate is the default).

## Context

The context graph needs an embedded store behind the `GraphStore` trait. Candidates: Relate by Neo4j (embedded, Cypher, single file) and SQLite + petgraph (fallback). See `DESIGN.md` section 8.

## Spike result

Both implementations run the same conformance suite (`crates/graph/src/conformance.rs`, 11 cases, one `#[test]` each per backend). Relate was exercised through `crates/graph/src/relate_store.rs` against the real `relate` crate, not a mock.

| Criterion | Result | Evidence |
|---|---|---|
| Embeds in-process from Rust | Pass | `RelateGraph::open` calls `relate::Database::open(path)`; no server or separate process. Cold compile of `relate` and its dependencies took about 27 s. |
| Persists to a single file and reopens intact | Pass | `persists_to_a_single_file_and_reopens`: after the store is dropped the directory holds exactly one file (`graph.rl`); reopening returns the nodes, the edge and an `Approved` status. |
| Idempotent upsert on a natural key | Pass | `upsert_node_is_idempotent_and_updates` and `upsert_edge_is_idempotent_and_needs_endpoints`: three writes give one fact; a changed body replaces it. Implemented with Cypher `MERGE`. |
| Variable-length path query correct | Pass | `path_query_is_directed_shortest_and_bounded` (directed, shortest, hop bound, unreachable) and, on the 5,000-node graph, five path queries whose hop counts equal an independent BFS. Implemented with `ANY SHORTEST (a)-[*1..N]->(b)`. |
| 5,000 nodes and 20,000 edges load in under 5 s | Pass | `loads_5000_nodes_and_20000_edges_under_5s`: 2.9 s to 3.3 s over three runs in a debug build, in one transaction using `UNWIND` batches. SQLite + petgraph took well under 1 s. |

Relate version tested: 1.4.0 (crates.io, `cargo search` on 2026-11-28). Its documentation is inconsistent about the version: the Rust API page says 1.2.0 while other pages say 1.4.0.
Time spent: about 7 minutes of spike wall-clock (17:01:50Z to 17:08:38Z on 2026-11-28), inside the 60-minute timebox. The `GraphStore` trait, conformance suite and SQLite implementation were written alongside.

## Decision

Relate is the default graph store (`graph::DefaultStore`). The SQLite + petgraph implementation stays in the tree, passes the same suite, and is selected by building `graph` with `--no-default-features`. Both must keep passing the conformance suite.

## Consequences

- Cypher is available for later stories, and the Neo4j upgrade path in `DESIGN.md` is open.
- Relate adds heavy dependencies and compile time (the `parquet` default feature among them). If this hurts, `--no-default-features` removes it.
- Not verified by the spike, so treat as open risks: durability after a crash or kill (the suite only tests clean close and reopen); behaviour at the `DESIGN.md` scale of 1 million spans (graph is much smaller, but untested); release-build timings; and Rust on macOS arm64 is implied but not named in Relate's platform table (it did build and run here on aarch64-apple-darwin).
- Relate documents a single writer per `.rl` file (`Error::Locked`) and forward-only store-format migration; an older binary cannot open a store a newer one wrote. S0.4's backup-before-migrate step should cover the graph file.
- Explicit path bounds above 500 hops are refused by Relate; `RelateGraph::path` clamps to 500.
- The project accepts issues only, not external pull requests, so fixes depend on the maintainers.
- Both backends keep a node's `status` in step with `body.envelope.status` in `set_status`. The graph store does not enforce R2 (only the validator may set `verified`); that belongs to the stage code.
