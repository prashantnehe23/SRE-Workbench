# Recorded model responses

These files are responses served by the replay provider (S2.10), keyed by the hash of the
request. Tests read them; no test calls a model.

**The responses here for the code stage (S4.3) are authored, not captured.** They were written
by `AuthoredModel` in `crates/pipeline/tests/enrich.rs`, which reads each prompt and answers about
the cited lines. They show that the pipeline handles well-formed answers, including one that cites shown
lines with a symbol that is not on them (it must stay unverified). They say nothing about how a real model
performs. Replace them with captured responses once an API key is configured:

```
WORKBENCH_RECORD_LLM=1 ...   # live recording, see crates/llm/src/replay.rs
REGENERATE_LLM_FIXTURES=1 cargo test -p pipeline --test enrich   # rewrite the authored ones
```

A request's hash covers the prompt, so changing a skill file, the context builder or the fixture
repository's commit changes the hash and the recordings must be regenerated.
Recordings hold redacted text only.

**The response for the journey stage (S1.1) is authored too.** `AuthoredModel` in
`crates/pipeline/tests/journey.rs` writes the answer for the description "shopper pays for the cart
at checkout" (steps: review cart, place order, payment, confirmation). A test that finds those
steps in it shows the pipeline handles a good answer, not that a model would produce one. Rewrite it
with `REGENERATE_LLM_FIXTURES=1 cargo test -p pipeline --test journey`.

**The responses for the FMEA stage (S6.2) are authored too.** `AuthoredModel` in
`crates/pipeline/tests/fmea_fixture.rs` writes one answer per critical component of the checkout
journey, after the author read the demo's code and its answer key. They show that the stage's rule
minimums, evidence checks and ranking turn a sensible analysis into the ranking the criterion asks
for. They say nothing about how well a real model would analyse this code. Regenerate with
`REGENERATE_LLM_FIXTURES=1 cargo test -p pipeline --test fmea_fixture -- --test-threads=1`.

(The FMEA recordings were regenerated when the FMEA skill gained its scoring anchors, because the prompt includes the skill; they are still authored.)

**The response for the SLI stage (S7.2) is authored too.** `AuthoredSli` in
`crates/pipeline/tests/fmea_fixture.rs` writes two boundary SLIs at the checkout handler and three
component SLIs (payment availability, payment latency, cart clearing), choosing failure mode ids from
the prompt. It shows that the stage keeps, validates and links such a proposal; it says nothing about
what a real model would propose. Regenerate with
`REGENERATE_LLM_FIXTURES=1 cargo test -p pipeline --test fmea_fixture -- --test-threads=1`.
