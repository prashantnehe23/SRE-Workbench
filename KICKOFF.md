# Kickoff: starting the build in Claude Code

## 1. What is in this folder

| File | Purpose |
|---|---|
| `CLAUDE.md` | Project instructions Claude Code loads automatically every session |
| `BACKLOG.md` | 65 stories with acceptance criteria and the 20 global rules |
| `DESIGN.md` | Design record: architecture, invariants, targets, failure behaviour |
| `PROGRESS.md` | Story tracker; builders update it |
| `.claude/commands/` | `/story`, `/next`, `/track`, `/verify`, `/status` |
| `.claude/agents/story-reviewer.md` | Independent reviewer used before a story is marked done |
| `.claude/settings.json` | Pre-approved build commands; `.env` is unreadable; pushes ask first |
| `fixtures/`, `skills/`, `docs/adr/` | Placeholders with instructions for the stories that fill them |
| `scripts/fetch-fixture.sh` | Fetches the OpenTelemetry demo at a pinned commit |

## 2. Before you start (about 20 minutes, yours to do)

1. Install: Rust (stable) with `rustup target add wasm32-unknown-unknown`, Node.js 20 or later, git, and Claude Code.
2. In a terminal, activate the Claude Code config (it was delivered under `_setup/` because it could not be written to `.claude` remotely), then initialise the repository:
   ```
   cd ~/"Claude code"/sre-workbench
   mv _setup/dot-claude .claude && rmdir _setup
   git init && git add -A && git commit -m "Starter kit"
   cp .env.example .env      # add your OpenAI and Mistral keys
   ```
3. Decide how the trace fixture is produced (story S0.7):
   - **Preferred:** run the OpenTelemetry demo once with Docker and export traces. Steps are in `fixtures/README.md`. Docker is needed only for this.
   - **Fallback:** let the builder generate a synthetic trace file from the demo's documented topology. It will be labelled synthetic and should be replaced later.
4. Recorded model responses (S2.10) need one live recording run with your keys. Tests then replay offline.

## 3. First session (foundations, one session, in order)

Start Claude Code in the folder (`claude`) and paste:

```
Read CLAUDE.md, BACKLOG.md and DESIGN.md sections 3, 4 and 12.
Then build epic E0 in order, S0.1 to S0.8, one story at a time using /story.
For S0.3, read the Relate documentation at relatedb.ai first and keep to the 60-minute timebox.
For S0.7, use <preferred | fallback> for the trace fixture.
Stop and tell me after S0.2 and S0.5 so I can review the fact envelope and the API contract before anything depends on them.
```

Review the fact envelope (S0.2) and `api/openapi.yaml` (S0.5) yourself. They are the two decisions that are expensive to change later.

## 4. Parallel tracks (after E0 is committed)

One git worktree and one Claude Code session per track:

```
git worktree add ../swb-track-a -b track-a
git worktree add ../swb-track-b -b track-b
git worktree add ../swb-track-c -b track-c
git worktree add ../swb-track-d -b track-d
```

In each folder run `claude` and enter the matching command:

| Session | Command | Covers |
|---|---|---|
| A | `/track A` | Topology, code analysis, service view (E3, E4, E5) |
| B | `/track B` | Pipeline, LLM gateway, journey, FMEA, SLI (E2, E1, E6, E7) |
| C | `/track C` | Simulation, SLI engine, SLO maths (E8, E9) |
| D | `/track D` | UI screens |

Merge to `main` often (at least after each epic) so tracks pick up each other's work; cross-track dependencies are listed in `CLAUDE.md`. Each track edits only its own rows in `PROGRESS.md`.

## 5. Integration (one session on main)

```
/track Integration
```

This builds the dashboard, guardrail tests, the end-to-end test (S12.1) and packaging (S12.2).

## 6. Useful commands during the build

- `/status`: what is done, in progress, blocked.
- `/next`: pick and build the next unblocked story.
- `/story S5.2`: build one named story.
- `/verify`: check the global rules and the invariants in `DESIGN.md` 12.1 against the code.

## 7. Where you are needed

| When | Decision |
|---|---|
| After S0.2, S0.5 | Approve the fact envelope and API contract |
| After S0.3 | Accept the spike result: Relate or the fallback |
| S0.7 | Preferred or fallback fixture |
| S2.10 | One live recording run with your keys |
| Any `blocked` story | Resolve or re-scope |
| If time runs short | Cut Stretch, then Should; never the rule tests |

## 8. Limits to keep in mind

- Fifty-five Must stories is a full day across four parallel sessions, not one.
- This is a demonstration build: no authentication, loopback only, open-source fixture only. Before any client system, code or data is involved, consult the Data Privacy Officer, Security and Legal as set out in `DESIGN.md` section 10.
- Review the output before sharing it outside the team.
