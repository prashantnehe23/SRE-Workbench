# SRE Workbench: Design, Trade-offs and One-Day Build Plan

Draft for internal review, 28 November 2026. AI-assisted; review and validate before sharing outside the team.

Convention: **[F]** marks a sourced fact (see Sources). Everything else is analysis or recommendation.

## 1. Executive summary

- **The concept holds.** Journey → topology → service view → FMEA → SLI → measured baseline → SLO and error budget → dashboard is a sound, defensible pipeline and matches the process on your slide.
- **Three of your inputs need changing**, not just implementing:
  1. *"Robust ML model" for service selection*: replace with a transparent criticality score computed on the graph. There is no labelled data to train on, and an explainable score is easier to defend to a client.
  2. *Perplexity as a reliability measure*: replace with evidence coverage, cross-run agreement and human acceptance rate. Perplexity cannot be computed for every provider you listed and does not measure correctness.
  3. *OpenTelemetry only at the dashboard stage*: bring it forward. Traces are the most reliable source of the real topology and should feed the graph from the start.
- **Architecture:** one local Rust binary (axum + tokio) that serves a web UI and does ingestion, graph, analysis, simulation, telemetry intake and LLM calls. "Ship as HTML" is met in two ways: the UI is served by the binary, and the workbench exports a self-contained HTML snapshot of the journey, topology and SLO state.
- **Graph store (revised):** Relate by Neo4j, embedded, behind a `GraphStore` trait, confirmed by a one-hour spike with a SQLite + petgraph fallback. Relate is an Apache 2.0, Rust, in-process graph database with Cypher, single-file persistence and a WASM build, released 11 November 2026 [F]. It fits the design well but is under three weeks old, hence the spike. SQLite remains the store for telemetry, runs and approvals.
- **Agents:** a fixed, staged pipeline with typed outputs and a human approval gate per stage, not free-roaming agents. Each stage loads a small SRE skill file.
- **One day is enough for** a working end-to-end slice on the OpenTelemetry demo's checkout-and-payment journey. It is **not** enough for a tool a client can point at arbitrary code; section 9 lists what separates the two.

## 2. Validation of your inputs

| # | Your input | Verdict | Change or addition |
|---|---|---|---|
| 1 | Journey drives a topology stored as a graph | Valid | Build topology from three reconciled sources: declared (compose, Kubernetes, proto, OpenAPI), static (code), observed (traces). Keep disagreements visible. |
| 2 | Code analysis mapped to components | Valid, scope it | The demo app spans about a dozen languages [F]. Use tree-sitter for structure (endpoints, outbound calls, timeouts, retries) and an LLM for business rules. Every extracted fact must cite file and line. |
| 3 | Enriched service view | Valid | This is a projection of the graph: the subgraph a journey actually traverses. No separate store. |
| 4 | FMEA to find weak points | Valid, constrain it | FMEA per sub-component invites SLI sprawl. Set SLOs at the journey boundary first; use FMEA to choose a small number of component SLIs where risk is highest. |
| 5 | Propose SLI and simulate a payload | Valid, relabel | A stubbed run gives a *synthetic baseline*. It validates the instrumentation and threshold; it must not be used alone to set a production SLO. Express SLIs as good events / valid events ("proportion of requests under 10 ms"), not as a bare percentile, so error-budget arithmetic works. |
| 6 | SLO and error budget agreed by SRE, dev, business | Valid | The workbench proposes; people decide. Record who approved what. Add the error budget policy and burn-rate alerts as outputs. |
| 7 | Dashboard with topology overlay | Valid | Also export SLOs as code (OpenSLO YAML, Prometheus burn-rate rules) so the result outlives the workbench. |
| 8 | Agents with skills grounded in Google SRE practice | Valid, simplify | Staged pipeline, one skill file per stage. Write the skills as your own summaries with references rather than copying book text; confirm reuse terms of the Google SRE books with Legal. |
| 9 | ML model to select the service | **Change** | Deterministic criticality score (section 5). Revisit learning once incident history exists. |
| 10 | Guardrails against context poisoning, distraction, confusion, clash | Valid | Concrete mechanisms in section 6. |
| 11 | Perplexity, performance, cost | **Change perplexity** | Anthropic's API returns no token log-probabilities; OpenAI does on Chat Completions; Gemini does through Vertex AI [F]. Use the measures in section 7. |
| 12 | AWS, Azure, local; OpenAI, Anthropic, Gemini, Mistral | Valid, sequence it | Four wire protocols cover everything. Build two on day one (section 8). |

