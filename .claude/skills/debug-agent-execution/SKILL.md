---
name: debug-agent-execution
description: Diagnose why an Amaru Light agent turn or step went wrong — a missing or invalid .amaru/result.json, challenged reports, timeouts and idle stops, lost sessions, sign-in waits, tool or CLI errors, blocks the agent should not have raised, or an agent that lacked context or stopped too early. Use when a ticket is blocked, stuck or looping because of what the agent did or could not do. Not for workflow runs that stall between steps (use recover-workflow-run) or general daemon bugs (use debug-issue).
---

# Debug agent execution

## Purpose

Find out, from evidence, whether a failure came from the CLI, the daemon's
handling of it, the prompt and context the agent got, or the agent's
choices — and fix the right one.

## Context and prerequisites

- Where the evidence is:
  - **Event log** per ticket: `amaru -c <file> status <ticket>`,
    `GET /api/tickets/{id}/events`, or the ticket page timeline. Run
    events carry `run_id`/`step_id`.
  - **Daemon log**: stderr lines from `scheduler::log` / `Job::log`.
  - **Worktree**: `.amaru/result.json`, `.amaru/context/` (profile files),
    the branch's commits and uncommitted changes.
  - **The session**: `ticket.session_id` and `session_agent`; it can be
    resumed by hand with the same CLI and config directory.
- Events that matter: `STEP_STARTED`/`STEP_FINISHED`, `REPORT_CHALLENGED`,
  `TIMEOUT_RESUMED`, `SESSION_LOST`, `ERROR`, `WAITING_FOR_SIGN_IN`,
  `PROFILE_APPLIED`, `AGENT_SWITCHED`, `GUARD_*`, `SCOPE_CHECK`,
  `FILES_LEFT_OUT`, `HANDOVER`, `INTERVENTION_OPENED`. Find emitters with
  `grep -rn '"KIND"' src`.
- The rules being applied: [engine-model.md](../_reference/engine-model.md),
  `src/contract.rs`, `src/lifecycle/turn.rs` (resumes, timeouts, retry
  pauses), `src/lifecycle/settle.rs`, `src/lifecycle/graph/agent.rs`.

## Procedure

1. **Reproduce the timeline.** List the ticket's events in order and mark
   the first one that diverges from a normal run. Note the state, step,
   attempt, agent and session.
2. **Classify** the failure:
   | Symptom | Look at |
   | --- | --- |
   | "did not write .amaru/result.json" / "is not valid" | the CLI's last message (`TurnResult.text`), `prompts/missing_result.md`, whether the agent got `INSTRUCTIONS`/`INSTRUCTIONS_V2` |
   | `REPORT_CHALLENGED` repeating | `step_error` / `objection` reason vs. the step's outputs and handover edges |
   | timeouts, idle stops | `step_timeout`, step `timeout_minutes`, `Retry` events the driver may misparse |
   | `SESSION_LOST`, new session every turn | driver `parse` of the session id, account config directory, `session_pin` |
   | `WAITING_FOR_SIGN_IN` | `login_status` for the runtime and account |
   | agent asked or blocked needlessly | the prompt: contract scope, `stop` list, role text, missing context |
   | agent did the wrong thing | `before`, `handover`, `answers` in the step prompt; `.amaru/context/`; the issue text after the guard |
3. **Read the actual prompt.** In tests the scripted agent records each
   prompt (`prompt-N` files, see `src/testing.rs`); in a live run, rebuild
   it from the step and the code that renders it.
4. **Find the root cause** in one layer: CLI behaviour, driver parsing,
   daemon handling, prompt/contract, or agent judgement. Agent judgement is
   fixed by better contracts, role text or prompts — not by special-casing
   one ticket.
5. **Fix and prove it** with a test that reproduces the event sequence
   (scripted agent modes: `fail`, `stall`, `tamper`, ...; extend the script
   if a new mode is needed).
6. **Recover the ticket**: unblock, guide (`amaru guide`), switch agent, or
   retry the step — the operator's choice; report which is safe.

## Architectural constraints

- Do not widen the agent's authority to make a symptom go away (letting it
  push, skipping validation).
- Do not raise challenge or retry limits to hide a prompt problem.
- Do not edit `tickets.data` or run tables by hand to unstick a ticket;
  use the actions (`src/actions.rs`).

## Validation

- A failing test before the fix, passing after; `make check`.
- The original ticket, when live, proceeds after recovery; the events show
  the expected sequence.

## Deliverables

Root cause with the evidence (event ids, log lines), the fix and test, and
the recovery steps for affected tickets.

## References

- Skills: debug-issue, recover-workflow-run, implement-execution-contract,
  create-agent-adapter
