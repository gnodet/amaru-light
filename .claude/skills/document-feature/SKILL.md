---
name: document-feature
description: Write or update Amaru Light's documentation so it matches the code — docs/architecture.md (principles, components, modules, lifecycle, workflows), docs/development.md, docs/releasing.md, docs/design-system/, README, examples/*.yaml, prompts and code doc comments — in the repository's plain style. Use after a change alters behaviour, settings, API, contracts, UI or workflows, or when docs are found stale. Not for user documentation on the Amaru website, which lives in another repository (note what it needs instead).
---

# Document a feature

## Purpose

Docs here describe how Amaru Light is built and operated *as it is*. A
reader should be able to trust a sentence without checking the code.

## Context and prerequisites

| Doc | Holds |
| --- | --- |
| `README.md` | What it is, quick start, links |
| `docs/architecture.md` | Goals, principles, components, agent drivers, ticket lifecycle, project workflows, runtime and safety, modules |
| `docs/development.md` | Build, check, tests, local run, web page, prompts, CI |
| `docs/releasing.md` | Channels, versions, releases |
| `docs/design-system/*` | Tokens, components, principles, IA, navigation, guidelines, audit (Observed / Inferred / Recommended) |
| `docs/coding-bot*.md` | The project's own bot |
| `examples/daemon.yaml`, `examples/project.yaml` | Every setting, loaded by tests |
| `.claude/skills/` | These skills and their references |

User documentation (install, use, operate, reference) is on the Amaru
website, in another repository.

## Procedure

1. **List what changed** for a reader: behaviour, settings, API, events,
   contracts, UI, commands.
2. **Find every doc** that mentions it: search the docs and examples for
   the old names and the area.
3. **Update in place** — change the existing sentence or table row rather
   than adding a new section. Keep tables as tables.
4. **Write plainly** — short sentences, present tense, the code's own
   names in backticks, file paths relative to the repository root. No
   marketing, no future promises; say "not implemented" where relevant.
5. **Design-system docs** — mark statements Observed (with `file:line`),
   Inferred or Recommended, as their README says.
6. **Examples** — every new setting gets an entry with a comment in the
   example YAML; the tests load these files.
7. **Skills** — if the change alters something a skill or
   `.claude/skills/_reference/` states, update it in the same change.
8. **Website** — list in the PR what the user docs need, for the website
   repository.

## Architectural constraints

- Docs never describe planned behaviour as existing.
- Do not duplicate long explanations across docs; link to the one place.
- Keep `docs/architecture.md` the single description of the design.

## Validation

- Every changed statement checked against the code.
- Links and paths resolve (`ls` each path; relative links from the doc's
  folder).
- `make check` (examples load).

## Deliverables

Updated docs and examples in the same pull request as the change, and a
note for the website when user docs are affected.

## References

- [conventions.md](../_reference/conventions.md) "Writing"
- Skills: create-feature, prepare-release