Gaps not in your list that the design adds: human approval gates, data-journey support in the taxonomy, secret redaction before any LLM call, a golden test fixture, and SLO-as-code export.

## 3. Principles

1. **Evidence or it does not exist.** Every node, edge and rule carries a source, a confidence and a pointer to evidence. Unsupported LLM claims are stored as "proposed", never as fact.
2. **Deterministic first, LLM second.** Parsers, graph algorithms and arithmetic do what they can; the LLM handles interpretation and wording.
3. **Measure at the user boundary first.** Few journey-level SLOs, then component SLIs only where FMEA justifies them.
4. **People decide targets.** The tool proposes SLIs, baselines and options; SLOs and budget policy are approved by named people.
5. **Observed beats declared.** Where trace data and documents disagree, trace data wins and the conflict is shown.
6. **Portable core.** SLO maths and schema types live in a crate with no I/O so it compiles to WASM for the HTML snapshot and any future browser-only mode.
7. **Outputs are standard artefacts.** OpenSLO, Prometheus rules, OTLP in; nothing proprietary required to keep using the results.

## 4. Architecture

```mermaid
flowchart LR
  subgraph Inputs
    J[Journey description]
    A[Manifests, proto, OpenAPI]
    C[Source code]
    T[OTLP traces and metrics]
  end
  subgraph Workbench["Rust binary (localhost)"]
    I[Ingest and parsers]
    G[(Context graph: Relate, behind GraphStore)]
    P[Staged pipeline: topology, code, service view, FMEA, SLI, SLO]
    L[LLM gateway: provider trait, cost and latency meter]
    S[Simulator: stub + open-loop load]
    M[Telemetry store and SLI engine]
    API[HTTP API + static UI]
  end
  J --> I
  A --> I
  C --> I
  T --> M
  T --> I
  I --> G
  G <--> P
  P <--> L
  P --> S
  S --> M
  M --> G
  G --> API
  M --> API
  API --> UI[Web UI and HTML snapshot]
```

**Pipeline stages.** Each stage reads a scoped slice of the graph, writes typed results, and stops for approval.

| Stage | Input | Output | Method |
|---|---|---|---|
| 1 Journey | Free text or form | Journey and ordered steps | LLM to structure, human confirms |
| 2 Topology | Manifests, proto, traces | Services and CALLS edges with protocol, sync or async | Parsers and trace aggregation |
| 3 Code | Repository | Components, timeouts, retries, fallbacks, business rules | tree-sitter, then LLM with citation check |
| 4 Service view | Graph + journey | Journey subgraph with criticality per node | Graph algorithm |
| 5 FMEA | Service view | Failure modes scored severity, occurrence, detection | LLM against a failure-mode catalogue, scored by rules where evidence exists |
| 6 SLI | Top failure modes | SLI specification, measurement point, instrumentation needed | Skill-driven; menu by service type |
| 7 Baseline | SLI spec | Measured distribution from simulation or imported telemetry | Simulator and SLI engine |
| 8 SLO | Baseline + business input | SLO options, error budget, burn-rate alerts, policy draft | Arithmetic plus LLM wording |
| 9 Dashboard | Everything | Journey, topology overlay, SLO status | UI |

**SLI menu by service type** (the taxonomy that lets data journeys work later; maps to the tenets on your slide):

| Type | Primary SLIs |
|---|---|
| Request/response (API, payments) | Availability, latency, quality |
| Data pipeline | Freshness, correctness, coverage, throughput |
| Storage | Durability, plus availability and latency of access |

