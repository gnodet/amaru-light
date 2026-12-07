---
name: debug-issue
description: Systematically debug a bug in Amaru Light — reproduce it, gather evidence from the event log, daemon log, store and worktree, find the root cause, assess impact, fix it at the cause with a regression test, and verify. Use for any defect in the daemon, CLI, API or web page when the cause is not yet known. Not for agent-turn failures (use debug-agent-execution) or workflow run state problems (use recover-workflow-run), which have their own evidence and checklists.
---

# Debug an issue

## Purpose

Fix causes, not symptoms. A fix without a reproduction, or a reproduction
without a test, is not done.

## Context and prerequisites

- Evidence sources: `amaru status [ticket]`, `/api/tickets/{id}/events`,
  the daemon's stderr log, the SQLite database (read-only inspection),
  the worktree and branch, `amaru doctor`, the browser console and network
  panel for the page.
- Code map: `docs/architecture.md`; [conventions.md](../_reference/conventions.md).
- Test doubles: `src/testing.rs`.

## Procedure

1. **Reproduce.** Write down the exact steps, inputs, versions and
   settings. Reduce to the smallest case. If it only happens live, capture
   the events and logs before anything changes.
2. **Gather evidence.** Follow the data from input to wrong output: which
   state, which event, which function. Read the code on that path; do not
   guess from names.
3. **Hypothesize and test** one cause at a time, with a failing test or a
   targeted log line, not by changing several things at once.
4. **Find the root cause.** Ask why until the answer is a wrong
   assumption in code (a missing state, a wrong order, an unsaved write, a
   parse that drops a field). Note other places with the same assumption.
5. **Assess impact.** Which tickets, runs, settings or stored data are
   affected? Is data already wrong in existing databases? Is it a security
   issue (tokens, untrusted text, pushing where it must not)?
6. **Fix** at the cause, minimal and clear. Keep invariants: store before
   side effect, idempotent side effects, engine owns the lifecycle.
7. **Prevent regression** with a test that failed before the fix, at the
   lowest layer that shows it (implement-feature-tests).
8. **Verify**: the test, `make check` / `make web-check`, and the original
   reproduction.
9. **Recover** affected data or tickets with existing actions, or a
   migration if stored data is wrong (create-database-change).

## Architectural constraints

- No retries, sleeps or broad `catch` to hide a failure.
- No special case for one ticket, repository or agent unless the cause is
  specific to it.
- Do not change tests' expectations to match a bug.

## Validation

- Reproduction documented; failing test before, passing after.
- Gates pass ([validation.md](../_reference/validation.md)).

## Deliverables

Root cause (with evidence), fix, regression test, impact and recovery
notes. Commit as `fix: <what now works>`.

## References

- Skills: debug-agent-execution, recover-workflow-run,
  implement-feature-tests
