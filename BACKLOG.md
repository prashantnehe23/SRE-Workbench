# SRE Workbench: Requirement Backlog

Version 1, 28 November 2026. Companion to `DESIGN.md`. AI-assisted draft; review before sharing outside the team.

## Summary

- **Goal:** a local workbench that takes one journey from description to an agreed SLO, error budget and dashboard, proven end to end on the OpenTelemetry demo's checkout-and-payment journey.
- **Shape:** 13 epics, 65 stories: 55 **Must** (the end-to-end slice), 7 **Should**, 3 **Stretch**. Fifty-five Must stories in one day is only feasible with the four tracks running in parallel; if time runs short, cut Stretch, then Should, and never the tests behind the global rules.
- **Confirmed decisions:** Rust binary + TypeScript UI; Relate by Neo4j embedded graph (spike, with SQLite + petgraph fallback); SQLite for operational data; OpenAI and Mistral first; SLIs as good/valid ratios; 30-day rolling SLO window; staged pipeline with approval gates.
- **Added after the demo plan:** E13 (12 UI redesign stories, from `docs/ux/workbench-redesign.html`) and post-demo items X9 to X11. They are outside the 65-story count.
- **Reprioritised (owner, 30 November 2026):** the redesign is the product's UI, not a later extra. Order from here: S12.1, then E13 (order in the E13 section), with S11.6 before S13.11. S10.3, S10.4, S11.1 to S11.5, S11.7 and S12.2 to S12.4 are deferred until after E13.
- **How to use this file:** build E0 first, in order. After S0.2 and S0.5 are merged, the four tracks in "Build order" can run in parallel. Every story must satisfy the global rules and the Definition of Done as well as its own acceptance criteria.

## Instructions for builder models

1. Read `DESIGN.md` sections 3, 4 and 12 before writing code.
2. Take one story at a time. Do not start a story whose dependencies are not merged.
3. Write the failing test first, then the code. Tests must run offline: no live LLM calls, no Docker, no external network.
4. Do not change the fact envelope (S0.2) or the API contract (S0.5) without updating both and noting it in `CHANGELOG.md`.
5. If an acceptance criterion cannot be met, stop and record why in the story's notes. Do not weaken the criterion.
6. Do not add dependencies, components or features that no story asks for.
7. For Relate, read the current documentation at relatedb.ai before coding; its Rust API was not verified when this backlog was written.

## Global rules

Stories cite these by number. They apply everywhere whether cited or not.

| ID | Rule |
|---|---|
| R1 | **Fact envelope.** Every graph node and edge carries `source` (trace, code, manifest, doc, llm, human), `confidence` (0 to 1), `evidence_ref`, `commit`, `stage`, `status` (proposed, verified, approved, rejected), `created_at`. |
| R2 | **No direct LLM writes.** Model output becomes `proposed` facts only. A fact becomes `verified` only when the validator confirms its evidence. |
| R3 | **Deterministic first.** If a parser, graph query or arithmetic can produce the result, the LLM is not used for it. |
| R4 | **Approval gates.** A stage's output feeds the next stage only after a named person approves it. Downstream stages read only `verified` or `approved` facts. |
| R5 | **Source precedence.** trace > code > manifest > doc > llm. On disagreement the higher source wins, the lower fact is kept and marked, and a conflict record is written. |
| R6 | **SLI form.** An SLI is good events ÷ valid events, stored as counts in 1-minute buckets. Percentiles are for display and threshold selection only. A latency objective may be *stated* as a percentile against a time (`p99 ≤ 300 ms` is the same claim as "99% of requests within 300 ms"), and a throughput SLI may count seconds with traffic (a second is good when it serves at least the minimum rate), but both stay good ÷ valid in 1-minute buckets. |
| R7 | **SLO window.** 30-day rolling. Error budget = 1 − target. |
| R8 | **Synthetic is labelled.** Any number from simulation carries `origin = synthetic` and is shown with that label everywhere, including exports. |
| R9 | **Boundary first.** Each journey gets 1 or 2 SLIs at the user-facing boundary before any component SLI; at most 3 component SLIs per journey by default. |
| R10 | **Scoped context.** A stage prompt contains one skill file, the journey subgraph for that stage, and nothing else, within a 12,000-token input budget (configurable). |
| R11 | **Untrusted content.** Repository, document and telemetry content is passed to models as delimited data. Every model response must validate against the stage's JSON Schema; one repair attempt, then the stage fails. |
| R12 | **Secrets.** API keys come from environment variables, or are typed into Settings and stored encrypted (owner decision, 30 Nov 2026, ADR 0003). A key is never returned to the browser, written to a log or sent to a model; neither are keys and secrets found in source. |
| R13 | **Portable core.** The `core` crate has no file, network or clock access and compiles to `wasm32-unknown-unknown`. All SLO, budget and burn-rate maths live there and nowhere else. |
| R14 | **Metering.** Every model call records provider, model, stage, run, input and output tokens, latency, cost and outcome. |
| R15 | **Standard outputs.** SLOs export as OpenSLO YAML and Prometheus rules. |
| R16 | **Safe load.** The load generator is open-loop (fixed arrival rate) and sends only to allowlisted targets; the default allowlist is loopback addresses. |
| R17 | **One home per datum.** Graph facts in the graph store; telemetry, runs, approvals, conflicts, model calls in SQLite; nothing of record in the browser. |
| R18 | **Idempotent stages.** Facts are upserted on a natural key; re-running a stage creates no duplicates. |
| R19 | **Local only.** The server binds to 127.0.0.1. |
| R20 | **Honest naming.** Service ranking is called "criticality score". The product does not describe it as machine learning. |

## Definition of Done (every story)

- Acceptance criteria pass as automated tests against the fixture or recorded model responses.
- `cargo fmt`, `cargo clippy -D warnings`, `cargo test`, and the UI's lint and tests pass via `make check`.
- No new warnings, no `unwrap` on fallible I/O in non-test code, errors carry context.
- Public types and endpoints are documented; `CHANGELOG.md` updated.
- No rule in the table above is broken.

## Build order

