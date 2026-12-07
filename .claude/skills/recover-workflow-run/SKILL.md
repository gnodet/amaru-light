---
name: recover-workflow-run
description: Diagnose and fix Amaru Light workflow runs that stall, loop, end wrongly or do not resume — "nothing to run and nothing to wait for", runs stuck suspended or running after a restart, steps re-run or skipped, joins that never fire, visits or attempts exhausted, ticket state out of step with its run. Use for engine, planner and run-state bugs, and for making recovery after restarts or failures more robust. Not for a single agent turn going wrong (use debug-agent-execution).
---

# Recover a workflow run

## Purpose

Runs must survive restarts, failures and people. When one does not, find
which invariant broke — in the planner, the store or the driver — and fix
it there, with a test that replays the sequence.

## Context and prerequisites

- [engine-model.md](../_reference/engine-model.md) "Invariants".
- The driver loop: `Job::drive_graph`, `next_step`, `run_step`,
  `after_execute`, `after_error`, `settle_step`, `rest`, `end_ticket`
  (`src/lifecycle/graph.rs`); `Job::graph_run` (which run drives a ticket).
- Pure planning: `plan::advance`, `start`, `eligible`, `lookup`
  (`src/workflow/plan.rs`).
- Store: `start_run`, `begin_step`, `move_step`, `requeue_running`,
  `set_run_status`, `cancel_run`, interventions (`src/db/workflows.rs`).
- Ticket/run sync: `sync_run`, `resume`, `retry` (`src/lifecycle/graph/human.rs`).
- Run and step data: `GET /api/runs/{id}`, `/api/runs/{id}/steps/{step}`,
  and the run monitor page; events filtered by `run_id`.

## Procedure

1. **Get the run's facts**: run status and error, every step run (node,
   visit, attempt, status, outcome, `from_step`), open interventions, the
   ticket's state and reason, and the run events in order.
2. **Replay the planner on paper**: for the last settled step, what should
   `advance` have created, updated, cancelled, finished or suspended? Compare
   with the stored steps. A mismatch is a planner bug; a match with the wrong
   store state is a transaction or ordering bug.
3. **Check the restart path**: was a step `running` when the daemon stopped?
   `requeue_running` must put it back to `pending`, and its side effects
   must be safe to repeat.
4. **Check the ticket mirror**: `mirror(node)` and whether the job held the
   right worker slot (`Exec::Yield` loops mean the slot never matches).
5. **Write the failing test first**:
   - planner bugs: `src/workflow/plan/tests.rs` with a minimal graph;
   - store bugs: `src/db/workflows/tests.rs`;
   - driver bugs: `src/lifecycle/graph/tests.rs`
     (`a_restarted_daemon_runs_an_interrupted_step_again`,
     `retries_then_takes_the_failed_edge_and_a_new_run_recovers` are the
     patterns).
6. **Fix at the root**: keep `plan` pure; keep each transition in one
   transaction; never patch around a bad state in the UI.
7. **Recover live runs** with the existing actions: retry a step
   (`POST /api/runs/{id}/steps/{step}/retry`), answer or cancel an
   intervention, unblock the ticket, cancel the run. If data must be
   repaired, write it as code with a test, not as manual SQL.

## Architectural constraints

- Published versions never change; a run's graph comes from its pinned
  version (`run_graph`).
- At most one active run per ticket (`workflow_runs_active` unique index).
- `cancelled` outcomes are the engine's only.
- Do not add sleeps or polling loops inside the job; the scheduler owns
  timing.

## Validation

- The new test fails before and passes after; the whole of
  `src/lifecycle/graph/tests.rs` and `src/workflow/plan/tests.rs` pass.
- `make check`.
- A live run, if available, reaches a terminal step or a clear wait.

## Deliverables

Root cause, fix, regression test, and the steps to recover runs already
affected.

## References

- Skills: debug-issue, debug-agent-execution, implement-handover
