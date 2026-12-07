---
name: cross-project-workflow
description: Design and implement Amaru Light work that spans several projects or repositories — coordinating runs, cross-project dependencies, handing work and artifacts from one project to another by immutable commit SHA, validation feedback between projects, and the history that ties them together. Use when a request needs one project's ticket or workflow to wait for, feed, or validate another's. Not for dependencies between issues of one repository (already handled by "depends on #N" and stacked branches) or for a single project's workflow (use define-workflow).
---

# Cross-project workflow

## Purpose

Amaru Light runs one ticket of one project at a time; a workflow run
belongs to one ticket. Work across projects is **not implemented yet**.
This skill makes sure such work starts from what exists, keeps the engine
as the single owner of the lifecycle, and is decided before it is coded.

## Context and prerequisites

What exists today (verify before relying on it):

- `tickets_from` (`src/settings.rs`): a project that takes its issues from
  another repository, such as a tests repository for a library.
- Issue dependencies: `depends on #N` / `blocked by #N` in an issue body
  (`body_dependencies`, `src/forge/mod.rs`) and the `WAITING` state
  (`src/scheduler/intake.rs`): a ticket waits until its dependency has a
  pull request, and can stack its branch on it (`Ticket::stacked_on`).
  These are within one repository.
- Check results are saved per commit, and runs pin a workflow version: the
  model for immutable references.
- Workflows can be scoped to one repository or shared by all
  (`workflows.repo`, empty for every project).

Not in the code: project groups, runs spanning tickets, a run waiting on a
run in another project, artifact transfer between worktrees. Read
[engine-model.md](../_reference/engine-model.md) "What does not exist yet".

## Procedure

1. **Analyze first** with analyze-requirement. Write down which projects,
   which direction work flows, what crosses the boundary (a commit, a
   release, a report), and who decides that the downstream work may start.
2. **Try the existing primitives.** Many cases are a `tickets_from`
   project plus issue dependencies, or a workflow step whose contract names
   the other repository's ref as context. Prefer that to new machinery.
3. **If new machinery is needed, write the decision** (review-architecture)
   covering:
   - **Ownership.** One engine owns the global lifecycle. A coordinating
     record (for example a run group) links child runs; each child run
     stays a normal ticket-bound run on its own project's pinned workflow
     version. No child run drives another directly.
   - **References.** Everything that crosses projects is immutable: a
     commit SHA, a tag, a published workflow version — never a branch name
     or "latest".
   - **Dependencies.** Waiting is a state the scheduler polls, like
     `WAITING`, not a blocked worker slot. Cycles are refused.
   - **Handover.** The receiving project's step gets the reason, context,
     SHA and artifacts as structured data in its prompt, as an in-run
     handover does (implement-handover).
   - **Feedback.** Validation results from a downstream project come back
     as a structured outcome on the coordinating record, and the upstream
     ticket reacts through its own workflow edges.
   - **History.** Events carry ids for the coordinating record, so the
     monitor can show the whole chain.
   - **Safety.** The bot token's reach; never pushing to branches the
     daemon did not create; the prompt guard on text from other
     repositories.
4. Get the decision approved by the user before coding.
5. Implement in slices: store (create-database-change), engine and
   scheduler (create-step-executor), API (implement-api), UI (create-ui),
   each with tests.

## Architectural constraints

- No global workflow engine beyond the existing one; the architecture's
  non-goals still hold (one person, no multi-tenancy, no auto-merge).
- A project's workflow definitions stay its own; coordination references
  them by id and version.
- The engine, not an agent, decides when downstream work starts.
- Do not assume a monorepo or shared worktree: each project has its own
  mirror and worktrees (`src/worktree.rs`).

## Validation

- The decision names every item in step 3 or says why it does not apply.
- Tests with two projects backed by local Git remotes (`src/testing.rs`):
  the downstream run starts only after the upstream SHA exists, gets that
  SHA, and its result reaches the upstream ticket. A restart in the middle
  keeps the link.
- `make check`, `make web-check`.

## Deliverables

A written decision (in the pull request and `docs/architecture.md`), then
the implementation in slices, each with tests and docs.

## References

- `docs/architecture.md` "Goals and non-goals", "Runtime and safety"
- Skills: analyze-requirement, review-architecture, implement-handover,
  create-database-change
