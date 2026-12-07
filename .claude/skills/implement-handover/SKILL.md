---
name: implement-handover
description: Implement or change how work passes between workflow steps, agents and people in Amaru Light — the handover outcome and edges, the context a receiving step gets, essential questions, interventions (approval, input, question, unblock), resumption and retries. Use when changing what a step receives from earlier steps, how a run waits for and resumes after a person, or how failed and blocked steps recover. Not for the shape of the agent's result file as a whole (use implement-execution-contract).
---

# Implement handover

## Purpose

Keep three things distinct and correct:

| | Trigger | Who continues | Mechanism |
| --- | --- | --- | --- |
| **Step completion** | outcome `completed` | the `completed` edges' targets | planner |
| **Agent handover** | outcome `handover` + `handover.to` | one declared agent step | `handover` edge, `from_step`, `Job::handed_over` |
| **Human intervention** | approval/input step, essential question, blocked or failed step with no edge | a person, then the same run | `Intervention`, `src/lifecycle/graph/human.rs` |

Context must survive each boundary; ownership must stay clear.

## Context and prerequisites

- [engine-model.md](../_reference/engine-model.md) "Handover, questions and
  interventions".
- Code: `step_error` and `handover_targets` in
  `src/lifecycle/graph/agent.rs` (what a handover may name); `before`,
  `handed_over` and `answers` there (what the next prompt gets);
  `src/lifecycle/graph/human.rs` (`suspend`, `open_for_new_steps`,
  `answer`, `resume`, `retry`, `sync_run`); `InterventionKind` in
  `src/workflow/records.rs`; the API in `src/web/workflows.rs`
  (`/api/interventions`, `/api/runs/{id}/steps/{step}/retry`).
- Correlation: `step_runs.from_step` links a step to the one that handed
  over; `events.run_id`/`step_id` tie log entries to them.

## Procedure

1. Name the boundary you are changing (table above). If a change blurs
   two of them, stop and redesign.
2. **Context.** Pass what the receiver needs as structured data
   (`Handover { to, reason, context }`, outputs, artifacts, answers), and
   render it in the prompt through `prompts/step.md` placeholders. Never
   make the agent re-read the event log to find it.
3. **Ownership.** The handing step ends (`done` with outcome `handover`);
   the target is a new step run with `from_step` set. Only edges declared
   in the definition are valid targets; validation rejects others and the
   agent is challenged.
4. **Interventions.** Open them when the step settles (`human::suspend`,
   `open_for_new_steps`) and emit `INTERVENTION_OPENED`. When nothing else
   can run, the run is set `suspended` and the ticket blocks with the
   request's reason on the issue (`Job::rest`), so the person knows what
   to do. Opening twice must be harmless: the driver can run again after
   a restart.
   Validate an answer against the request (`check_answer`) before
   resolving it. Record who answered (`responded_by`).
5. **Resumption.** An answer, or removing the blocked label, resumes the
   run: `sync_run` reconciles the ticket and the run, `resume` re-queues.
   A retried step is a new attempt of the same node, not a new run; a run
   that ended without success is followed by a new run of the same
   workflow when a person unblocks the ticket (`Job::graph_run`).
6. **Session.** A `continue` step resumes the ticket's session, so it
   already remembers earlier work; a `fresh` step sees only its prompt.
   Put everything a `fresh` receiver needs in the handover context.

## Architectural constraints

- An agent cannot pick an arbitrary next step or skip a person; it can only
  report `handover` to a declared target or a question.
- Non-essential questions never stop the run: they are posted and the run
  goes on with the agent's assumption.
- Do not reach into run state from the web handlers; call
  `lifecycle::answer` and the store methods that already keep the
  transaction.
- Every stop is explained on the ticket.

## Validation

- `src/lifecycle/graph/tests.rs` covers the patterns to extend:
  `a_handover_goes_only_to_a_declared_step_with_its_context`,
  `an_essential_question_waits_for_its_answer`,
  `a_question_that_is_not_essential_is_posted_and_the_run_goes_on`,
  `unblocking_the_ticket_resumes_a_waiting_run`,
  `retries_then_takes_the_failed_edge_and_a_new_run_recovers`.
  Add one for each new path, asserting the receiver's prompt text.
- `src/web/tests/workflows.rs` for answer validation and retries via the API.
- `make check`; then in the page, answer an intervention and watch the run
  resume in the monitor.

## Deliverables

The behaviour, tests for each boundary touched, and the monitor/intervention
UI updated when the request or context shown to a person changed.

## References

- Skills: implement-execution-contract, define-workflow,
  recover-workflow-run, implement-ui-interactions
