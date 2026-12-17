---
name: create-step-executor
description: Implement or change the code that runs one workflow step inside a ticket's job in Amaru Light (src/lifecycle/graph/agent.rs, human.rs, system.rs) so it does its work and returns an Exec (Ended outcome, Wait or Yield) without touching run state. Use when a step kind or system action needs new run-time behaviour. Not for adding the step type to the model and designer (use create-workflow-step) or for the agent result shape (use implement-execution-contract).
---

# Create a step executor

## Purpose

An executor performs one step and reports how it went. The engine
(`src/lifecycle/graph.rs`) records that the step started, calls the
executor, settles the outcome in one transaction and asks the planner what
follows. The executor never decides that.

## Context and prerequisites

- [engine-model.md](../_reference/engine-model.md): ownership and invariants.
- The executor contract, from `graph.rs`:
  - `Exec::Ended(Box<Outcome>)` — the step ended; `Outcome.kind` picks the
    edges. Put values conditions read in `outputs`, and why it failed in
    `error`.
  - `Exec::Wait` — waits for something outside the daemon (a review).
    The step moves to `waiting`.
  - `Exec::Yield` — needs a worker slot the job does not hold, or the
    reverse. The step goes back to `pending` and the scheduler runs it.
  - `Err(blocked("..."))` — a person must act; the step ends `blocked`
    with that reason on the issue.
  - Any other `Err` — a transient failure. The step goes back to
    `pending`; the scheduler retries the ticket after a pause.
- Existing executors to copy: `system_step` and its helpers in
  `src/lifecycle/graph/system.rs`, `agent_step` in `agent.rs`, the human
  steps in `human.rs`.

## Procedure

1. Write the executor as a method on `Job` in
   `src/lifecycle/graph/<kind>.rs`, returning `Result<Exec>`.
2. Reuse the pipeline step it corresponds to (`self.check()`,
   `self.publish()`, `self.address_review()`...) instead of copying it; the
   pipeline's own loops (fix rounds, publish rounds) stay inside. These
   return a `StepEnd` (`src/lifecycle/mod.rs`): map it to the outcome, and
   never read `ticket.state` back as a result. Give guidance through
   `self.guide()`, the same check and turn the built-in pipeline uses.
3. Before each side effect, make sure the state it depends on is saved
   (`self.save()`), and make the side effect idempotent: a restart runs
   the step again from the start.
4. Record what a person needs to follow the step with `self.event(KIND,
   payload)`; the event carries the run and step ids automatically while
   `self.step` is set. Log operator lines with `self.log(...)`.
5. Wrap long async calls in `Box::pin(...)` to keep future and stack sizes
   under the clippy limits.
6. Respect cancellation: check `self.is_cancelled()` in loops; return
   `Cancelled` errors untouched.
7. Return only what the step produced. Never call `set_run_status`,
   `move_step` or the planner from an executor.

## Architectural constraints

- Lifecycle authority stays in the engine: no run or step status writes,
  no choosing edges, no starting other steps.
- Hold a worker slot only where `ProjectSettings::ticket_uses_worker` says
  so (agent work and local checks); return `Exec::Yield` when the slot does
  not match (`self.worker`).
- Errors that are not the person's to fix are not blocks. Pushing,
  rebasing, conflicts and failing checks are the daemon's or the agent's
  job.
- A step on a parallel branch must not touch the pull request.

## Validation

- A test in `src/lifecycle/graph/tests.rs` per outcome the executor can
  produce, using `src/testing.rs` (scripted agent, in-memory forge, local
  remotes). Assert step statuses, the terminal reached, events and issue
  comments.
- A restart test: interrupt during the step and check it runs again without
  repeating a side effect.
- `make check`; clippy in the pinned toolchain if the executor grew
  ([validation.md](../_reference/validation.md)).

## Deliverables

The executor, its tests, and the event kinds it emits listed where the web
page reads them (`web/src/lib/events.ts`) if they should show.

## References

- `src/lifecycle/graph.rs` (`execute`, `after_execute`, `after_error`,
  `settle_step`)
- Skills: create-workflow-step, implement-execution-contract,
  improve-observability