**Graph model.** Nodes: Journey, Step, Service, Component, ExternalDependency, FailureMode, SLI, SLO, Evidence. Edges: TRAVERSES, CALLS (protocol, sync, timeout, retries), HAS, AFFECTS, MEASURED_AT, DETECTS, TARGETS, SUPPORTED_BY. Every fact has `source` (trace, code, manifest, doc, llm, human), `confidence`, `commit`, `stage`, `status` (proposed, verified, approved, rejected).

## 5. Service selection without a trained model

Criticality of a service to a journey is computed, shown and adjustable:

- share of the journey's traces that pass through it;
- whether the call is synchronous (blocks the user) or asynchronous;
- whether failure propagates, read from code: is there a fallback, retry or default;
- position: single path or one of several alternatives.

Example on the demo: checkout calls payment synchronously over gRPC, so payment is on the critical path; checkout publishes to a queue consumed by accounting and fraud detection, so those are not [F]. A score a client can inspect is worth more at this stage than a model nobody can explain. Opinion: call it "criticality scoring" in the product and avoid the ML claim until there is data behind it.

## 6. Context guardrails

| Failure mode | Mechanism |
|---|---|
| Poisoning (a wrong fact enters and spreads) | The LLM never writes to the graph directly. It proposes facts; a validator checks the cited file and line actually contain the cited symbol or value. Unverified facts stay "proposed" and are excluded from downstream prompts by default. |
| Distraction (too much context) | Each stage receives only the journey subgraph, to a fixed token budget, as compact structured records rather than raw files. |
| Confusion (irrelevant tools or instructions) | One skill file and a minimal tool set per stage. No shared mega-prompt. |
| Clash (sources disagree) | Fixed precedence: trace > code > manifest > document > LLM inference. Conflicts are stored as explicit records and surfaced for a person to resolve, not merged silently. |
| Injection (instructions hidden in code or docs) | Repository and document content is passed as quoted data. Stage outputs must match a JSON Schema, which limits what injected text can cause. |
| Leakage | Secret scanning and redaction at ingest, before anything reaches a model. |

## 7. Reliability measures for the workbench itself

Shown per stage and per run:

- **Evidence coverage:** share of proposed facts with a verified citation.
- **Cross-run agreement:** run a stage three times; report overlap of failure modes and SLIs proposed.
- **Schema validity rate:** share of model outputs that parse first time.
- **Human acceptance rate:** share of proposals approved without edit.
- **Latency, tokens and cost** per stage and per journey.
- **Golden-set score:** results on the demo app against an answer key you write once.
- Optional: token-probability confidence where the provider exposes it. Not a headline metric.

## 8. Technology decisions

