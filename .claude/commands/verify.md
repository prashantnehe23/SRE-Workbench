---
description: Audit the code against the global rules and design invariants
---

Audit the repository. Do not change code in this command; report only.

1. Run `make check` and `cargo build -p core --target wasm32-unknown-unknown`. Show the output.
2. For each rule R1 to R20 in `BACKLOG.md` and each invariant in `DESIGN.md` 12.1, find the test that enforces it and the code that implements it. Report one line per item: enforced (test name), implemented but untested, or not found.
3. Search specifically for:
   - SLO, budget or burn-rate arithmetic outside `crates/core` (including `ui/`).
   - Any path where model output is written to the graph without passing the validator.
   - Any context-building code that can include `proposed` or `rejected` facts.
   - Server or stub binds to anything other than loopback.
   - Load generator code paths that skip the allowlist.
   - Logging or API responses that could contain keys or unredacted secrets.
   - Tests that make live network or model calls.
4. List stories marked `done` in `PROGRESS.md` whose acceptance criteria have no matching test.

End with a short list of failures in priority order.