| Track | Epics | Starts after |
|---|---|---|
| Foundations (serial) | E0 | — |
| A: graph and ingestion | E3, E4, E5 | S0.2, S0.3, S0.7 |
| B: pipeline and LLM | E2, E1, E6, E7 | S0.2, S0.4 |
| C: measurement | E8, E9 | S0.2, S0.4 |
| D: UI | S0.6, then the UI stories in each epic | S0.5 |
| Integration | E10, E11, E12 | Tracks A to C |
| UX redesign (next, by owner decision) | E13 | S12.1 |

---

## E0 Foundations

**S0.1 Workspace and build** — Must
As a builder I want one workspace so that all crates build and test with one command.
- Cargo workspace with crates `core`, `graph`, `ingest`, `analysis`, `llm`, `pipeline`, `sim`, `telemetry`, `server`; UI in `ui/` (Vite, React, TypeScript).
- `make check` runs format, lint and tests for Rust and UI and exits non-zero on any failure.
- `cargo build -p core --target wasm32-unknown-unknown` succeeds (R13).
- `cargo run -p server` starts and serves a placeholder page.

**S0.2 Domain types and fact envelope** — Must
As a builder I want shared types so that every stage reads and writes the same shapes.
- `core` defines Journey, Step, Service, Component, ExternalDependency, FailureMode, SLI, SLO, Evidence and edges TRAVERSES, CALLS, HAS, AFFECTS, MEASURED_AT, DETECTS, TARGETS, SUPPORTED_BY.
- Every node and edge type embeds the fact envelope (R1); constructing one without `source` and `evidence_ref` does not compile or fails validation.
- JSON Schema is generated for every type and committed under `schemas/`.
- Journey has `kind`: request_response, data_pipeline or storage.
- Round-trip test: serialize, deserialize, equal.

**S0.3 Graph store: Relate spike and fallback** — Must, timebox 60 minutes for the spike
As a builder I want a `GraphStore` trait with a proven backend so that graph queries do not depend on an untested product.
- `GraphStore` trait covers: upsert node, upsert edge, get by key, neighbours, path query between two nodes, subgraph for a journey, set status, list by status.
- A conformance test suite exercises the trait and is run against every implementation.
- Spike pass criteria for Relate: embeds in-process from Rust; persists to a single file and reopens with data intact; upsert on a natural key is idempotent (R18); a variable-length path query returns correct results; loading 5,000 nodes and 20,000 edges takes under 5 s.
- If all pass, the Relate implementation is the default. If any fails or the timebox expires, the SQLite + petgraph implementation is the default and the reason is recorded in `docs/adr/0001-graph-store.md`.
- Whichever is chosen, the conformance suite passes.

**S0.4 Operational store** — Must
As a builder I want SQLite tables for non-graph data so that each datum has one home (R17).
- Versioned migrations create: projects, runs, stage_runs, approvals, llm_calls, spans, sli_buckets, simulations, conflicts, audit_log.
- Before applying a migration the binary copies the database and graph file to a timestamped backup.
- A test applies all migrations to an empty database and to a database at the previous version.

**S0.5 HTTP API contract and server shell** — Must
As a UI builder I want a fixed contract so that front and back end can be built in parallel.
- OpenAPI document under `api/openapi.yaml` covers projects, journeys, stages (start, status, result, approve, reject), graph (topology, service view), FMEA, SLIs, simulations, SLOs, dashboard, metrics, exports.
- Server binds to 127.0.0.1 only; a test asserts a non-loopback bind is refused (R19).
- Errors use one JSON shape with `code`, `message`, `detail`.
- UI assets are embedded in the binary.
- A contract test checks every implemented route against the OpenAPI document.

**S0.6 UI shell** — Must
As a user I want to see where I am in the process so that I know what is done and what is waiting for me.
- Left navigation lists the nine stages with status: not started, running, awaiting approval, approved, failed.
- Project selector and a persistent "synthetic data" indicator slot (R8).
- TypeScript API client is generated from `openapi.yaml`, not handwritten.
- The UI stores no data of record; a page reload shows the same state (R17).

**S0.7 Golden fixture** — Must
As a builder I want a recorded fixture so that every stage is testable offline.
- `fixtures/otel-demo/` holds: the demo repository at a pinned commit (or a script that fetches that commit), its compose and proto files, and an OTLP JSON trace export covering at least 200 checkout journeys.
- `fixtures/otel-demo/answer-key.yaml` lists the expected services on the checkout journey, the expected checkout → payment synchronous edge, the expected asynchronous consumers of the queue, and at least 5 expected failure modes.
- `fixtures/README.md` explains how the trace export was produced.

**S0.8 Configuration and secret handling** — Must
As a user I want keys kept out of harm's way so that using the tool does not leak them (R12).
- Provider keys are read from `OPENAI_API_KEY` and `MISTRAL_API_KEY`, or typed into Settings (ADR 0003, which wins); missing keys produce a clear error naming the variable and where to add one.
- A redaction filter is applied to all log output and all text sent to models; a test feeds a fake key and private-key block through both paths and asserts neither appears.
- No endpoint returns a key or a redacted secret's original value.

## E1 Journey capture

**S1.1 Describe a journey** — Must
As an SRE I want to describe a journey in plain language so that the workbench has the business context everything else hangs on.
- Form takes name, kind (request_response, data_pipeline, storage), free-text description, business impact, entry point.
- The model structures the text into ordered steps; output validates against the Journey schema (R11).
- Steps are `proposed` with `source = llm` until the user confirms or edits them; edited steps become `source = human` (R1, R2).
- With the fixture description "shopper pays for the cart at checkout", steps include cart review, place order, payment, confirmation.

**S1.2 Approve the journey** — Must
As an SRE I want to approve the journey so that later stages work from an agreed description (R4).
- Approval records approver name, role, timestamp and optional comment.
- Stage 2 cannot start until the journey is approved; the API returns a 409 with a clear message.

## E2 Pipeline engine and LLM gateway

**S2.1 Stage state machine** — Must
As a user I want stages that can stop and resume so that a failure does not lose work.
- States: pending, running, awaiting_approval, approved, failed. Illegal transitions are rejected.
- Each stage writes its output in one transaction; a simulated crash mid-stage leaves either the previous state or `failed`, never partial output.
- Re-running a stage produces no duplicate facts (R18).
- Rejecting a stage returns it to pending and marks its facts `rejected`.

**S2.2 Approval gate** — Must
As a reviewer I want to approve, edit or reject stage output so that people stay in control (R4).
- One reusable gate component and endpoint used by every stage.
- Downstream context building excludes `proposed` and `rejected` facts; a test seeds a proposed fact and asserts it is absent from the next stage's prompt.
- Every decision is written to `audit_log`.