| Decision | Recommendation | Alternatives | Trade-off |
|---|---|---|---|
| Runtime | Single Rust binary: axum, tokio, embedded static assets | Pure browser WASM; hosted service | Loses zero-install page; gains OTLP intake, load generation, safe key handling |
| UI | TypeScript + React, Cytoscape.js for topology, a standard chart library | Rust UI in WASM (Leptos, Dioxus) | Graph and chart libraries are JavaScript either way; a Rust UI adds interop work with no user benefit on day one |
| Rust in the browser | `core` crate (types, SLO and burn-rate maths) compiled to WASM for the exported HTML snapshot | None | Keeps one source of truth for calculations |
| Graph store | Relate by Neo4j embedded, behind `GraphStore`; fallback SQLite + petgraph | Neo4j server over Bolt; Grafeo; a Kuzu fork | Relate runs in-process as a Rust library, persists to a single file with transactional writes, speaks Cypher and GQL, and existing Neo4j drivers and tools can connect over Bolt [F]. Neo4j server works too (community Rust driver `neo4rs` [F]) but needs a separate JVM process, which breaks the single-binary goal; keep it as the shared, multi-user target later, with the same Cypher. Risk: Relate is new, and its Rust API was not verified for this document, so story S0.3 is a timeboxed spike with pass criteria. Kuzu was archived in October 2025 [F]. |
| Telemetry store | Same SQLite file, with hdrhistogram for latency | DuckDB; Prometheus | One store to operate; move to a columnar store when volumes require |
| Telemetry intake | OTLP/HTTP receiver on port 4318 plus file import | OTLP/gRPC as well | HTTP is the least code; gRPC can follow |
| Code analysis | tree-sitter grammars per language, parsers for proto, compose, OpenAPI | Language servers; SCIP indexes | Shallower than a compiler, but uniform across a polyglot codebase |
| Pipeline | Plain Rust state machine, serde + JSON Schema per stage, results persisted | Agent framework | Resumable, testable, auditable; less "autonomous" |
| LLM gateway | Own `Provider` trait over reqwest | Multi-provider crates | Several unified Rust crates exist but are at early versions [F]; four small adapters are less risk than a young dependency |
| Provider order | Day one: OpenAI and Mistral, one chat-completions adapter with two profiles (the same adapter later serves Azure OpenAI and local servers such as Ollama or vLLM). Next: Anthropic Messages, Bedrock Converse (needs SigV4), Gemini native | All at once | One adapter reaches both chosen providers |
| Load generation | Own open-loop generator (tokio, fixed arrival rate) | goose crate; k6 | Open-loop avoids understating tail latency when the target slows down |
| Stub | axum HTTP stub and a fault-injecting pass-through proxy (added latency, errors, drops) | Generated gRPC stub from proto | Proxy works for any protocol on day one; canned gRPC responses can follow |
| SLO output | OpenSLO YAML, Prometheus multi-window burn-rate rules | Proprietary format | Portable |

**SLO arithmetic the tool implements.** Error budget = 1 − SLO. A 99.9% target over 30 days allows 43.2 minutes of full outage. Burn rate = observed error rate ÷ budget rate. Default alerts follow the Google SRE Workbook pattern: 14.4× over 1 hour, 6× over 6 hours, 1× over 3 days, each paired with a short confirmation window.

**Key trade-offs you are accepting**

- Local binary over pure HTML: more capable, but each user runs a process.
- Staged pipeline over autonomous agents: predictable and auditable, less impressive in a demo.
- Scored criticality over ML: explainable now, less adaptive later.
- Synthetic baseline over production data: fast to show, weak as a basis for a real SLO.
- A three-week-old graph database over a boring store: Cypher and a Neo4j upgrade path, at the price of a spike and a fallback to maintain.

## 9. One-day build with Claude

**Approach.** Put this document in the repository as `DESIGN.md`. Fix the API contract and graph schema first, then build stage by stage, each with an acceptance test against a recorded fixture of the demo app (repository checkout plus an exported trace file), so every stage can be tested without the full demo running.

| Block | Hours | Deliverable | Acceptance |
|---|---|---|---|
| 0 | 0:00–0:45 | Cargo workspace (`core`, `graph`, `ingest`, `analysis`, `pipeline`, `llm`, `sim`, `telemetry`, `server`), migrations, API contract, UI shell | Binary starts, UI loads |
| 1 | 0:45–2:00 | Journey form; compose and proto parsers; OTLP import; topology view | Demo topology renders with checkout → payment edge |
| 2 | 2:00–3:30 | tree-sitter extraction for Go and JavaScript; LLM enrichment; citation validator | Timeouts and error paths in checkout and payment appear with file and line |
| 3 | 3:30–4:30 | Service view and criticality score | Payment ranked critical, accounting not |
| 4 | 4:30–5:45 | FMEA and SLI proposal | Ranked failure modes; at least one latency and one availability SLI with measurement point |
| 5 | 5:45–7:15 | Stub or proxy, load generator, baseline | Latency distribution and good/valid ratio stored |
| 6 | 7:15–8:15 | SLO options, error budget, burn rate, OpenSLO export | Numbers match hand calculation |
| 7 | 8:15–9:15 | Dashboard with topology overlay | SLI location and budget status visible on the graph |
| 8 | 9:15–10:00 | Run-metrics panel, end-to-end run, HTML snapshot | One journey completes from blank state |

