# ADR 0002: Which facts a later prompt may read

Status: accepted (builder's decision under story S2.8; the product owner may overturn it)

## Context

R4 says: "A stage's output feeds the next stage only after a named person approves it. Downstream
stages read only `verified` or `approved` facts." The two sentences can be read differently for a
fact that the validator has marked `verified` while its stage is still `awaiting_approval`:

* **Strict:** sentence 1 alone. Only `approved` facts are readable; verified-but-unapproved facts
  are not.
* **Plain:** sentence 2. `verified` or `approved` facts are readable.

The S2.2 gate already exposes `readable_facts` (verified or approved). S2.2 asked this story to decide.

## Decision

The context builder reads `verified` and `approved` facts (the plain reading, `readable_facts`
unchanged) and never `proposed` or `rejected` ones.

Reason: one pipeline stage can have two steps. The code stage's structural extraction (S4.2)
produces facts the validator checks, and the business-rule enrichment (S4.3) must read them before
a person approves the stage. Under the strict reading S4.3 could not run until the person had
approved output that is not yet complete. A `verified` fact has had its evidence checked by the
validator (R2), so it is not a model's unchecked claim.

## Consequences

* A verified fact of a stage that is awaiting approval can appear in a prompt for a later stage
  only if that later stage is started, and starting a stage still needs the previous one approved
  (S2.1 and S2.2 enforce that on the state machine). So across stages the strict outcome holds;
  the plain reading only matters inside one stage.
* If the product owner prefers the strict reading, change `readable_facts` to `approved` only and
  give S4.3 a way to read its own stage's verified facts explicitly.
* Approver comments are stored unredacted in SQLite and are not graph facts, so the builder
  cannot include them; any later feature that feeds them to a prompt must redact first.
