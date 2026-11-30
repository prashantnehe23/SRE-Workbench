# SRE Workbench

A local workbench that takes one journey from description to an agreed SLO, error budget and dashboard. One Rust binary serves a TypeScript UI. First target: the OpenTelemetry demo's checkout-and-payment journey.

## Read first

- `BACKLOG.md`: the stories, acceptance criteria, global rules R1 to R20, Definition of Done. This is the source of truth for what to build.
- `DESIGN.md`: sections 3 (principles), 4 (architecture), 12 (invariants, targets, failure behaviour).
- `PROGRESS.md`: status of every story. Update it as you work.

## How to work

1. One story at a time. Use `/story <id>` or `/next`.
2. Check the story's dependencies in `PROGRESS.md` and the dependency table below. Do not start a story whose dependencies are not `done`.
3. Write the failing test first, then the code.
4. Run `make check` before calling anything done. Paste the real output; do not claim a pass you have not seen.
5. Ask the `story-reviewer` agent to review against the acceptance criteria and rules before marking a story `done`.
6. Commit per story: `S<id>: <title>`. Update `PROGRESS.md` and `CHANGELOG.md` in the same commit.
7. If an acceptance criterion cannot be met, stop, set the story to `blocked` with the reason, and tell the user. Never weaken a criterion or delete a test to get green.

## Rules that are never broken

Full text in `BACKLOG.md`. The ones most often at risk:

- Model output becomes `proposed` facts only; the validator alone sets `verified` (R2).
- Downstream stages read only `verified` or `approved` facts (R4).
- SLIs are good ÷ valid event counts in 1-minute buckets; percentiles are display only (R6).
- SLO window is 30 days rolling (R7).
- All SLO, budget and burn-rate maths live in `core`; `core` has no file, network or clock access and builds for `wasm32-unknown-unknown` (R13).
- No secret reaches a model, the browser or a log (R12). Never read or print `.env`.
- Load generator targets must be on the allowlist; default is loopback (R16).
- Server binds to 127.0.0.1 only (R19).
- Tests run offline: no live model calls, no Docker, no external network. Use the replay provider.
- Do not change the fact envelope (S0.2) or `api/openapi.yaml` (S0.5) without updating both sides and `CHANGELOG.md`.
- Do not add dependencies, components or features no story asks for.

## Layout (created in S0.1)

```
crates/core        types, fact envelope, catalogue, SLI menu, SLO maths (WASM-safe)
crates/graph       GraphStore trait, Relate and SQLite+petgraph implementations
crates/ingest      manifest, proto, OTLP, repository ingest
crates/analysis    tree-sitter extraction, criticality, FMEA rules
crates/llm         Provider trait, OpenAI and Mistral profiles, replay, metering
crates/pipeline    stage state machine, gates, context builder, validator
crates/sim         stub, proxy, load generator
crates/telemetry   span store, SLI engine
crates/server      axum API, embedded UI
ui/                Vite, React, TypeScript, Cytoscape.js
api/openapi.yaml   API contract
schemas/           generated JSON Schema
skills/            one Markdown skill file per pipeline stage
fixtures/          golden fixture and recorded model responses
docs/adr/          decision records
```

## Commands

- `make check`: format, lint, all tests (Rust and UI). Must pass before `done`.
- `cargo test -p <crate>`: one crate.
- `cargo build -p core --target wasm32-unknown-unknown`: portability check.
- `cargo run -p server`: start the workbench on 127.0.0.1.

## Conventions

- Rust: no `unwrap` or `expect` on fallible I/O outside tests; errors carry context; `clippy -D warnings` clean.
- TypeScript: strict mode; API client generated from `api/openapi.yaml`, never handwritten; no SLO arithmetic in the UI.
- Relate: read the current documentation at relatedb.ai before writing against it. Its Rust API was not verified when the design was written. S0.3 is a 60-minute spike; if it fails, use the SQLite + petgraph implementation and record why in `docs/adr/0001-graph-store.md`.
- Skill files in `skills/` are written in our own words with references; do not copy text from books.

## Cross-track dependencies

Within a track, stories run in numeric order. Across tracks:

| Story | Needs |
|---|---|
| S1.1 | S2.1, S2.3, S2.5, S2.8 |
| S4.3 | S2.5, S2.8, S2.9, S4.2 |
| S5.2 | S3.4, S4.2 |
| S6.2 | S5.2, S4.3, S6.1 |
| S7.2 | S6.3, S7.1 |
| S8.5 | S7.4, S8.3, S8.4 |
| S9.2 | S8.5, S9.1 |
| S10.1, S10.2 | S9.3, S3.6 |
| S12.1 | all Must stories |
| E13 stories | S12.1 (owner reordered on 30 Nov 2026: rest of E10 to E12 deferred) |
| S13.7 | S13.12 |
| S13.11 | S11.6 |
| Any UI story | S0.5, S0.6, and its epic's API stories |

## Scope reminder

Demonstration build: single user, no authentication, open-source fixture only. Do not point it at client systems or data.