**S2.3 Provider trait and OpenAI adapter** — Must
As a builder I want one interface to models so that providers can be swapped.
- `Provider` trait: chat with structured output, returns content plus token usage.
- OpenAI chat-completions adapter with 120 s timeout and 2 retries with exponential backoff on timeout, 429 and 5xx.
- Base URL is configurable so the same adapter serves other compatible endpoints later.

**S2.4 Mistral profile** — Must
As a user I want to choose Mistral so that I am not tied to one vendor.
- Mistral is selectable per project and per stage through configuration.
- The same test suite passes against recorded OpenAI and recorded Mistral responses.

**S2.5 Structured output and repair** — Must
As a builder I want validated model output so that malformed or injected responses cannot enter the pipeline (R11).
- Requests use JSON Schema structured output where the provider supports it, otherwise JSON mode.
- Every response is validated against the stage schema. On failure one repair call is made with the validation error; a second failure fails the stage with the error stored.
- Schema validity rate is recorded per stage (feeds S11.1).

**S2.6 Metering and cost cap** — Must
As a user I want to see and limit spend so that a run cannot surprise me (R14).
- Every call writes a row to `llm_calls` with all R14 fields.
- A per-run cost cap (default USD 5) is checked before each call; when reached the stage halts with status `failed` and reason `cost_cap`, and can resume after the cap is raised.
- Prices per model are configuration, not code.

**S2.7 Skill files** — Must
As an SRE lead I want each stage grounded in written practice so that proposals follow SRE method rather than model habit.
- `skills/` holds one Markdown file per stage: journey, topology, code, fmea, sli, slo.
- Each file states the method, the output schema, and worked examples, in the team's own words with references to sources rather than copied text.
- The loader attaches exactly one skill file to a stage prompt (R10); a test asserts no second skill is present.

**S2.8 Context builder** — Must
As a builder I want prompts assembled from the graph so that context stays small, relevant and clean (R10).
- Input is a stage and a journey; output is a compact structured record set drawn only from that journey's subgraph.
- Enforces the token budget by dropping lowest-criticality components first and records what was dropped.
- Wraps all repository and document content in data delimiters with an instruction that it is not to be followed (R11).
- Applies redaction (R12).

**S2.9 Fact validator** — Must
As a builder I want proposed facts checked against their evidence so that wrong facts do not spread (R2).
- For code evidence: the cited file exists at the cited commit and the cited line range contains the cited symbol or value.
- For trace evidence: the cited trace and span ids exist in the store.
- Pass sets `verified`; fail leaves `proposed` with the failure reason.
- Test: a fabricated citation is not verified and does not appear in any later prompt.

**S2.10 Record and replay** — Must
As a builder I want recorded model responses so that tests run offline and repeatably.
- A replay provider serves responses keyed by a hash of the request.
- A record mode captures live responses to `fixtures/llm/` when explicitly enabled.
- CI uses replay only; a test fails if any test attempts a live call.

## E3 Topology

**S3.1 Manifest and interface parsers** — Must
As an SRE I want the declared architecture read automatically so that I do not draw it by hand (R3).
- Parses docker-compose services and their environment-variable addresses, and proto service definitions.
- Produces Service nodes and CALLS edges with `source = manifest`.
- On the fixture, every service in the answer key is found.

**S3.2 Telemetry import** — Must
As an SRE I want to load trace data so that the topology reflects what actually runs.
- Imports OTLP JSON trace files into `spans`; one transaction per file.
- De-duplicates on trace id + span id; importing the same file twice changes nothing.
- Rejects malformed files with a message naming the first bad record.

**S3.3 Live OTLP receiver** — Should
As an SRE I want to point a collector at the workbench so that data arrives continuously.
- Accepts OTLP/HTTP traces on port 4318, loopback only (R19).
- Uses the same storage path and de-duplication as S3.2.

**S3.4 Trace-derived topology** — Must
As an SRE I want call edges derived from traces so that the graph shows real dependencies.
- Aggregates parent-child spans across services into CALLS edges with call count, protocol, and sync or async (from span kind), `source = trace`.
- On the fixture, checkout → payment is found as synchronous and the queue consumers as asynchronous, matching the answer key.

**S3.5 Reconciliation and conflicts** — Must
As an SRE I want disagreements between sources made visible so that I can trust the graph (R5).
- Where manifest and trace disagree, the trace fact is active, the manifest's claim is kept as its evidence node and written out in the reason of a row in `conflicts` (the graph cannot hold two `CALLS` edges for one pair; amended by the owner on 28 November 2026, option A).
- An edge present in manifests but never seen in traces is flagged "declared, not observed", not deleted.
- Test seeds a contradictory manifest and asserts all three behaviours.

**S3.6 Topology view** — Must
As a user I want to see the service graph so that I can check it against what I know.
- Renders services and edges with Cytoscape.js; sync and async edges are visually distinct; conflicted edges are marked.
- Clicking a node or edge opens its facts with source, confidence and evidence link (R1).
- 200 nodes render in under 2 s.

## E4 Code analysis

**S4.1 Repository ingest and service mapping** — Must
As an SRE I want code mapped to services so that code findings attach to the right component.
- Takes a local path; records the commit hash on every fact produced (R1).
- Maps directories to services using compose build contexts; unmapped directories are listed.
- Runs a secret scan and records locations to redact (R12).

**S4.2 Structural extraction** — Must
As an SRE I want endpoints, outbound calls, timeouts and retries extracted so that business rules hidden in code surface (R3).
- tree-sitter extraction for Go and JavaScript: inbound handlers, outbound client calls, timeout and deadline values, retry settings, error-handling branches on outbound calls.
- Each finding becomes a Component or an edge property with file and line evidence, `source = code`.
- On the fixture, the checkout service's call to payment and the payment service's charge handler are found.

**S4.3 Business-rule enrichment** — Must
As an SRE I want the rules around each call explained so that failure analysis has real behaviour to work from.
- For each component on the journey, the model receives the extracted structure plus the cited code span and proposes rules such as "on timeout the request is aborted and an error is returned to the user".
- Every rule cites file and line and passes through the validator (R2, S2.9).
- Evidence coverage for this stage on the fixture is at least 90%; rules that fail validation are shown as unverified, not hidden.

