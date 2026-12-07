---
name: create-agent-role
description: Create or change an Amaru Light agent role — its responsibilities, outcomes, decision boundaries, instructions, capabilities, file and command access, approvals and evaluation — and the profile that makes it concrete with a runtime, model, account and resources. Use when asked for a new specialised agent (e.g. a security reviewer), to change a built-in role, or to change how a role is stored, rendered or pinned. Not for what a role is allowed to do at run time (use define-agent-capabilities) or for a new CLI (use create-agent-adapter).
---

# Create an agent role

## Purpose

A role says what a specialised coding agent owns and how it works; a
profile binds the role to a runtime, model, account and resources. Roles
are data in the daemon's database, edited from the Agents pages. A role
must fit the execution contract: it shapes how the agent works inside a
step, never who owns the lifecycle.

## Context and prerequisites

- `src/agents.rs`: `RoleSpec` (fields and limits, `clean`), `Role`,
  `BUILT_IN_ROLES`, `ResourceKind` (`skill`, `instructions`, `playbook`,
  `knowledge`), `ProfileSpec`, `active_resources`, `role_prompt`.
- `src/lifecycle/profile.rs`: what a profile adds to a turn (role and
  instructions/playbooks in the prompt, skills/knowledge as files in
  `.amaru/context/`) and the precedence the agent is told.
- `prompts/role.md`: the daemon's own rules for every agent; these take
  precedence over a role.
- Store: `src/db/agents.rs`. API: `/api/roles`, `/api/resources`,
  `/api/profiles` (`src/web/roles.rs`, `profiles.rs`). UI:
  `web/src/features/agents/`.

## Procedure

Decide first which of these the request is:

**A. A role as data** (the usual case: an operator wants a new agent).

1. Write the `RoleSpec`: name, a one-line description, responsibilities,
   expected outcomes, decision boundaries (what it decides alone), what it
   must ask approval for, constraints, `files` (`read_only` or
   `read_write`), `commands` (`none`, `project_checks`, `any`) and the
   evaluation lists. Keep instructions about *how this role works*; put
   project facts in a knowledge resource and procedures in a playbook.
2. Link resources (`PUT /api/roles/{id}/resources`) and create a profile
   with a runtime, model and account.
3. Use the profile as a step's agent (`profile:<id>`) or a project's agent.

**B. A change to roles in code** (a field, a built-in role, rendering).

1. Add the field to `RoleSpec` with a default and to `lists_mut`/`clean`
   if it is a list; render it in `role_prompt`.
2. A new built-in role goes in `BUILT_IN_ROLES`; existing databases get it
   only if seeding handles it — check `src/db/agents.rs` before assuming.
3. Store changes follow create-database-change. Keep the session pin:
   a running session keeps the role text it started with
   (`SessionPin`, `PROFILE_APPLIED` event).
4. Update `web/src/lib/api/types.ts` and the role page tabs; design them
   in Pencil first (create-ui).

## Architectural constraints

- A role cannot widen what `prompts/role.md` and the result contract
  forbid (pushing, pull requests, merging, changing issues, choosing the
  next step). Text that tries to is a bug.
- `files` and `commands` are told to the agent; they are not a sandbox
  (see define-agent-capabilities).
- Built-in roles can be edited, not deleted. Something still used is
  refused with `InUse` (409).
- Do not duplicate a repository's AGENTS.md or CLAUDE.md in a role.

## Validation

- For A: the role and profile save; a ticket or step run under the profile
  emits `PROFILE_APPLIED` with the role and resource versions; the turn's
  prompt starts with the role (check the event payload or the scripted
  agent's recorded prompt in tests).
- For B: tests in `src/agents/tests.rs` (cleaning, rendering),
  `src/db/agents/tests.rs` (store), `src/web/tests.rs` (API), and
  `src/lifecycle/tests.rs` for the prompt and the pin; `make check`,
  `make web-check`.

## Deliverables

For A, the role, its resources and profile. For B, the code with tests and
`docs/architecture.md` updated where it describes roles and profiles.

## References

- `docs/architecture.md` "Modules" (`agents.rs`, `lifecycle/profile.rs`)
- Skills: define-agent-capabilities, implement-execution-contract
