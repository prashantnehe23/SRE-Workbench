---
description: Build one backlog story test-first, review it, and record it
argument-hint: <story id, e.g. S0.1>
---

Build story $ARGUMENTS from `BACKLOG.md`.

1. Read the story, every rule it cites, and the Definition of Done. Read the parts of `DESIGN.md` it touches.
2. Check its dependencies (`CLAUDE.md` dependency table and `PROGRESS.md`). If any is not `done`, stop and say which.
3. Set the story to `in progress` in `PROGRESS.md`.
4. State in a few lines how you will meet each acceptance criterion and which test proves it.
5. Write the failing tests first. Run them and confirm they fail for the right reason.
6. Write the minimum code to pass. No features, dependencies or files the story does not need.
7. Run `make check`. Fix until it passes. Show the real output.
8. Ask the `story-reviewer` agent to review story $ARGUMENTS. Fix every finding it marks as a failure, then re-run `make check`.
9. Update `PROGRESS.md` to `done`, add a line to `CHANGELOG.md`, and commit as `$ARGUMENTS: <story title>`.
10. Report: criteria met with the test that proves each, anything deferred, anything the user must decide.

If a criterion cannot be met, set the story to `blocked` with the reason and stop. Do not weaken the criterion, skip a test or mock the thing under test.
