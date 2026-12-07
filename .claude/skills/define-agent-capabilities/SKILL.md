---
name: define-agent-capabilities
description: Define what an Amaru Light agent may do — file and command access, tools and CLI permission flags, resources it gets, approvals, autonomy boundaries and what it must report instead of doing — while keeping lifecycle authority with the engine. Use when changing what agents are allowed or told to do, adding a permission or autonomy rule, or reviewing whether an agent is over- or under-constrained. Not for creating the role record itself (use create-agent-role).
---

# Define agent capabilities

## Purpose

Give agents enough autonomy to finish their work without a person, and no
authority over the lifecycle. Two separate things:

| Implementation autonomy (the agent's) | Lifecycle authority (the engine's) |
| --- | --- |
| Reading and changing code in its worktree, running builds and tests, choosing the approach, making assumptions and listing them, committing on its branch | Claiming tickets, the next step, run and step status, pushing, pull requests, labels, comments on issues, merging (never), retries, blocking |

## Context and prerequisites

- Where capabilities are expressed today:
  - **Told** to the agent: `prompts/role.md` (owns / never does), the
    result instructions in `src/contract.rs`, the role's `files`,
    `commands`, `capabilities`, `constraints`, `approvals`
    (`access_line` and `role_prompt` in `src/agents.rs`), a step's
    `contract.scope`/`constraints`/`stop`.
  - **Enforced** by the daemon: only files listed in the result are
    committed and pushed (`src/lifecycle/scope.rs`); pushes only to
    branches it created; blocks the daemon can handle are challenged
    (`objection`); reports that do not fit a step are challenged
    (`step_error`); time budgets and idle timeouts; the prompt guard on
    untrusted text (`src/guard.rs`).
  - **Configured** per runtime: CLI flags and env in the daemon file
    (`AgentSettings.args`, e.g. a permission mode), accounts in separate
    config directories.
- Worktrees are not a sandbox: the agent and checks run as the daemon
  user. Real isolation is the container or VM.

## Procedure

1. State the capability as: who may do what, where, and what happens
   when the agent needs more.
2. Choose the layer:
   - a rule the agent must follow → role or step contract text;
   - a rule that must hold even if the agent ignores it → daemon
     enforcement (validation, challenge, scope check), with a test;
   - a tool permission of the CLI → the runtime's `args`/`env`, documented
     in `examples/daemon.yaml`.
3. For each boundary, define what the agent reports when it reaches it:
   a `blocker` kind (`decision`, `access`, `external`, `unsafe`), an
   essential question, or a `handover`. Never "stop and wait silently".
4. Remove needless stops: if a reasonable default exists, the agent takes
   it and lists it in `assumptions`.
5. Keep the precedence the agent is told in `src/lifecycle/profile.rs`:
   Amaru's rules, the role, the project's resources, the repository's
   AGENTS.md/CLAUDE.md, the runtime's user-wide file.

## Architectural constraints

- No capability may let an agent push, open or merge pull requests, change
  issues, switch branches or pick the next step.
- Do not present told-only rules as security. If a rule matters for
  safety, enforce it in the daemon or document the container requirement.
- Read-only roles (`files: read_only`) still write `.amaru/result.json`.
- Untrusted text (issues, review comments, other repositories) passes the
  prompt guard before an agent reads it.

## Validation

- Enforcement changes: tests in `src/lifecycle/tests.rs` or
  `src/lifecycle/graph/tests.rs` with the scripted agent trying the
  forbidden thing (the `tamper` script mode is the pattern) and the daemon
  refusing or undoing it.
- Told-only changes: assert the rendered prompt contains the rule.
- `make check`.

## Deliverables

The rule at the right layer, its test, and the docs that state it
(`docs/architecture.md` principles, the role page help text, or the
example daemon file).

## References

- [engine-model.md](../_reference/engine-model.md) "Who owns what"
- Skills: create-agent-role, implement-execution-contract,
  debug-agent-execution
