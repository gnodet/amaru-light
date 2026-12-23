---
name: create-workflow-step
description: Add a new kind of workflow step to Amaru Light — a new NodeKind, SystemAction or step option — from the Rust model through validation, planning, execution, the API and the React Flow designer and monitor. Use when the workflow graph must express something no existing node kind or system action can. Not for building a workflow out of existing steps (use define-workflow) or for changing how an existing step runs (use create-step-executor).
---

# Create a workflow step type

## Purpose

Extend the workflow vocabulary while keeping the split between definition
(data in a version) and execution (a run the engine drives). A new step type
touches the model, the validator, maybe the planner, an executor, the store,
the API types, the designer and the monitor. Missing one leaves a step that
saves but never runs, or runs but cannot be drawn.

## Context and prerequisites

- Read [engine-model.md](../_reference/engine-model.md) first.
- Decide whether you need a new **node kind** (new semantics for the
  planner: like `fork`/`join`), a new **system action** (daemon work in the
  ticket's job: like `run_checks`), or a new **option** on an existing kind
  (a field on `AgentStep`, `HumanStep`, `JoinStep`). Prefer the smallest.
- Pencil MCP tools for the node's look and its drawer.

## Procedure

1. **Model** — `src/workflow/model.rs`. Add the variant or field with
   `serde(default, deny_unknown_fields)` and a doc comment saying what it
   asks of the engine. Update `NodeKind::name`, `is_instant`, `max_visits`
   or `SystemAction::outputs` / `is_exclusive` as they apply. Old versions
   stored as JSON must still parse: new fields need defaults.
2. **Validation** — `src/workflow/validate.rs`. Add the rules that keep a
   bad graph from being published: required fields (`node_fields`), how
   many and which edges it may have (`kind_edges`, `edge_kinds`), what
   conditions may read (`readable`), fork-region rules (`forks`). Mirror the
   cheap checks in `quickIssues` in `web/src/lib/workflows.ts`; the server
   check stays authoritative.
3. **Planning** — `src/workflow/plan.rs`, only if the kind changes how the
   run moves on (instant settling, joins, visits). Keep it pure: no IO, no
   store, no clock.
4. **Execution** — add the arm in `Job::execute`
   (`src/lifecycle/graph.rs`) and the ticket state it mirrors in `mirror`.
   Put the work in `src/lifecycle/graph/<kind>.rs`; follow
   create-step-executor.
5. **Persistence** — usually none: graphs and outcomes are JSON. If you add
   a column or table, follow create-database-change.
6. **Built-in workflow** — `src/workflow/builtin.rs` only if the Default
   workflow must use it to keep reproducing the pipeline.
7. **API types** — `web/src/lib/api/workflow-types.ts`. Keep the union of
   node kinds in step with `NodeKind`.
8. **Design** — in Pencil, add the node's variant to
   `WorkflowNodeComponentsSection` and its drawer to
   `WorkflowConfigurationSection` (see [pencil.md](../_reference/pencil.md)).
9. **Designer and monitor** — `newNode` in `web/src/lib/workflows.ts`,
   icon and label in `step-node.tsx`, the form in `node-drawer.tsx`, the
   run view in `step-drawer.tsx`. Use implement-react-flow-editor.
10. **Tests** — see Validation.
11. **Docs** — the node list in `docs/architecture.md` "Project workflows".

## Architectural constraints

- The engine alone decides the next step. A step type may report outputs
  and an outcome; it never names the next step except through a declared
  `handover` edge.
- Graph data is never code: a condition is a `Predicate` (data) or a `cel`
  expression (a string, evaluated against step outputs), never arbitrary code.
- Steps that touch the pull request are exclusive: never on a parallel
  branch.
- Do not add a kind the planner treats specially unless the existing kinds
  cannot express it; a system action is cheaper than a node kind.
- Never change how a published version behaves: a run pins its version, so
  a semantic change to an existing kind must stay compatible with graphs
  already stored.

## Validation

- `src/workflow/validate/tests.rs`: a valid graph using the step passes;
  each new rule rejects its bad graph with a readable message.
- `src/workflow/plan/tests.rs`: the transitions it introduces.
- `src/lifecycle/graph/tests.rs`: a run through the step with the scripted
  agent and in-memory forge reaches the expected terminal; a restart in the
  middle re-runs it.
- `src/web/tests/workflows.rs`: a draft with the step saves, validates and
  publishes.
- `web/src/lib/workflows.test.ts`: `newNode`, `toFlow`/`fromFlow` round
  trip, `quickIssues`.
- `make check` and `make web-check` ([validation.md](../_reference/validation.md)).
- In the running page: add the node, connect it, publish, start a run, and
  watch it in the monitor.

## Deliverables

Model, validator, executor, API types, designer and monitor support, Pencil
frames, tests at each layer, and the architecture doc line.

## References

- [engine-model.md](../_reference/engine-model.md),
  [conventions.md](../_reference/conventions.md)
- Skills: create-step-executor, implement-react-flow-editor,
  implement-feature-tests, document-feature
