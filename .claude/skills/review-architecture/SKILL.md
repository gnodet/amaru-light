---
name: review-architecture
description: Evaluate a proposed or finished Amaru Light change for architectural fit — module responsibilities and boundaries, engine versus executor versus agent authority, definition versus execution, coupling, new abstractions, data and contract compatibility, product non-goals — and produce a decision with risks and alternatives. Use before building anything that adds a module, table, step kind, contract field, driver or cross-boundary flow, or when asked "does this design fit?". Not for line-level code review (use review-code).
---

# Review architecture

## Purpose

Keep Amaru Light small, deterministic and explainable as it grows. Catch
a wrong boundary before it is code.

## Context and prerequisites

- `docs/architecture.md`: goals and non-goals, principles, components,
  modules, lifecycle, project workflows, runtime and safety.
- [engine-model.md](../_reference/engine-model.md),
  [conventions.md](../_reference/conventions.md).
- The proposal or diff, and the analysis (analyze-requirement) if any.

## Procedure

Answer each question with evidence from the code:

1. **Goals** — does it serve one person running unattended? Does it touch
   a non-goal (team features, auto-merge, agent SDKs, a general-purpose
   workflow engine)?
2. **Placement** — which module owns it, per the Modules table? Does a
   module now do two jobs, or does a job now live in two modules?
3. **Authority** — does lifecycle state still change only in the engine
   and store? Does any agent, executor, handler or UI decide what happens
   next?
4. **Definition vs execution** — can a running run be affected by an edit?
   Is anything versioned that should be, and pinned when used?
5. **Determinism and restarts** — is each transition stored before its
   side effect? Are side effects idempotent? Is the planner still pure?
6. **Contracts** — do result files, prompts, settings, API shapes or
   stored JSON change? Are old values still accepted? Are installations'
   prompt overrides affected?
7. **Coupling and abstraction** — is a new trait, layer or generic
   justified by two real uses today? Could an existing type carry it?
8. **Safety** — tokens, untrusted text through the guard, pushes only to
   the daemon's branches, the agent's permissions.
9. **Operability** — is every stop explained on the ticket? Can an
   operator see and recover it from the page or CLI?
10. **Cost** — worker slots, polling, tokens per ticket.

## Architectural constraints

- Judge against the documented architecture; when the change should alter
  it, say so explicitly and require the doc update.
- Prefer the smallest design that meets the acceptance criteria.

## Validation

- Every finding cites a file or doc section.
- Each risk has a mitigation or an explicit acceptance.

## Deliverables

```markdown
## Decision: approve | approve with changes | redesign
## Fit (what aligns, with references)
## Problems (severity, evidence, suggested change)
## Compatibility and migration
## Alternatives considered
## Required doc updates
```

## References

- Skills: analyze-requirement, review-code, cross-project-workflow
