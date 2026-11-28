# Changelog

## Unreleased

- S0.3: `graph` crate: `GraphStore` trait (upsert node/edge, atomic `upsert_batch`, get, neighbours, shortest path, journey subgraph, set status, list by status), a conformance suite run against every implementation, SQLite + petgraph store, and a Relate 1.4.0 store. Spike passed all five criteria, so Relate is the default (`graph::DefaultStore`); `--no-default-features` selects SQLite + petgraph. Decision and evidence in `docs/adr/0001-graph-store.md`. The S0.2 schema drift test now compares with object keys sorted, because Relate enables serde_json `preserve_order` workspace-wide; schema content is unchanged.
- S0.2: `core` domain types and fact envelope (R1): nine node types, eight edge types, validated `Id`, `EvidenceRef`, `Confidence` and `Target`, `Fact` trait, and 18 JSON Schemas committed under `schemas/` (regenerate with `UPDATE_SCHEMAS=1 cargo test -p core --test schemas`). Envelope is nested under `envelope`; `created_at` is caller-supplied unix milliseconds.
- S0.1: Cargo workspace (nine crates), Vite/React/TypeScript `ui/`, `make check`, wasm build check for `core`, loopback-only placeholder server. The `core` package's library is named `sre_core` so it does not shadow Rust's built-in `core`; import it as `sre_core`.
- Starter kit: design, backlog, progress tracker, Claude Code commands and reviewer agent.