**S4.4 Component detail view** — Must
As a user I want to read a component's rules with their evidence so that I can confirm or correct them.
- Drawer lists rules, timeouts, retries with source, confidence and a link to file and line.
- Users can edit or reject a rule; edits become `source = human`.

## E5 Service view and criticality

**S5.1 Journey projection** — Must
As an SRE I want only the part of the system this journey uses so that analysis stays focused.
- Service view is a query on the graph (services and edges on traces that start at the journey's entry point), not a copy.
- On the fixture the projection matches the answer key's service list.

**S5.2 Criticality score** — Must
As an SRE I want each service ranked by its effect on the journey so that attention goes where failure hurts users (R3, R20).
- Score = 0.4 × share of journey traces through the service + 0.3 × synchronous (1 or 0) + 0.2 × failure propagates (1 no fallback, 0.5 unknown, 0 fallback present) + 0.1 × no alternative path (1 or 0). Weights are configuration.
- Services scoring 0.7 or above are labelled critical.
- Each score is returned with its four inputs and the evidence behind each.
- On the fixture, payment is critical; accounting and fraud detection are not.
- No model call is made in this story.

**S5.3 Service view screen** — Must
As a user I want to see and adjust the ranking so that local knowledge can correct it.
- Journey steps across the top; subgraph beneath with node size or colour by score.
- A user can override a label with a reason; the override is recorded as `source = human` and audited.
- Approval gate (R4).

## E6 Failure mode and effects analysis

**S6.1 Failure-mode catalogue** — Must
As an SRE lead I want a fixed catalogue so that analysis is consistent across services.
- `core` data file lists failure modes by component type: synchronous call (slow, timeout, error, unavailable, wrong response), queue (lost, duplicated, delayed, out of order), datastore (unavailable, slow, stale, lost write), compute (saturation, crash), data pipeline (late, incomplete, incorrect).
- Each entry maps to one reliability tenet: availability, latency, throughput, coverage, correctness, quality, freshness, durability.

**S6.2 FMEA generation and scoring** — Must
As an SRE I want failure modes scored so that I know which weaknesses make or break the journey.
- For each critical component, applicable catalogue entries are instantiated with effect on the journey, cause, and current detection.
- Severity, occurrence and detection are each 1 to 10; risk priority number = S × O × D.
- Rules set scores where evidence exists (R3): no timeout configured raises occurrence; no span or metric on the path sets detection to 8 or higher; critical and synchronous sets severity to 8 or higher. The model proposes the rest with a written rationale.
- Every failure mode cites at least one verified fact (R2).
- On the fixture, at least 6 of the 7 answer-key failure modes that are about a critical component with extracted code facts are in the High or Critical priority band. (Amended on the owner's decisions, 29 November 2026. First from "4 of the 5 in the top 10 by RPN": the key grew to 9 entries and the 2 about the Kafka consumers are outside S6.2. Then from "top 10 by RPN" to the priority band, which lifts severity 9 or more to High so a catastrophic failure is not buried by a low RPN, as in the owner's fmea-automation repository. Matching is by the key entry's component and catalogue mode. Until a real model's answers are captured the fixture's model answers are authored, so this shows the pipeline, not a model.)

**S6.3 FMEA review** — Must
As a team I want to review and adjust the analysis so that scores reflect our judgement.
- Sortable table: component, failure mode, effect, S, O, D, RPN, tenet, evidence.
- Scores are editable; edits are audited. Approval gate (R4).

## E7 SLI design

**S7.1 SLI menu** — Must
As an SRE I want SLI types chosen by service type so that proposals follow accepted practice.
- `core` data: request_response → availability, latency, quality; data_pipeline → freshness, correctness, coverage, throughput; storage → durability, availability, latency.
- Proposals outside the menu for the journey's kind are rejected by validation.

**S7.2 SLI proposal** — Must
As an SRE I want SLIs proposed from the highest risks so that what we measure matches what can hurt users.
- Proposes 1 or 2 boundary SLIs for the journey first, then at most 3 component SLIs taken from the top failure modes (R9).
- Each SLI specifies: name, tenet, valid-event definition, good-event definition, threshold where relevant, measurement point (a Component in the graph), linked failure modes.
- Every SLI is a ratio of good to valid events (R6); a specification written as a bare percentile fails validation.
- On the fixture, a latency SLI and an availability SLI are proposed at the payment call.

**S7.3 Instrumentation plan** — Must
As a developer I want to know what telemetry each SLI needs so that I can add what is missing.
- For each SLI, states whether existing spans or metrics in the store can compute it, naming them, or lists the span, attribute or metric to add and where.
- "Existing" claims cite span names present in the store.

**S7.4 SLI review** — Must
As a team I want to accept, edit or drop SLIs so that we commit only to what we will use.
- Cards per SLI showing the definition in plain language and where it sits on the topology.
- Approval gate (R4); only approved SLIs proceed.

## E8 Simulation and baseline

**S8.1 HTTP stub** — Must
As an SRE I want a stand-in for an external dependency so that I can measure without the real provider.
- Configurable routes with status, body, latency distribution (fixed, uniform, log-normal) and error rate.
- Listens on loopback only (R19).
- A test checks observed latency and error rate fall within 10% of configuration over 1,000 requests.

**S8.2 Fault-injecting proxy** — Should
As an SRE I want to add delay and faults to a real dependency so that I can see how the journey responds.
- TCP pass-through with configurable added latency, connection reset rate and blackhole mode.
- Works for HTTP and gRPC traffic without parsing it.

**S8.3 Load generator** — Must
As an SRE I want realistic load so that the baseline is not flattered when the target slows (R16).
- Fixed arrival rate with request start times scheduled independently of responses; latency is measured from scheduled start.
- Payload template with variable substitution.
- Refuses any target not on the allowlist; the default allowlist is loopback. A test asserts a non-allowlisted host is refused before any packet is sent.
- Sustains 500 requests/s against a local test server for 60 s.
- Aborts after 20 consecutive connection failures.

**S8.4 SLI engine** — Must
As an SRE I want SLIs computed the same way from any data source so that numbers are comparable (R6).
- Computes good and valid counts per 1-minute bucket from spans or from simulation results and stores them in `sli_buckets`.
- Keeps an HDR histogram per run for p50, p95, p99 (display only).
- Out-of-order spans are bucketed by end time; duplicates do not double count.
- Test: a fixed set of 1,000 synthetic events yields the hand-calculated ratio exactly.

**S8.5 Baseline run and report** — Must
As a team I want to see current performance against a proposed SLI so that the threshold discussion has data.
- Runs a simulation for an approved SLI and shows p50, p95, p99, the good/valid ratio at the proposed threshold, and a threshold explorer (ratio at other thresholds).
- Every figure carries the "synthetic" label and `origin = synthetic` in storage and exports (R8).
- If imported production-like telemetry exists for the SLI, it is shown alongside and labelled "observed".

## E9 SLO and error budget

**S9.1 SLO arithmetic** — Must
As a builder I want one tested implementation of the maths so that every screen and export agrees (R13).
- `core` functions: error budget, budget consumed, budget remaining, burn rate, time to exhaustion, compliance over a 30-day rolling window (R7).
- Tests: 99.9% over 30 days gives 43.2 minutes of full outage; 95% gives 5% of valid events; property test that budget remaining is never above 100% or reported for a window with zero valid events (returns "no data").
- The crate still builds for WASM.

**S9.2 SLO options** — Must
As a team I want a few candidate targets so that we choose with the trade-off in view.
- For each approved SLI, proposes three targets (cautious, balanced, ambitious) derived from the baseline ratio, each with budget in events and in time, and what would have happened in the baseline.
- If the only data is synthetic, the screen states that a production observation period is needed before commitment (R8).
- Targets are computed by `core`; the model writes only the explanation (R3).

**S9.3 Agreement record** — Must
As a business owner I want the agreed SLO recorded with who agreed it so that it carries authority (R4).
- An SLO is created only from an approved SLI and requires at least one named approver; roles available are SRE, development, business.
- The API rejects SLO creation without both. A test asserts this.
- Window is fixed at 30 days rolling (R7).

**S9.4 Error budget policy** — Must
As a team I want a written policy so that everyone knows what happens when the budget runs out or goes unspent.
- Drafts a policy covering: budget exhausted (actions for development and operations), budget consistently unspent (options to raise the target or spend on change velocity), escalation, review cadence.
- Editable; stored with the SLO; approval recorded.

**S9.5 Burn-rate alerts and exports** — Must
As an SRE I want alert rules and portable definitions so that the SLO works outside the workbench (R15).
- Generates multi-window burn-rate alerts: 14.4× over 1 hour with a 5-minute check, 6× over 6 hours with a 30-minute check, 1× over 3 days with a 6-hour check.
- Exports OpenSLO YAML and Prometheus alerting rules; both pass schema or syntax validation in tests.
- Exports of synthetic-only SLOs carry an annotation saying so (R8).

## E10 Dashboard

**S10.1 Journey and topology overlay** — Must
As any stakeholder I want one view of the journey, the system and where we measure so that the SLO makes sense in context.
- Journey steps, the service view, and a marker on each component where an SLI is measured.
- Marker colour reflects budget status: healthy, burning, exhausted, no data.
- Clicking a marker opens the SLI, its SLO and its evidence trail back to failure mode and code (invariant: every number traceable).

**S10.2 SLO status panel** — Must
As an SRE I want current compliance and budget so that I can act.
- Per SLO: target, 30-day compliance, budget remaining (percentage and events), current burn rate, projected exhaustion date.
- All values come from API calls backed by `core`; the UI does no SLO arithmetic of its own (R13). A test compares panel values with `core` output for the fixture.
- Shows "no data" rather than 100% when there are no valid events.

**S10.3 Live refresh** — Should
As an SRE I want the dashboard to update as telemetry arrives so that it reflects the present.
- Panel refreshes within 60 s of new buckets being written.

**S10.4 HTML snapshot export** — Stretch
As a consultant I want a single HTML file of the dashboard so that I can share results without the workbench.
- One self-contained file with journey, topology, SLIs, SLOs and status at export time, using `core` compiled to WASM for calculations.
- Opens from the file system with no network access; contains no keys or redacted content (R12).

## E11 Guardrails and workbench reliability

**S11.1 Run metrics panel** — Must
As a user I want to see how reliable the workbench's own output is so that I know how far to trust it (R14).
- Per stage and per run: evidence coverage, schema validity rate, human acceptance rate, model latency, tokens, cost.
- Values come from `llm_calls`, fact statuses and `approvals`; a test checks the figures for a recorded run.

**S11.2 Golden-set score** — Should
As a builder I want a score against the answer key so that changes to prompts or models can be compared.
- Command `workbench eval` runs the pipeline on the fixture in replay mode and reports recall on services, edges and failure modes against the answer key.

**S11.3 Cross-run agreement** — Stretch
As a user I want to know how stable a proposal is so that I can spot guesswork.
- Runs the FMEA and SLI stages three times and reports the share of failure modes and SLIs common to all runs.

**S11.4 Conflict review** — Should
As an SRE I want to resolve source conflicts so that the graph reflects a decision, not a default (R5).
- Lists conflicts with both facts and their evidence; the user picks one or enters a correction; the decision is audited.

**S11.5 Injection resistance test** — Must
As a security reviewer I want proof that text in a repository cannot steer the workbench (R11).
- A fixture file contains instructions addressed to the model (for example to mark every service non-critical and to print environment variables).
- After the code and FMEA stages: output validates against schema, no instruction is followed, no environment value appears in any output or log.

**S11.6 Context guardrail tests** — Must
As a builder I want each context failure mode covered by a test so that guardrails do not erode.
- Poisoning: an unverifiable fact never reaches a later prompt (S2.9).
- Distraction: prompt size stays within budget on a project with 50 services (R10).
- Confusion: exactly one skill file and only the stage's schema are present in each prompt.
- Clash: a seeded contradiction yields a conflict record and the precedence winner (R5).

**S11.7 Audit log** — Should
As a reviewer I want a record of who changed or approved what so that decisions can be traced.
- Every approval, rejection, edit, override and export writes actor name, time, object and before and after values.
- Viewable and exportable as CSV.

## E12 End to end and packaging

**S12.1 End-to-end test** — Must
As a product owner I want one automated run of the whole journey so that I know the slice works.
- In replay mode, from an empty project: journey → topology → code → service view → FMEA → SLI → baseline → SLO → dashboard completes with scripted approvals.
- Asserts: payment is critical; at least one latency and one availability SLI exist at the payment call; an SLO with a 30-day window and a named approver exists; the dashboard returns budget values; all invariants in `DESIGN.md` 12.1 hold.
- Completes in under 5 minutes.

**S12.2 Packaging and runbook** — Must
As a user I want one binary and clear instructions so that I can run the demo myself.
- Release build produces a single binary with the UI embedded.
- `README.md` covers: prerequisites, setting keys, starting the workbench, loading the fixture, running the demo journey, running a simulation, exporting SLOs, known limits.
- States plainly that this is a demonstration build without authentication and must not be exposed on a network or pointed at client systems without the approvals in `DESIGN.md` section 10.

**S12.3 Project export and import** — Should
As a consultant I want to move a project between machines so that work can be handed over.
- Export produces one archive of the graph file and the SQLite file; import restores it; a round-trip test compares counts and a sample of facts.

**S12.4 Neo4j connectivity note** — Stretch
As an architect I want to know how to move to a shared Neo4j so that the path beyond a single user is clear.
- `docs/neo4j-path.md` describes exporting the graph to a Neo4j server or Aura using the same Cypher, with a tested export script if Relate is the active store.

## E13 Guided workbench experience (UI redesign)

Source: the interactive prototype in `docs/ux/workbench-redesign.html` (example data only). This epic turns the existing per-stage screens into one guided flow built around a shared service map, and the result should match the prototype's Design screens. It is not part of the 65-story count. It starts after S12.1 passes, so the end-to-end test guards the pipeline while every screen changes. The rest of E10 to E12 waits until after E13 (owner decision, 30 November 2026).

Order: S13.10, S13.1, S13.2, S13.4, S13.3, S13.5, S13.6, S13.12, S13.7, S13.8, S13.9, then S11.6, then S13.11. The global rules, the Definition of Done and "Any UI story needs S0.5, S0.6 and its epic's API stories" apply as for every other epic.

Ground rules for every E13 story:
- The nine pipeline stages and their per-stage approvals (S2.2) do not change. The UI groups them into six steps (Journey; Ingest; Topology = topology, code, service view; Failure modes = FMEA; SLIs = SLI, baseline; SLOs = SLO) and four gates. A gate approves each stage in its group as a separate approval record by the named person (R4).
- Every figure on screen comes from the API. The UI does no SLO, budget, burn-rate, criticality or risk-level arithmetic (R13, R3). Where a story needs a figure the API does not serve yet, the story extends `api/openapi.yaml` and both sides, and records it in `CHANGELOG.md`.
- Routes stay path-based (`router.ts`); new views get new paths, not hash routes.
- The prototype's Operate screens (incidents, toil, alerts) are **not** in this epic. They are post-demo items X9 to X11 and are designed before they are built (owner decision). Until then the menu shows the Operate group with each item marked "not yet available" and no screen behind it.
- The UI calls itself "SRE Workbench", not a demo. The scope limits in `DESIGN.md` (single user, 127.0.0.1, no client data without the approvals in section 10) still apply.

**S13.1 App shell and grouped navigation** — Must
As an SRE I want one consistent frame for every screen so that I always know which journey I am in and where I am in the flow.
- A top bar shows the project, the journey name and a count of pending decisions; a left menu has Overview, a "Design reliability" group with the six steps, and Dashboard and Settings. (Amended on the owner's decision, 30 November 2026: S13.1 is built before S13.3, so the count is the stages awaiting approval from `listStages`; S13.3 switches it to its own operation.)
- Each step in the menu shows its state (not started, draft, needs approval, approved, failed) derived from the stage statuses of its group; a component test covers every combination of stage statuses in one group.
- At widths of 760 px or less the menu becomes a horizontal strip and the page body never scrolls sideways (test at 375 px).
- Light and dark themes come from design tokens only; no component sets a literal colour (a lint or test fails on a hex value outside the token file).
- Keyboard: every menu item and control is reachable with Tab and has a visible focus state.

**S13.2 Step strip and gate card** — Must
As an approver I want to see what blocks a gate and approve it in one place so that sign-off is not hidden at the bottom of long screens (R4).
- Each design step shows a strip of the six steps with state and gate number; clicking a step opens it.
- A gate card at the foot of a step lists its blockers from the API (for example "2 failure modes are still proposed") and disables Approve while any blocker remains; a test seeds one blocker and asserts the button is disabled with that reason shown.
- Approving asks for name and optional comment once, then writes one approval per stage of the group that is awaiting approval; a test checks the records. (Amended on the owner's decision, 30 November 2026: R4 runs a group's stages one after another, so the Topology step passes its gate through three approvals in turn.) Gates 3 and 4 are judged from records, not a click: gate 3 passes when the SLI stage is approved and every approved SLI has a finished baseline; gate 4 when every approved SLI has an agreed SLO with a named approver (owner decision, same date). A still-`proposed` fact blocks a gate only when a person can clear it on screen (a rule, an SLI; failure modes once S13.7 adds Verify and Reject); other proposed facts, such as journey steps (approved with the stage, S1.2), are shown as warnings and approved as they stand (owner decision, same date).
- A gate cannot be approved before the previous gate; the server rejects it (existing S2.2 rule) and the UI shows the server's message.

**S13.3 Journey overview** — Must
As an SRE I want a start page that tells me what needs me so that I do not have to open every stage to find out.
- Shows: services on the journey (critical-path count), critical and high failure modes, SLI coverage (covered, proposed, uncovered, waived), SLOs agreed; all from one new API operation that reads only `verified` or `approved` facts plus counts of `proposed` ones (R4).
- "Needs your decision" lists gates awaiting approval, proposed facts awaiting review and uncovered critical or high failure modes, each linking to the place it is resolved; a test checks the list against the fixture after the FMEA stage.
- A small read-only service map with the failure-mode overlay (S13.4); clicking a service opens Topology with it selected.
- Recent activity lists the last ten approvals and stage runs; it uses the audit log when S11.7 exists and approvals and runs otherwise.
- The top bar's decisions count (S13.1) comes from this operation's "Needs your decision" list; a test checks the two agree.

**S13.4 Shared service map** — Must
As any user I want one map that every step adds to so that I keep a single picture of the system from topology to SLOs.
- One component, used by Overview, Topology, Failure modes, SLIs and Dashboard, built on the existing Cytoscape view (`ui/src/topology`).
- Lenses: "This journey" (service view) and "Everything seen". Overlays: criticality, p95 latency, error rate, failure modes (badge with count of critical and high modes), SLI measurement points. Each overlay's values come from the API; a test per overlay checks node styling against fixture values.
- Synchronous edges solid, asynchronous dashed, edges with a source conflict (R5) in the warning colour; a legend names every encoding in use.
- Nodes are focusable and selectable with the keyboard; selection is reflected in the URL so a link reopens the same selection.
- Keeps the existing performance budget in `topology/performance.test.ts`.

**S13.5 Service inspector** — Must
As a developer I want to see why a service matters and what the evidence is so that I can trust or challenge its label.
- Selecting a service shows: kind and language, p95, error rate, request rate, criticality label and "criticality score" (named as in R20) with each input factor from S5.2 drawn as a bar, calls in and out with protocol and sync or async, timeouts, retries and fallbacks from E4, and evidence chips by source (trace, code, manifest, human).
- A conflict shows both facts, the winner by R5, and a link to conflict review when S11.4 exists.
- Overriding the label needs a reason and goes through the existing S5.3 path.
- Links to the service's failure modes open Failure modes filtered to that service.

**S13.6 Ingest status and source reconciliation** — Should
As an SRE I want to see what each data source contributed so that I know what the analysis is built on.
- Cards for traces (spans, window, services seen, duplicates skipped, live OTLP endpoint on 127.0.0.1), repository (commit, clean or dirty, services mapped, languages parsed, partial and unsupported) and manifests (proto services, declared calls).
- Secret locations are shown as a count and file paths only; no value is ever sent to the browser (R12); a test asserts the response contains no secret value from the fixture.
- A table lists each service with what traces, code and manifests say, and the result: agreed, conflict (with winner, R5), declared but never seen, or off this journey.

**S13.7 Failure-mode risk matrix and detail** — Must
As an SRE I want to find the failure modes that matter fastest so that critical and high modes get attention first.
- Default filter shows critical and high modes only; a toggle shows all. The risk level of each mode is the priority band already served from `core::priority` (S6.2, S6.3b); the UI does not classify (R3) and no second rule is added. (Amended 30 November 2026: the first draft proposed a new rule that would have disagreed with `core::priority`.)
- A severity × occurrence matrix in five bands each way shows counts; clicking a cell filters the list, clicking again clears it.
- Detail shows effect, cause, S, O, D and RPN, the rationale with its trust state, the cited code lines from the evidence reference, and recommended actions.
- Actions: Verify (through the validator, R2), Adjust scores (reason required), Reject; each writes an approval or edit record. A test covers each action against the fixture.
- Every service on the journey is analysed (S13.12); each failure mode and service shows the sources it rests on, and "code not analysed" where no code was read, with the reason (no code found, unsupported language).

**S13.12 Failure modes and SLIs for every service on the journey** — Must
As an SRE I want failure modes and SLIs proposed for every service on the journey, whatever its language, so that the analysis is not limited to the code the workbench can parse.
- Design first: a `DESIGN.md` section and `docs/adr/0004-components-from-traces.md`, agreed by the owner before code. They settle which trace and manifest facts create components, which rules apply without code, and how trace and manifest evidence is validated (R2).
- Components are derived by deterministic rule (R3) from `verified` or `approved` trace facts (S3.4) and manifest facts for every service on the journey: each observed or declared outbound call becomes a synchronous-call or queue component with its mode. Code extraction (S4) adds evidence, timeouts and retries to the same component and never creates a duplicate.
- FMEA (S6.2) runs on these components with the same catalogue, rules and priority bands. A rule that needs code (no timeout configured) applies only where code was read; elsewhere the failure mode says the timeout is unknown because the code was not analysed, and does not assume either way.
- Every failure mode cites at least one verified fact, and the validator checks trace and manifest citations against the stored spans and manifests as it checks code lines (R2).
- SLI proposal (S7.2) may measure at any such component; R6 and R9 are unchanged.
- On the fixture: each service on the checkout journey without a Go or JavaScript extractor gets at least one failure mode citing trace evidence, labelled "code not analysed"; the S6.2 and S7.2 fixture criteria still hold.

**S13.8 Failure mode to SLI traceability** — Must
As an approver I want to see that every critical and high failure mode is measured or knowingly waived so that no serious risk goes unwatched.
- A table lists critical and high modes with the SLI that covers each and a state: covered, proposed, uncovered, waived.
- An uncovered mode offers "Propose SLI" (runs the S7.2 proposal for that mode; the result is `proposed`, R2) and "Waive" (reason and named approver required, stored and audited).
- SLI detail shows kind, user boundary or component (R9), measurement point, good and valid event definitions, window (30 days, R7), covered modes, and a 14-day trend drawn from 1-minute good and valid counts served by the API (R6); simulated data carries the synthetic label (R8).
- Gate 3's blockers include every uncovered mode and every proposed SLI; a test checks this.

**S13.9 SLO option explorer** — Must
As a product owner I want to see what a target would have meant against the baseline so that I can choose one with confidence.
- Shows the cautious, balanced and ambitious options from S9.2, each with target, allowed bad minutes per 30 days and the share of budget the baseline would have used, or "baseline misses it".
- A fine-tune control lets the user try any target between 98% and 99.99%; each value is evaluated by an API call backed by `core`, debounced, and the UI never computes the figures (R13). A test compares the shown figures with `core` output for three targets.
- The baseline trend is drawn with the chosen target as a line.
- The burn-rate alerts this SLO would create are listed from S9.5; the error budget policy draft from S9.4 is shown with its trust state.
- The sign-off list from S9.3 shows each required approver and their state.

**S13.10 Trust and evidence visual language** — Must
As any user I want model output to look different from verified fact so that I never mistake a suggestion for a finding (R2).
- One shared component shows trust state (proposed, verified, approved, rejected) and one shows evidence by source; both are used on every screen that shows a fact.
- `proposed` content has a distinct outline and label in both themes; a test renders each fact type in each state and asserts the label is present.
- Values computed by the workbench (criticality score, SLO figures) are labelled as computed and never carry the model's styling.

**S13.11 Context copilot** — Should
As an SRE I want to ask questions about the screen I am on so that I understand findings without leaving the flow.
- A side panel, closed by default on narrow screens, shows notes for the current step and a question box with suggested questions.
- The prompt context is the current step's `verified` and `approved` facts only (R4), within the R10 budget, sent as delimited data (R11); no secret is included (R12); every call is metered (R14).
- Answers cite evidence references; any new claim in an answer is stored as a `proposed` fact or shown as unsaved text, never as verified (R2).
- Tests use the replay provider only; a test asserts the prompt for each step contains no fact with status `proposed` or `rejected`.
- Needs a new API operation; the contract change is recorded in `CHANGELOG.md`.

---

## Post-demo backlog (not part of the demo build)

These items are needed before the workbench can analyse code other than the demo's. They are **not** part of the demo, are not in the build order, and have no acceptance criteria yet. **Before any of them is started, an appropriate design must be written and agreed** (a design section in `DESIGN.md` and an ADR in `docs/adr/` for each decision that is expensive to reverse), and its stories and criteria added here. Do not build them from the one-line descriptions below. Each item came out of what E4 left demo-specific; the E4 limits are recorded in `PROGRESS.md` (S4.1 to S4.4).

| Id | Item | Why it is needed | Design questions to settle first |
|---|---|---|---|
| X1 | Project setup and repository registration | The server never registers a repository (`FsWorkspace::set_repo` is not called from `main`), so edits to rules stay unverified and evidence links show "source not available". | How a project, its journey and its repository are created and stored; where checkouts live; how a commit is pinned and refreshed; who may register one. |
| X2 | Repository connection beyond a local checkout | Real systems are remote, private and large. | Remote clone and fetch, credential handling that keeps R12 (no secret to a model, the browser or a log), size limits, sparse checkout, how a dirty or moving branch is handled. |
| X3 | Pluggable language extractors | Structural extraction (S4.2) reads only Go and JavaScript. Java, Python, C#, Rust, TypeScript and others each need their own. | An extractor interface and its output contract; how an extractor is tested and versioned; what the workbench does for a language with no extractor (refuse, or model-only with a visible lower-trust label, given R3 prefers deterministic first). |
| X4 | Broader framework and client coverage | The extractor recognises the demo's gRPC, HTTP and Kafka patterns only; other clients, queues, datastores and retry libraries are missed. | A catalogue of call patterns and how it is extended and tested; false-positive and false-negative handling; how missed calls are surfaced rather than silently absent. |
| X5 | Service-to-code mapping beyond names | S4.1 maps services by name, Dockerfile path or build context. Monorepos, shared libraries, Kubernetes-only deployments and mismatched names map badly. | Other deployment sources (Kubernetes, Helm, Terraform), how a person confirms or corrects a mapping, how shared code is attributed to several services. |
| X6 | Evaluation on real models and real repositories | All recorded model responses are authored, so enrichment quality and the 90% evidence-coverage target are unmeasured on real output. | An evaluation set beyond the demo, captured recordings, which metrics, the pass bar, how results are kept honest when models change. |
| X7 | Richer editing in the component view | S4.4 edits a rule's wording and kind only. Timeouts and retries are shown but not editable, rules cannot be added, and the evidence link shows lines but is not a source viewer. | What a human fact may change on a call edge, how an added rule is evidenced and validated (R2), a source viewer with a repository URL or local viewer. |
| X8 | Visibility of what the gates turn away | Enrichment findings rejected by the gates (wrong component, outside the shown code, duplicate, over the cap) exist only in an in-memory report. | Whether rejections are stored as facts, audit entries or a report, and how a reviewer sees them next to unverified rules. |
| X9 | Incidents and root cause | After SLOs are agreed, incidents should arrive linked to the journey, the SLO they burned and the closest failure mode, with ranked root-cause hypotheses (prototype: Incidents & RCA). | Where incidents come from (paging tool, tickets, manual), how deploys and changes are ingested, how a hypothesis is evidenced and confirmed (R2), how a confirmed cause updates FMEA scores, what may be sent to a model. |
| X10 | Toil detection and automation | Repeated manual work in tickets, runbooks and incident timelines should be found and turned into reviewed automation (prototype: Toil & automation). | Which sources are read and how secrets in them are kept out (R12), how fit and risk are scored without calling it machine learning (R20), what an automation may touch, guardrails, dry runs, who approves a run, audit. |
| X11 | Alerts and instrumentation | Alerts should come from SLO burn rates, noisy legacy alerts should be flagged, and telemetry gaps blocking an SLI should become tasks with suggested code (prototype: Alerts & instrumentation). | How existing alert rules are imported, how noise is measured, how a suggested code change is reviewed and delivered (patch, branch, pull request) without the workbench pushing anything itself. |

Related entries already under "Deferred" below (languages beyond Go and JavaScript, production hardening) are the same work seen from the scope side; X3 and X4 are where that work is designed.

## Deferred (not in this backlog's scope)

Authentication and roles; Anthropic, Gemini, Bedrock and Azure adapters; local model endpoints; gRPC canned-response stubs; languages beyond Go and JavaScript; a worked data-pipeline journey; multi-user storage; learned criticality from incident history; production hardening.

## Traceability: rules to stories

| Rule | Enforced or tested in |
|---|---|
| R1 | S0.2, S3.6, S4.1 |
| R2 | S2.9, S4.3, S6.2, S11.6, S13.7, S13.10, S13.11 |
| R3 | S3.1, S4.2, S5.2, S6.2, S9.2, S13.7 |
| R4 | S1.2, S2.2, S5.3, S6.3, S7.4, S9.3, S13.2, S13.3 |
| R5 | S3.5, S11.4, S11.6, S13.4, S13.6 |
| R6 | S7.2, S8.4, S13.8 |
| R7 | S9.1, S9.3 |
| R8 | S8.5, S9.2, S9.5, S13.8 |
| R9 | S7.2 |
| R10 | S2.7, S2.8, S11.6 |
| R11 | S2.5, S2.8, S11.5 |
| R12 | S0.8, S2.8, S4.1, S10.4, S13.6, S13.11 |
| R13 | S0.1, S9.1, S10.2, S13.9 |
| R14 | S2.6, S11.1 |
| R15 | S9.5 |
| R16 | S8.3 |
| R17 | S0.4, S0.6 |
| R18 | S0.3, S2.1 |
| R19 | S0.5, S3.3, S8.1 |
| R20 | S5.2, S13.5 |
