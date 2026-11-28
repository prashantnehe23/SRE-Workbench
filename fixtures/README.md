# Fixtures

Everything here exists so tests run offline (story S0.7 and S2.10).

## otel-demo/

The golden fixture: the OpenTelemetry demo (the "Astronomy Shop"), its real telemetry, and a key to check results against.

| File | What it is |
|---|---|
| `COMMIT` | The pinned commit of the demo: release 3.1.0, `dedc0178918e260823323b8d95005a8cb924b007`. |
| `repo/` | The demo at that commit (code, compose files, `pb/*.proto`). Git-ignored. Fetch with `scripts/fetch-fixture.sh $(cat fixtures/otel-demo/COMMIT)`. |
| `traces.otlp.json` | OTLP JSON trace export, recorded from the running demo (see below). |
| `answer-key.yaml` | Expected services, synchronous edges, queue consumers and failure modes for the checkout journey. Drafted by Claude from the demo source and checked against the traces; **a person must review it** before it scores anything. |
| `ORIGIN` | `recorded`: the traces came from a real run of the demo, not a generator. |
| `recording/` | The files used to make the recording, so it can be repeated (see below). |

`crates/ingest/tests/golden_fixture.rs` checks all of this on every `make check`: the commit is pinned, the trace file is valid OTLP and holds at least 200 checkout journeys, the answer key has every required part, and the key agrees with the traces.

### Trace export: how it was produced

Recorded on 2026-11-28 with Colima (Docker) on an Apple Silicon Mac, all 23 services running natively on arm64.

1. **Fetch and pin.** `scripts/fetch-fixture.sh dedc0178918e260823323b8d95005a8cb924b007` clones the demo at release 3.1.0. The demo's compose files default to the moving `latest` image tag, so `recording/recording.env` sets `DEMO_VERSION=3.1.0`: the running images match the source in `repo/`.
2. **Collector.** The demo's OpenTelemetry collector receives all telemetry. `recording/otelcol-config-recording.yml` is loaded as the collector's "extras" layer and adds a `file` exporter to the traces pipeline, writing one OTLP JSON batch per line to `recording/out/traces.jsonl` (git-ignored). The collector replaces arrays instead of appending, so the demo's own exporters are repeated there.
3. **Start the demo without its observability stack**, which the recording does not need:
   ```bash
   cd fixtures/otel-demo/repo
   docker compose --env-file .env --env-file .env.override --env-file ../recording/recording.env \
     -f compose.yaml -f compose.full.yaml -f compose.extras.yaml -f ../recording/compose.recording.yaml \
     up --detach
   ```
   `recording/compose.recording.yaml` mounts the output folder into the collector and turns off the load generator's browser sessions.
4. **Load generator.** The demo's built-in Locust load generator starts by itself. `recording/recording.env` sets `LOCUST_USERS=25` simulated shoppers; each pauses 1 to 10 seconds between actions, and 2 of 32 weighted actions are checkouts.
5. **Failures.** To make the traces show failures as well as normal behaviour, the feature flags in `repo/src/flagd/demo.flagd.json` were changed while the demo ran (the file was restored afterwards with `git checkout`):

   | Time (UTC) | Flags | What the traces show |
   |---|---|---|
   | 18:40:10 to 18:52:13 | all off | normal behaviour |
   | 18:52:13 to 18:59:02 | `paymentFailure` = 25% | about a quarter of payments fail, so some `PlaceOrder` calls fail (34 of 433 checkouts) |
   | 18:59:02 to 19:04:04 | `kafkaQueueProblems` = on | checkout publishes each order 101 times and fraud-detection waits a second per message |

   The demo's own web page for these flags (`http://localhost:8080/feature/`) does the same thing; editing the file was simply scriptable.
6. **Select.** `python3 fixtures/otel-demo/recording/select-traces.py fixtures/otel-demo/recording/out/traces.jsonl fixtures/otel-demo/traces.otlp.json` writes one OTLP JSON document containing:
   - every trace that contains the checkout service's `PlaceOrder` span (433 checkout journeys);
   - the traces joined to those by span links, which are the Kafka consumers' traces, at most 5 traces per order per consumer, earliest first, though one trace can hold many spans (1,085 traces; 9,120 repeat-delivery traces from the queue flood were dropped, the original had up to 101 per order);
   - the first 100 other traces, as ordinary browsing traffic.

   Spans are copied unchanged and regrouped by resource. The raw recording was 8,004 batches and 160 MiB; the committed file has 48,882 spans and is 39.8 MiB of plain JSON (about 2.6 MiB compressed in git).
7. **Stop the demo and clean up:** stop the load generator, then the collector (so it flushes its file), restore the flags file, and `docker compose ... down`.

What the traces show, and what later stories must handle:

- The synchronous edges (checkout calls payment, cart, currency, product-catalog, shipping and email; shipping calls quote) appear as parent-child spans across services.
- **The Kafka consumers are not in the checkout trace.** Checkout emits a producer span (`publish orders`, span kind producer) in its own trace. `accounting` and `fraud-detection` run in their own traces, with consumer spans (`receive orders`) joined to the checkout trace by **span links**, not parents. Deriving asynchronous edges (S3.4) and projecting a journey (S5.1) must follow links.
- While `kafkaQueueProblems` was on, `accounting` received many duplicates of the same order. That is the demo's overload simulation, and the kept sample still shows several deliveries per order.
- The collector redacts some attribute values before export; the recording is what the demo emits, not what its services produced internally.
- A scan of the committed file found no keys, tokens, credentials or email addresses.

### If you cannot run Docker

Generate a synthetic trace file from the demo's documented service topology instead. Set `ORIGIN` to `synthetic`, keep the generator script in `scripts/`, and replace it with a recorded export when possible. Everything derived from a synthetic fixture must say so (R8). This is not what the committed fixture uses.

## llm/

Recorded model responses for the replay provider, keyed by request hash. Created by running the pipeline once in record mode with real keys. Check that no recorded file contains a key before committing.
