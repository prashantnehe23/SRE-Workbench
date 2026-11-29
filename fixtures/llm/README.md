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
