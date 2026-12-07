---
name: analyze-requirement
description: Turn an Amaru Light GitHub issue, discussion or request into a structured understanding — scope, non-goals, acceptance criteria, assumptions, open questions, affected modules and risks — grounded in the code as it is. Use before planning or implementing any non-trivial change, or when asked to analyze, scope or estimate an issue. Not for writing the code (use create-feature or a specialised skill) or for reviewing a finished change (use review-code).
---

# Analyze a requirement

## Purpose

Know what is being asked and what it touches before anything is designed or
written. The output is short and specific enough that another engineer, or
the next skill, can act on it without re-reading the issue thread.

## Context and prerequisites

- The source: `gh issue view <n> --comments`, linked pull requests and
  issues (`depends on #N`, `blocked by #N`), discussions, Pencil frames.
- The code map: `docs/architecture.md` (components, modules, lifecycle,
  project workflows), [engine-model.md](../_reference/engine-model.md),
  `docs/design-system/information-architecture.md` for UI areas.
- Product limits from `docs/architecture.md` "Goals and non-goals": one
  person, no team features, no auto-merge, no agent SDKs.

## Procedure

1. **Restate** the request in two or three sentences: who needs what, and
   why.
2. **Find what exists.** Search for the nouns and verbs of the request
   (`grep -rn`, route files, API handlers, store methods, prompts, Pencil
   sections). Record each relevant file with one line on what it does
   today. Note behaviour that already covers part of the request.
3. **Map the impact** by layer: settings, store and migrations, lifecycle
   or engine, agent drivers and prompts, forge, API, web page, Pencil and
   design-system docs, user docs, CI and packaging.
4. **Check the principles** each layer must keep (engine owns lifecycle,
   typed config, store-before-side-effect, Pencil first, every stop
   explained). Flag a request that conflicts with a non-goal.
5. **Write acceptance criteria** as observable behaviour: "Given ...,
   when ..., then ..." or a checklist a test or a person can verify. Cover
   the failure and restart paths, not only the happy path.
6. **Separate** assumptions (you chose a reasonable default) from open
   questions (only a person can answer). Keep questions to the ones that
   change the design.
7. **List risks**: compatibility (stored JSON, settings files, prompt
   overrides, API clients), migrations, security (tokens, untrusted text),
   and size.
8. **Suggest the slices** and the skills for each (implement-api,
   create-database-change, create-ui, ...).

## Architectural constraints

- Ground every statement in a file you read; mark inferences as such.
- Do not design the solution in detail here; note options only where they
  change scope.
- Do not invent features the code does not have; say "not implemented".

## Validation

- Every acceptance criterion is testable.
- Every affected layer lists at least one concrete file.
- Open questions are answerable with a choice, not "what do you want?".

## Deliverables

A short analysis (in the conversation, an issue comment or the PR body):

```markdown
## Summary
## What exists today        (file — role)
## Scope / Out of scope
## Acceptance criteria
## Impact by layer
## Assumptions
## Open questions
## Risks
## Proposed slices and skills
```

## References

- Skills: create-feature, review-architecture, cross-project-workflow
