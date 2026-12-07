---
name: implement-feature-tests
description: Choose and write the right tests for an Amaru Light change — Rust unit tests next to the code, lifecycle and workflow-run tests with the scripted agent CLI, in-memory forge and local Git remotes (src/testing.rs), web API tests, CLI end-to-end tests (tests/amaru_cli.rs), and Vitest tests for web logic — so they prove behaviour, not implementation. Use when adding tests for a feature or fix, or when deciding what coverage a change needs. Not for debugging an existing failure (use debug-issue).
---

# Implement feature tests

## Purpose

Each acceptance criterion gets a test that fails without the change and
reads like the behaviour it proves. The tests need no credentials and no
network.

## Context and prerequisites

| Layer | Where | Tools |
| --- | --- | --- |
| Pure logic (planner, validator, predicates, parsing, settings) | `src/<module>/tests.rs` or `#[cfg(test)] mod tests` | plain asserts, JSON literals |
| Store | `src/db/<area>/tests.rs` | an in-memory or temp `Store` |
| Lifecycle, workflow runs | `src/lifecycle/tests.rs`, `src/lifecycle/graph/tests.rs`, `src/scheduler/tests.rs` | `src/testing.rs`: scripted agent CLI (records prompts, modes such as `fail`, `stall`, `tamper`), in-memory forge, local Git remotes |
| Agent drivers | the driver file | recorded stream lines, a fake CLI script |
| Web API | `src/web/tests.rs`, `src/web/tests/<area>.rs` | the router with test services |
| CLI | `tests/amaru_cli.rs` | the built binary |
| Web logic | `web/src/lib/*.test.ts` | Vitest |
| Prompt guard | `guard/tests/` | stand-in model; `--ignored` for the real one |

Settings examples (`examples/*.yaml`) are loaded by tests: new settings
need entries there.

## Procedure

1. List the acceptance criteria and the failure paths (invalid input,
   restart mid-step, cancellation, retries exhausted, a person answering).
2. For each, pick the **lowest layer** that can observe it. Use the
   lifecycle tests only for behaviour that spans steps or needs the forge
   and agent.
3. Name the test as the behaviour, in a sentence
   (`a_handover_goes_only_to_a_declared_step_with_its_context`).
4. Arrange with the existing helpers (`graph/tests.rs` has `agent`,
   `edge`, `publish`, `map`, `run_flow`); extend `src/testing.rs` rather
   than writing a second double.
5. Assert outcomes a user would see: ticket state and reason, issue
   comments, PR body, step statuses, events, API status and body, the
   agent's prompt text. Avoid asserting private call order.
6. For async code, never sleep for timing; drive the job or scheduler
   directly as the existing tests do.
7. For the web page, put the logic under test in `web/src/lib/` and test
   it there; check components by running the page.
8. Run the narrow test, then the whole gate.

## Architectural constraints

- No network, no real agent, no real GitHub token in tests.
- Unset `CLAUDE_CONFIG_DIR` and `CODEX_HOME` when running from an agent
  session.
- Do not weaken an existing assertion to make a change pass; if behaviour
  changed on purpose, say so in the commit.
- No `unwrap` limits apply in tests, but keep them readable.

## Validation

- Each new test fails when the change is reverted (check at least one by
  hand).
- `make check` / `make web-check` pass ([validation.md](../_reference/validation.md)).

## Deliverables

Tests mapped to the acceptance criteria, any helper added to
`src/testing.rs`, and the commands run with their results.

## References

- `docs/development.md` "Tests"
- Skills: debug-issue, create-feature