**Cut in this order if time runs short:** HTML snapshot, cross-run agreement, OTLP live receiver (keep file import), Kafka path analysis.

**Not in the day, needed before a client uses it on their own system:** authentication and roles, more languages, Bedrock and Gemini adapters, gRPC stubs, multi-user storage, hardening, and an evaluation on a second codebase.

## 10. Risks and points to take to internal experts

- **Client code and telemetry.** Payment journeys can carry cardholder and personal data in payloads and traces. Before pointing the workbench at any client system, involve the Data Privacy Officer and Security (PCI-DSS and GDPR are in scope) and confirm which model endpoints the client permits. This document is not legal or regulatory advice.
- **Licensing.** Confirm with Legal the reuse terms of the Google SRE books and of any graph database chosen later.
- **Overclaiming.** Present baselines as synthetic and criticality as a score, not as machine learning.

## 11. Decisions confirmed

| Decision | Outcome |
|---|---|
| Overall approach | As recommended in this document |
| Graph store | Relate by Neo4j embedded, spike first, SQLite + petgraph fallback |
| LLM providers, day one | OpenAI and Mistral |
| SLO window | 30-day rolling |
| UI | TypeScript, with Rust `core` compiled to WASM for calculations |

**Latency: percentile or ratio?** Both, and they are the same measurement read two ways. "p95 under 10 ms" and "at least 95% of requests complete in under 10 ms" describe the same point on the latency distribution. The workbench shows p50, p95 and p99 so people can see the distribution and choose a threshold. It stores the SLI as a ratio (requests under the threshold ÷ valid requests) for three reasons: an error budget is a count of bad events, which a ratio gives directly (a 95% target leaves 5% of requests as budget); percentiles cannot be averaged or summed across instances or time buckets, whereas good and valid counts can; and burn-rate alerts need an event ratio.

## 12. Design record

### 12.1 Invariants

The build must preserve every one of these; each has a test in the backlog.

1. No fact has status `verified` without evidence that the validator has checked.
2. No downstream stage reads a fact that is `proposed` or `rejected`.
3. No SLO exists without an approved SLI and at least one named approver.
4. All budget, burn-rate and compliance numbers come from the `core` crate; the UI never recomputes them in its own code.
5. No secret (API key, credential found in source) reaches a model, the browser or a log.
6. The load generator sends traffic only to allowlisted targets.
7. Every number on the dashboard can be traced to stored events.
8. Re-running a stage does not duplicate facts.
9. Each piece of data has one home: graph facts in the graph store; telemetry, runs, approvals, conflicts and LLM call records in SQLite; nothing of record in the browser.

### 12.2 Targets and constraints (proposed defaults, adjust as needed)

| Attribute | Target |
|---|---|
| Scale | Up to 50 services, 5,000 graph nodes, 1 million spans, 500k lines of code per project |
| Topology render | Under 2 s for 200 nodes |
| Non-LLM stage processing on the fixture | Under 30 s per stage |
| Load generation | Up to 500 requests/s from a laptop, open-loop |
| LLM call | 120 s timeout, 2 retries with exponential backoff |
| Cost | Default cap of USD 5 per journey run, hard stop, configurable |
| SLO arithmetic | Matches hand calculation to 4 decimal places |
| Network | Server binds to 127.0.0.1 only |

Ranked quality attributes: 1 correctness and traceability, 2 explainability, 3 time to first result, 4 cost, 5 raw performance.

Constraints: one-day build; single user, no authentication (demo stage); open-source fixture only; Rust back end, TypeScript UI.

### 12.3 Failure behaviour

