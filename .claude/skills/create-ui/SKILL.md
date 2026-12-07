---
name: create-ui
description: Create a new page or complete user experience in the Amaru Light web interface, Pencil first — requirements, existing routes and components, design in design/amaru-light.pen with a DocNote of routes, rules and interactions, review, then TanStack Router route, feature page, API wiring, and validation of the running page against the design in light, dark and narrow layouts. Use for a new screen, tab, or flow across screens. Not for a single reusable component (use create-ui-component) or token/variant changes (use extend-design-system).
---

# Create UI

## Purpose

Every screen in Amaru Light exists in Pencil before it exists in code, and
the code matches it. This skill takes a requirement to a working, tested
page that reuses the design system.

## Context and prerequisites

- [pencil.md](../_reference/pencil.md) — mandatory; stop if the Pencil MCP
  tools are unavailable.
- [conventions.md](../_reference/conventions.md) "Web page".
- `docs/design-system/`: `navigation.md` (routes and navigation),
  `information-architecture.md`, `guidelines.md` (which component when,
  forms, tables, dialogs, states), `components.md`, `tokens.md`.
- Code: `web/src/routes/` (file routes, `projects_.$owner.$name.*` for
  project tabs), `web/src/features/<area>/`, `components/app/page.tsx`
  (`Page`, `EmptyState`, `ErrorState`), `components/app/nav.ts`,
  `features/projects/project-tabs.tsx`.

## Procedure

1. **Understand** — the requirement and acceptance criteria
   (analyze-requirement if not done). Who uses the page, what they decide
   or do there, what data it shows.
2. **Inspect** — existing routes and features that are close; the API
   endpoints that serve the data (or note which must be added: implement-api).
3. **Foundations** — pick the page template, components and tokens from
   the Pencil foundations and `components.md`. If something is missing,
   decide whether it is a new component (create-ui-component) or a variant
   (extend-design-system).
4. **Design in Pencil** — the page in its section (instance of
   `AppShellTemplate`, main slot replaced), all states (loading, empty,
   error, populated, long content, disabled actions, destructive confirm),
   the dark variant when the area has one, and a narrow layout.
5. **Document** — a `PageDocNote` beside the page: route and params,
   navigation entry, data and polling, business rules, and for every
   control: what it does, when it is disabled, what feedback follows.
6. **Review the design** with the user before coding new UI; record
   decisions they make.
7. **Implement** — route file in `web/src/routes/` that renders a page
   component in `web/src/features/<area>/`; data through query options in
   `web/src/lib/api/*queries.ts`; logic in `web/src/lib/` with tests; only
   existing tokens and components. Add the navigation entry the design
   shows.
8. **Integrate** — real API calls, mutation invalidation, errors shown
   with `ErrorState` or a toast as the guidelines say.
9. **Validate against Pencil** — run the page (daemon + `make web-dev`),
   compare with each frame and state; fix the code or the design so they
   agree.
10. **Test** — implement-ui-interactions for every control; keyboard and
    focus; light/dark; narrow width.
11. **Docs** — `docs/design-system/navigation.md` and
    `information-architecture.md` when routes or areas changed.

## Architectural constraints

- No screen without its Pencil frame and DocNote.
- No literal colours, sizes or one-off components when a token or
  component exists.
- Hash routing via TanStack Router; no new router or state library.
- No inline scripts or styles (the daemon's CSP).
- Every visible control works or is not shown.

## Validation

- `make web-check` passes.
- Screenshots of each state, compared side by side with the Pencil export;
  attached to the PR, never committed.
- Every DocNote interaction exercised in the running page.

## Deliverables

Pencil page + DocNote, route, feature page, queries, lib tests, updated
design-system docs, screenshots for the PR.

## References

- Skills: create-ui-component, implement-ui-interactions,
  extend-design-system, implement-api
