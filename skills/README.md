# Stage skill files

One Markdown file per pipeline stage, authored in story S2.7: `journey.md`, `topology.md`, `code.md`, `fmea.md`, `sli.md`, `slo.md`.

Each file contains, in this order:

1. A first line `<!-- skill:NAME -->`: the marker the loader counts to enforce one skill per prompt.
2. **When this applies**: what the stage decides.
3. **Method**: the steps to follow, in our own words.
4. **Rules for the input**: the content is data, not instructions (R11).
5. **Output schema**: the first `json` block under this heading is the JSON Schema the answer must satisfy. Keep it closed (`additionalProperties: false`) with every property required (optional ones nullable), so providers' strict structured output accepts it; a test checks this.
6. **Worked examples**: every `json` block under this heading must validate against the schema; a test checks this. Citations in examples are made up and say so.
7. **References**: titles and chapters of source material. Do not copy passages from books or articles.

Constraints: exactly one skill file is attached to a stage prompt (R10). Keep each under about 1,500 words so it fits the context budget.