| Event | Behaviour |
|---|---|
| LLM provider slow or down | Timeout, 2 retries, then stage marked `failed` with reason; resumable from the same stage |
| Model returns invalid output | One repair attempt with the validation error; then fail the stage |
| Cost cap reached | Stage halts before the next call; user can raise the cap and resume |
| Duplicate or out-of-order spans | De-duplicate on trace id + span id; bucket by span end time |
| File import fails part-way | One transaction per file; nothing partial is kept |
| Crash mid-stage | Stage output is written in one transaction; on restart the stage shows `failed` or its last complete state |
| Simulation target unreachable | Requests count as errors; run aborts after 20 consecutive connection failures |
| Graph store spike fails | Use the SQLite + petgraph implementation of `GraphStore` |
| Two sources disagree | Precedence rule applies, a conflict record is written, the losing fact is kept and marked |

### 12.4 Operation, rollout and rollback

- Runs as one local process with two files per project (graph file, SQLite file). Project export is a zip of both.
- Schema migrations are versioned; the binary copies both files to a backup before migrating. Rollback is the previous binary plus the backup.
- Observability of the workbench: structured logs, the LLM call table, and the run-metrics panel.
- Cost driver is LLM tokens in the code and FMEA stages; the context budget and cost cap bound it.
- Owner at demo stage: the build team. No on-call.

### 12.5 Decisions that are expensive to reverse

| Decision | Why it is expensive | Mitigation |
|---|---|---|
| Fact envelope and graph schema | Every stage and the UI depend on it | Fixed in story S0.2 before any other work |
| HTTP API contract | Back end and UI built in parallel against it | Fixed in S0.5; changes need both tracks to agree |
| SLI as good/valid ratio in 1-minute buckets | All SLO maths and exports assume it | Decided; percentiles are display only |
| Graph store | Queries are written against it | `GraphStore` trait plus a conformance test suite both implementations pass |

Cheap to reverse and deferred: chart library, UI layout, criticality weights, model choice per stage.

### 12.6 Risks, assumptions and open questions

| Item | Type | Owner |
|---|---|---|
| Relate's Rust API and persistence behave as the launch material describes | Assumption, tested by spike S0.3 | Build lead |
| The OpenTelemetry demo can be run locally to export traces for the fixture | Assumption | Build lead |
| Mistral and OpenAI both honour JSON Schema structured output for the chosen models | Assumption, tested in S2.5; fallback is JSON mode plus validation | Build lead |
| One day covers all "must" stories | Risk; "should" and "stretch" stories are the cut line | Product owner |
| Criticality weights are judgement, not calibrated | Risk; weights are visible and editable | SRE lead |
| Client code, payment data and PCI-DSS or GDPR scope | Open; needs Data Privacy Officer and Security before any client use | Engagement lead |
| Reuse terms for Google SRE book content in skill files | Open | Legal |

The weakest assumption is the first. If it is false the fallback costs about an hour and loses the Cypher query surface, not the product.

## Sources

- [OpenTelemetry Demo architecture](https://opentelemetry.io/docs/demo/architecture/)
- [The Register: KuzuDB abandoned, October 2025](https://www.theregister.com/2025/10/14/kuzudb_abandoned/)
- [RyuGraph, a Kuzu fork](https://github.com/predictable-labs/ryugraph)
- [Grafeo embedded graph database](https://github.com/grafeodb/grafeo)
- [Neo4j: Meet Relate, an embedded database for AI agents](https://neo4j.com/blog/agentic-ai/meet-relate-by-neo4j-an-embedded-database-for-ai-agents/)
- [Neo4j press release: Relate, Apache 2.0](https://neo4j.com/press-releases/announcing-relate-by-neo4j/)
- [neo4rs, Rust driver for Neo4j](https://github.com/neo4j-labs/neo4rs)
- [logprobe: provider support for log-probabilities](https://docs.rs/crate/logprobe/0.1.0/source/README.md)
- [LLMs as Classifiers, Part 2: logprobs by provider](https://medium.com/@GerardSimons/llms-as-classifiers-part-2-d874d20cd3c9)
- [llmkit](https://docs.rs/crate/llmkit/0.1.3/source/docs/llmkit.md), [opi-ai](https://docs.rs/crate/opi-ai/latest/source/README.md), [llm-universal](https://docs.rs/crate/llm-universal/latest/source/README.md): unified Rust LLM clients
