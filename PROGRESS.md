# Progress

One row per story. Status values: todo, in progress, review, done, blocked. Update only the rows of the story you are working on. Put the reason in Notes when blocked.

| Story | Title | Priority | Track | Status | Notes |
|---|---|---|---|---|---|
| S0.1 | Workspace and build | Must | Foundations | done | Library of package `core` is `sre_core`. `make check` runs `npm ci` (needs network on a fresh clone). |
| S0.2 | Domain types and fact envelope | Must | Foundations | done | Envelope nested under `envelope`; ids are natural-key strings. R2 (only the validator sets `verified`) is not enforced by types yet: `status` is a public field, to be enforced in S2.x. Tenet, ComponentKind, CallMode and EvidenceLocator variants to be confirmed by S6.1, S7.1, S3.4. |
| S0.3 | Graph store: Relate spike and fallback | Must | Foundations | done | Relate 1.4.0 passed all five spike criteria and is the default; SQLite + petgraph kept, passes the same suite. See docs/adr/0001-graph-store.md. Open risks: crash durability, scale, release timings. R2 is not enforced by the store. |
| S0.4 | Operational store | Must | Foundations | done | Lives in `pipeline::store` (no `store` crate in the layout). Layering risk: `llm`, `telemetry` and `ingest` need these tables but `pipeline` will depend on `llm`, so they must take a `rusqlite::Connection` rather than depend on `pipeline`, or the store moves to a leaf crate (decide by S3.2). `open()` is not yet called by any binary. Migration tests build v1 from the live SQL, so editing 0001 in place would not be caught. |
| S0.5 | HTTP API contract and server shell | Must | Foundations | done | Contract revised to v0.2.0 (33 operations, all contract-only) after two reviews: one journey per project, runs, typed facts, structured SLI (changes `core::Sli`), evidence resolver, Host\/Origin guard. Remaining gaps, to add with their epics but they change the generated client: edit\/confirm operations (journey steps S1.1, component rules and timeouts S4.4 which also needs a node type in `core`), conflicts list and resolve (S11.4), audit list (S11.7), llm_calls read, project export (S12.3). R9 (count limits) is only representable by `scope`; the S7 validator must enforce it. SPA deep links: server fallback to index.html for extension-less paths (decided). Not yet run through a real generator (openapi-typescript): do it in S0.6. |
| S0.6 | UI shell | Must | D | done | Client = openapi-typescript types + openapi-fetch (typed runtime library), read as satisfying \"generated, never handwritten\"; a stricter reading would emit per-operation functions (orval, hey-api). TypeScript pinned to 5.9 for openapi-typescript. Verified in a real browser but only against the 501 stub; populated screens are proven with mocks built from the contract's examples, so there is no end-to-end check until a data route exists. Phone-width layout checked by eye only (jsdom cannot test CSS). Reload test uses jsdom, not a real page reload. |
| S0.7 | Golden fixture | Must | Foundations | done | Recorded fixture (ORIGIN=recorded): 433 checkout journeys from the real demo 3.1.0 run in Colima. answer-key.yaml is a DRAFT drafted by Claude and checked against the traces; a person must review it (reviewed_by says PENDING). FINDINGS FOR LATER STORIES: (1) Kafka consumers (accounting, fraud-detection) are NOT in the checkout trace: checkout emits a `publish orders` producer span (kind producer) and the consumers' `receive orders` spans (kind consumer) are in their own traces joined by span LINKS. S3.4 must derive async edges from links and S5.1 must follow them. (2) `kafkaQueueProblems` floods the queue: 101 deliveries per order during that phase (9,120 repeat deliveries dropped from the fixture, at most 5 kept per order per consumer). (3) The demo compose files default to image tag `latest`; the recording pins DEMO_VERSION=3.1.0. (4) Trace file is 39.8 MiB plain JSON (~2.6 MiB in git). BLOCKING PREREQUISITE FOR S11.2 (and any scoring story): a named person must review and correct answer-key.yaml and set `reviewed_by` to a real name and date; S11.2 should refuse to score while it starts with PENDING, and the reviewer should add failure modes a model would not think of. Later stories: the file is a selection, not a traffic mix (34 failed of 433 checkouts, a queue-flood phase), so any SLI computed from it must be labelled demonstration data (R8); spans are time-sorted per resource group, not globally; S3.2 should stream the 40 MiB file; services in the traces but not the key (frontend-proxy, load-generator, flagd, ad, recommendation, image-provider, telemetry-docs) must be scoped out of the journey projection. |
| S0.8 | Configuration and secret handling | Must | Foundations | done | CARRY-FORWARD TO S2.3 (the provider call does not exist yet, so criterion "text sent to models" is proven only for the redactor and the `RedactedText` type): the call must take `RedactedText` for every text field with no `&str` overload; redact the final assembled prompt once, not its parts; build the redactor from `ProviderKeys::redactor()`, never `Redactor::standard()`; prove it with the replay provider by capturing the outgoing body and asserting no fake key or PEM; redact model responses before they are logged, recorded or stored. Suggest adding these to S2.3 in BACKLOG.md. KNOWN LIMITS: a registered key split across lines or characters is not removed; a bare unprefixed key that is not registered cannot be recognised; URL-encoded, base64 and case variants of a key are not matched; keys under 8 characters are silently not registered; response headers, redirects and streaming bodies are not redacted (`protect` buffers `/api` bodies up to 32 MiB); `Redactor::standard()` can still be used to make a `RedactedText` without the keys. |
| S1.1 | Describe a journey | Must | B | todo | |
| S1.2 | Approve the journey | Must | B | todo | |
| S2.1 | Stage state machine | Must | B | done | NOT HERE, BY DESIGN: stage gating (start only after the previous stage is approved: S1.2/S2.2), approval records, audit entries and actors (S2.2). FOR LATER STORIES: (1) call `recover()` at server startup BEFORE the listener binds, since a crash between the graph write and the state change leaves live `proposed` facts until it runs. (2) After a reject that stopped half way the stage is still awaiting approval with some facts rejected and `approve` is still legal: S2.2 must refuse to approve unless every fact in the stage is still proposed, and must flip the facts to approved. (3) DESIGN RISK for S3.x and S4.x: `upsert_batch` overwrites an existing node's status and body, so a later stage emitting an id another stage already wrote (a shared Service node) would demote that fact to `proposed`, and rejecting either stage would reject the shared fact. Decide a rule first (stage-scoped keys, or refuse to overwrite another stage's fact). (4) `stage_runs.output_json` holds the write intent (fact keys), not the result; the API `result` endpoint must read facts from the graph. (5) One engine per process: a second process's `recover` would fail a stage the first is running; fine for the single-user demo. (6) Map `StageError::IllegalTransition` to 409 `illegal_transition`. (7) `with_crash_hook` is a hidden test seam on a public type. |
| S2.2 | Approval gate | Must | B | done | NOT DONE, ON PURPOSE: (1) EDIT of stage output (the user story says approve, edit or reject; the criteria and the contract do not): it must go through the validator (R2) and write a `human`-source fact, so it is its own story and contract change (S4.4, S6.3, S7.4 own the specific edits). (2) The literal 'proposed fact absent from the next stage's prompt' test: no prompt exists until S2.8. `readable_facts` is the guarantee, tested on both backends. S2.8 MUST: build a stage's input only from `pipeline::gate::readable_facts` (never from raw graph reads; add a test that fails if the context builder reads the graph directly); add the literal test (seed a proposed and a rejected fact, build the prompt, assert their ids and text are absent); scope to the journey's subgraph (`readable_facts` is project-wide); and DECIDE, in an ADR, whether a `verified` fact of a stage still awaiting approval may be read (R4 sentence 2 allows it, sentence 1 is stricter). FOR LATER STORIES: (a) `approve_facts` failing after the state flip returns 500 and a retry gets 409 until the next restart's `recover()`: safe but opaque. (b) `updated_at` is null after a reject (both timestamps cleared). (c) The contract requires `comment` but the server accepts it missing; `approver_required` is in the contract but a blank name returns `invalid_request`: settle before S9.3. (d) Comments are stored unredacted in `approvals` and `audit_log`: S2.8 and any audit export must not feed them to a prompt unredacted. (e) A failing `recover_all` for any project aborts startup. (f) Graph ids are global within a project, so two runs of one project can overwrite each other's facts (see the S2.1 note). (g) Busy timeout and IMMEDIATE transactions are not covered by a contention test. |
| S2.3 | Provider trait and OpenAI adapter | Must | B | done | Redirects are not followed; a response with no token usage is an error (cost cap needs it). Not retried: connection failures, Retry-After ignored. CARRY-FORWARD: `OpenAiCompatible::new` accepts any `Redactor`, so using `ProviderKeys::redactor()` is convention only; the adapter-level proof that the outgoing body carries no key must be redone with the replay provider (S2.10) and the assembled prompt (S2.8). Replay fingerprint, `NoRecording` and the offline switch belong to S2.10. Tests need loopback binding (blocked by Claude Code's sandbox). |
| S2.4 | Mistral profile | Must | B | done | The "recorded" responses in `crates/llm/tests/recorded/` are AUTHORED from each vendor's published response shape, not captured live (no keys, offline); replace with real captures via S2.10 record mode. Mistral's `json_schema` structured output is assumed (DESIGN 12.6), not verified live. Choosing is pure data (`llm::select::ModelConfig`); nothing stores a project's config yet and no server route reads it: wire when stages call models (S2.5/S6.2). The shared suite covers success and 401 only; retry, timeout and missing-usage run against the OpenAI profile (same code path) and there are no recorded Mistral 429/5xx. |
| S2.5 | Structured output and repair | Must | B | done | Each call is reported as an `Attempt` (outcome label from `structured::outcome`, usage), on success and on failure, so S2.6 MUST write one `llm_calls` row per attempt and S11.1 computes the validity rate as `ok / (ok + schema_invalid)` from those rows; the in-memory `ValidityTally` is only a convenience. A fenced answer counts as first-pass valid (DESIGN 7 says 'parse first time'). S2.8 must also put the repair prompt's quoted answer inside the data delimiters (R11). A stage failing on `StructuredError` must call `StageEngine::fail` with `reason()` (S2.6 wires the gateway to the engine). Provider errors are not repaired. A code fence around the JSON is tolerated; anything else non-JSON is invalid. The repair prompt quotes the model's invalid answer (redacted). |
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
