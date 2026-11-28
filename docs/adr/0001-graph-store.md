# ADR 0001: Graph store

Status: pending the S0.3 spike.

## Context

The context graph needs an embedded store behind the `GraphStore` trait. Candidates: Relate by Neo4j (embedded, Cypher, single file) and SQLite + petgraph (fallback). See `DESIGN.md` section 8.

## Spike result (fill in during S0.3)

| Criterion | Result | Evidence |
|---|---|---|
| Embeds in-process from Rust | | |
| Persists to a single file and reopens intact | | |
| Idempotent upsert on a natural key | | |
| Variable-length path query correct | | |
| 5,000 nodes and 20,000 edges load in under 5 s | | |

Relate version tested:
Time spent:

## Decision

## Consequences
