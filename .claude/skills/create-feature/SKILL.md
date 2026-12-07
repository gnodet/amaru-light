---
name: create-feature
description: Deliver a complete Amaru Light feature end to end — requirement analysis, investigation of existing code, architecture impact, acceptance criteria, plan, Pencil-first UI design, backend (Rust daemon, store, API), frontend (React page), tests, docs and final validation — delegating each part to the specialised skill. Use when an issue or request spans more than one layer (e.g. a new setting with an API and a page, or a workflow capability with UI). Not for single-layer changes that a specialised skill covers on its own.
---

# Create a feature

## Purpose

Orchestrate a feature through the order that keeps Amaru consistent:
understand, design, build backend then frontend, prove, document. This
skill decides the order and the handoffs; the specialised skills hold the
details.

## Context and prerequisites

- [conventions.md](../_reference/conventions.md),
  [validation.md](../_reference/validation.md),
  [engine-model.md](../_reference/engine-model.md) if the lifecycle or
  workflows are involved, [pencil.md](../_reference/pencil.md) if there is
  UI.
- A branch off `main` (or the branch the user names); never commit to
  `main`.

## Procedure

1. **Analyze** — run analyze-requirement. Do not write code until the
   scope, acceptance criteria and affected files are written down.
2. **Architecture impact** — if the change adds a module, a table, a new
   kind of step, a contract field or crosses a boundary in
   `docs/architecture.md`, run review-architecture on the plan and agree
   it with the user.
3. **Plan** — an ordered list of slices, each one compiling and tested on
   its own: settings → store → domain/lifecycle → API → web types and
   queries → UI → docs. Name the skill for each slice.
4. **Design UI first** — any new or changed screen, component or
   interaction goes through create-ui / create-ui-component /
   extend-design-system in Pencil before code.
5. **Backend** — create-database-change, implement-api, and the workflow
   or agent skills (create-workflow-step, create-step-executor,
   implement-execution-contract, create-agent-adapter, add-setting,
   edit-agent-prompt) as they apply.
6. **Frontend** — implement against the Pencil frames with create-ui,
   implement-ui-interactions and implement-react-flow-editor. Keep
   `web/src/lib/api/*types.ts` in step with the Rust structs.
7. **Tests** — implement-feature-tests: one test per acceptance criterion
   at the lowest layer that can show it, plus an end-to-end path through
   the lifecycle when the feature changes how tickets move.
8. **Docs** — document-feature: `docs/architecture.md`,
   `docs/development.md`, `docs/design-system/`, examples.
9. **Validate** — the gates in [validation.md](../_reference/validation.md),
   the running page against Pencil, then review-code on the full diff.
10. **Commit** in slices with Conventional Commit subjects; open the pull
    request only when the user asks, with screenshots attached (not
    committed) for UI changes.

## Architectural constraints

- No implementation before the existing code for the area has been read.
- One concern per slice; do not mix refactors into feature commits.
- No speculative abstractions: build what the acceptance criteria need.
- Keep compatibility of stored data, settings files and prompt overrides
  unless the user agreed to break it (Amaru Light is alpha, but say so).

## Validation

- Each acceptance criterion maps to a test or a recorded manual check.
- `make check` and `make web-check` pass (and clippy in the pinned
  toolchain for large async changes).
- The UI matches Pencil; every control does what its DocNote says.

## Deliverables

The analysis, the plan, Pencil frames (for UI), the code in slices with
tests, updated docs, and a summary with validation results and known
limitations.

## References

- Skills: analyze-requirement, review-architecture, create-ui,
  implement-api, create-database-change, implement-feature-tests,
  document-feature, review-code
