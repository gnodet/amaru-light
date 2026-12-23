---
name: define-workflow
description: Create or change an Amaru Light workflow definition — the graph of agent, human, system, condition, fork/join and end steps, their contracts, outputs, edges, label mappings and versions — and publish it so tickets run through it. Use when asked to model a process for a project (e.g. "plan, implement, review, approve"), change the built-in Default workflow, or map labels to workflows. Not for adding a new step type (use create-workflow-step).
---

# Define a workflow

## Purpose

Describe how a project's tickets run, as data the engine executes. A good
workflow gives each agent step a clear contract and enough autonomy, asks a
person only at real boundaries, and always reaches an end step.

## Context and prerequisites

- [engine-model.md](../_reference/engine-model.md): node kinds, outcomes,
  edges, versions.
- The shape: `Graph { start, nodes, edges }` in `src/workflow/model.rs`.
  The rules a graph must pass: `src/workflow/validate.rs`.
- The Default workflow as an example: `src/workflow/builtin.rs`.
- Where it lives: in the daemon's database, not in the repository. Edit
  it through the web page (project → Workflows) or the API.

## Procedure

1. **Shape the process.** List the steps, who owns each (agent, person,
   daemon), what each must report, and where the run branches. Prefer
   one agent step with a broad contract over many narrow ones: the agent
   plans, implements and tests inside its step.
2. **Agent steps.** Write the contract (`objective`, `scope`, `context`,
   `constraints`, `artifacts`, `criteria`, `stop`, `handover`) and the
   `outputs` conditions will read (`Field` with `type` text, number,
   boolean or choice). Pick the agent: empty (the ticket's), a runtime
   name, or `profile:<id>`. Choose `session`: `continue` to resume the
   ticket's session, `fresh` for an independent look (reviews). Set
   `max_attempts`, `timeout_minutes` and `max_visits` for loops. See
   implement-execution-contract.
3. **System steps.** Use the daemon's own work instead of asking an agent
   to push or open pull requests: `run_checks`, `self_review`, `publish`,
   `await_review`, `address_review`, `post_analysis`.
4. **Human steps.** `approval` (reject takes `failed`) or `input` (a form
   of `fields`). Add them only where a person must decide.
5. **Branches.** A `condition` with edges whose `when` predicates or `cel`
   expressions read earlier outputs, and one default edge. `fork` + `join` (`all` or
   `any`) for parallel work; nothing exclusive (publish, review) inside a
   fork region.
6. **Failure paths.** Give `failed` and `blocked` outcomes a path when the
   run should recover by itself (a fix step, a failure end). Without such
   an edge, a blocked step, a step failed after its attempts or an
   essential question suspends the run and opens an intervention for a
   person (`Advance::suspend`).
7. **Loops.** A loop back (address review → await review) needs
   `max_visits` on a step in it.
8. **Validate and publish.** Save the draft, read the issues
   (`POST /api/workflows/validate` or the designer's list), fix them, then
   publish. Publishing freezes the version; running tickets keep theirs.
9. **Map it.** Set label mappings (`PUT /api/projects/workflows`): the
   issue's first mapped label picks the workflow; an empty label is the
   project default. Without a mapping, tickets take the built-in pipeline.

## Architectural constraints

- Never edit a published version; publish a new one.
- A workflow describes orchestration. Do not put instructions that belong
  to a role or a project's AGENTS.md into every contract.
- Changing `builtin.rs` changes every project that uses the Default
  workflow: keep it equal to the pipeline in `src/lifecycle/steps.rs`.
- Handover edges go only to agent steps.

## Validation

- The validator returns no issues; the graph publishes.
- Start a run from the web page on a test issue (or in
  `src/lifecycle/graph/tests.rs` for a built-in change) and follow it in
  the monitor to a terminal step. Exercise at least one failure path.
- For `builtin.rs` changes: `the_default_workflow_runs_the_pipeline_to_the_merge`
  and `make check`.

## Deliverables

A published version, its label mappings, and a note on the version
(`note`) saying what changed.

## References

- `docs/architecture.md` "Project workflows"
- Skills: implement-execution-contract, implement-handover,
  create-workflow-step
