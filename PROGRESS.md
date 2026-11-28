# Progress

One row per story. Status values: todo, in progress, review, done, blocked. Update only the rows of the story you are working on. Put the reason in Notes when blocked.

| Story | Title | Priority | Track | Status | Notes |
|---|---|---|---|---|---|
| S0.1 | Workspace and build | Must | Foundations | done | Library of package `core` is `sre_core`. `make check` runs `npm ci` (needs network on a fresh clone). |
| S0.2 | Domain types and fact envelope | Must | Foundations | done | Envelope nested under `envelope`; ids are natural-key strings. R2 (only the validator sets `verified`) is not enforced by types yet: `status` is a public field, to be enforced in S2.x. Tenet, ComponentKind, CallMode and EvidenceLocator variants to be confirmed by S6.1, S7.1, S3.4. |
| S0.3 | Graph store: Relate spike and fallback | Must | Foundations | done | Relate 1.4.0 passed all five spike criteria and is the default; SQLite + petgraph kept, passes the same suite. See docs/adr/0001-graph-store.md. Open risks: crash durability, scale, release timings. R2 is not enforced by the store. |
| S0.4 | Operational store | Must | Foundations | done | Lives in `pipeline::store` (no `store` crate in the layout). Layering risk: `llm`, `telemetry` and `ingest` need these tables but `pipeline` will depend on `llm`, so they must take a `rusqlite::Connection` rather than depend on `pipeline`, or the store moves to a leaf crate (decide by S3.2). `open()` is not yet called by any binary. Migration tests build v1 from the live SQL, so editing 0001 in place would not be caught. |
| S0.5 | HTTP API contract and server shell | Must | Foundations | done | 30 operations, all contract-only (501) until built. PENDING USER REVIEW of the contract before S0.6 and the epics depend on it: reviewer found gaps, highest cost first: stages are per project but FMEA/service view/dashboard per journey (one journey per project, or scope stages under a journey?); SLI definition is prose, not a structured measurement spec (R6, R9, S7.3); edges and facts have no ids (S3.6, S4.4, S11.4, S11.7); node/edge `body` is untyped; dashboard markers lack component names; `StageResult` cannot carry simulations or SLOs; no run concept for metrics and cost cap (S11.1, S2.6); `Decision.approver_role` free text vs SLO role enum. Security: no Host/Origin check (DNS rebinding, CSRF on bodiless POSTs). SPA deep links 404. |
| S0.6 | UI shell | Must | D | todo | |
| S0.7 | Golden fixture | Must | Foundations | todo | |
| S0.8 | Configuration and secret handling | Must | Foundations | todo | |
| S1.1 | Describe a journey | Must | B | todo | |
| S1.2 | Approve the journey | Must | B | todo | |
| S2.1 | Stage state machine | Must | B | todo | |
| S2.2 | Approval gate | Must | B | todo | |
| S2.3 | Provider trait and OpenAI adapter | Must | B | todo | |
| S2.4 | Mistral profile | Must | B | todo | |
| S2.5 | Structured output and repair | Must | B | todo | |
| S2.6 | Metering and cost cap | Must | B | todo | |
| S2.7 | Skill files | Must | B | todo | |
| S2.8 | Context builder | Must | B | todo | |
| S2.9 | Fact validator | Must | B | todo | |
| S2.10 | Record and replay | Must | B | todo | |
| S3.1 | Manifest and interface parsers | Must | A | todo | |
| S3.2 | Telemetry import | Must | A | todo | |
| S3.3 | Live OTLP receiver | Should | A | todo | |
| S3.4 | Trace-derived topology | Must | A | todo | |
| S3.5 | Reconciliation and conflicts | Must | A | todo | |
| S3.6 | Topology view | Must | D | todo | |
| S4.1 | Repository ingest and service mapping | Must | A | todo | |
| S4.2 | Structural extraction | Must | A | todo | |
| S4.3 | Business-rule enrichment | Must | A | todo | |
| S4.4 | Component detail view | Must | D | todo | |
| S5.1 | Journey projection | Must | A | todo | |
| S5.2 | Criticality score | Must | A | todo | |
| S5.3 | Service view screen | Must | D | todo | |
| S6.1 | Failure-mode catalogue | Must | B | todo | |
| S6.2 | FMEA generation and scoring | Must | B | todo | |
| S6.3 | FMEA review | Must | D | todo | |
| S7.1 | SLI menu | Must | B | todo | |
| S7.2 | SLI proposal | Must | B | todo | |
| S7.3 | Instrumentation plan | Must | B | todo | |
| S7.4 | SLI review | Must | D | todo | |
| S8.1 | HTTP stub | Must | C | todo | |
| S8.2 | Fault-injecting proxy | Should | C | todo | |
| S8.3 | Load generator | Must | C | todo | |
| S8.4 | SLI engine | Must | C | todo | |
| S8.5 | Baseline run and report | Must | C | todo | |
| S9.1 | SLO arithmetic | Must | C | todo | |
| S9.2 | SLO options | Must | C | todo | |
| S9.3 | Agreement record | Must | C | todo | |
| S9.4 | Error budget policy | Must | C | todo | |
| S9.5 | Burn-rate alerts and exports | Must | C | todo | |
| S10.1 | Journey and topology overlay | Must | D | todo | |
| S10.2 | SLO status panel | Must | D | todo | |
| S10.3 | Live refresh | Should | D | todo | |
| S10.4 | HTML snapshot export | Stretch | Integration | todo | |
| S11.1 | Run metrics panel | Must | Integration | todo | |
| S11.2 | Golden-set score | Should | Integration | todo | |
| S11.3 | Cross-run agreement | Stretch | Integration | todo | |
| S11.4 | Conflict review | Should | Integration | todo | |
| S11.5 | Injection resistance test | Must | Integration | todo | |
| S11.6 | Context guardrail tests | Must | Integration | todo | |
| S11.7 | Audit log | Should | Integration | todo | |
| S12.1 | End-to-end test | Must | Integration | todo | |
| S12.2 | Packaging and runbook | Must | Integration | todo | |
| S12.3 | Project export and import | Should | Integration | todo | |
| S12.4 | Neo4j connectivity note | Stretch | Integration | todo | |
