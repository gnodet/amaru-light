---
name: implement-execution-contract
description: Define or change the contract between Amaru Light's engine and the agent that runs a step — the step Contract (objective, scope, constraints, artifacts, criteria, stop, handover), declared outputs, the prompt that carries them (prompts/step.md, step_challenge.md) and the result file the agent writes (.amaru/result.json, contract 2 in src/contract.rs) with its validation and challenges. Use when adding a contract field, a result field, an outcome rule or a challenge. Not for driving a new CLI (use create-agent-adapter).
---

# Implement the execution contract

## Purpose

The contract is how the engine gives an agent autonomy without giving it
the lifecycle. The step says what to achieve and where its boundaries are;
the agent decides how; the result file says how it ended in a shape the
engine can check. Nothing is read from prose.

## Context and prerequisites

- [engine-model.md](../_reference/engine-model.md) "Two result contracts".
- Definition side: `Contract`, `Field`, `AgentStep` in
  `src/workflow/model.rs`; contract fields rendered by `contract_vars`,
  outputs by `outputs_shape`, handover text by `handover_text`
  (`src/lifecycle/graph/agent.rs`).
- Prompt side: `prompts/step.md`, `prompts/step_challenge.md`,
  `contract::INSTRUCTIONS_V2`, `Prompts::render_step` /
  `with_step_contract` (`src/prompts.rs`).
- Result side: `StepReport`, `read_step`, `StepReport::legacy`
  (`src/contract.rs`); judging: `step_error`, `kind_of`, `outcome` and
  `challenge` in `agent.rs`, `objection` for blockers.
- The legacy pipeline's `Report` / `INSTRUCTIONS` is a separate contract;
  change it only when the pipeline needs it.

## Procedure

1. **Write the rule in one sentence** — what the agent may decide, what it
   must report, and what the engine does with it. If the engine would have
   to read prose to act, change the design: add a typed field instead.
2. **Definition** — add the field to `Contract` or `AgentStep` with a
   default, so stored versions still parse. Add validation rules in
   `src/workflow/validate.rs` if a value can be wrong.
3. **Prompt** — render it through a `{{placeholder}}` in `prompts/step.md`
   (empty when unset, as `line`/`list` do). Keep the prompt's tone:
   short, direct, telling the agent it owns the how.
4. **Result** — add the field to `StepReport` with `serde(default)` and to
   the JSON shape in `INSTRUCTIONS_V2`. Keep `deny_unknown_fields`.
   Bumping `"contract"` is a breaking change for every installation: avoid
   it unless the old shape cannot be read.
5. **Judging** — extend `step_error` for anything the engine must refuse;
   the agent gets `step_challenge` (up to `MAX_CHALLENGES`) with the reason
   before the step fails. Map the report to an `Outcome` in `outcome`.
6. **Recording** — the outcome is stored on the step run as JSON; expose
   it in `web/src/lib/api/workflow-types.ts` and the step drawer if a
   person should see it.
7. **Override note** — installations can override prompts by name; say in
   the commit and docs when a placeholder was added, since an old override
   will not render it.

## Architectural constraints

- The agent never reports the next step, run status, or anything the
  daemon does (push, pull request, merge, labels). The instructions say so
  explicitly; keep that text.
- Autonomy inside scope: the contract lists boundaries and criteria, not
  steps. Do not add fields that micromanage the implementation.
- Blocking is for a person's action only (`decision`, `access`,
  `external`, `unsafe`); anything the daemon or the agent can handle is
  challenged.
- Required outputs are only required for `completed`.

## Validation

- `src/contract.rs` tests: the new field parses, defaults, and an unknown
  field is still rejected.
- `src/lifecycle/graph/tests.rs`: a report missing or misusing the field is
  challenged, then fails the step
  (`an_output_still_missing_after_the_challenges_fails_the_step` is the
  pattern); a correct one advances. Assert the rendered prompt.
- `src/prompts.rs` tests if rendering changed.
- `make check` ([validation.md](../_reference/validation.md)).

## Deliverables

Model, prompt, result and judging changes with tests; the result file
description in `docs/architecture.md` and the step drawer updated when they
show the field.

## References

- Skills: implement-handover, define-agent-capabilities, edit-agent-prompt
