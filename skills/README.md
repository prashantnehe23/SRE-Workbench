# Stage skill files

One Markdown file per pipeline stage, authored in story S2.7: `journey.md`, `topology.md`, `code.md`, `fmea.md`, `sli.md`, `slo.md`.

Each file contains:

1. **Purpose**: what the stage decides.
2. **Method**: the steps to follow, in our own words.
3. **Output**: the JSON Schema name the response must satisfy.
4. **Rules**: the global rules that apply (for example R6 and R9 for `sli.md`).
5. **Worked example**: one input and the expected output, drawn from the fixture.
6. **References**: titles and links to source material. Do not copy passages from books or articles.

Constraints: exactly one skill file is attached to a stage prompt (R10). Keep each under about 1,500 words so it fits the context budget.
