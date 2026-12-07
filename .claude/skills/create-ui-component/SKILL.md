---
name: create-ui-component
description: Create a reusable React component for the Amaru Light web page, designed first as a Pencil component — anatomy, variants, sizes, states, accessibility, responsive behaviour, tokens, composition — then built as a shadcn/radix primitive in web/src/components/ui, an app composite in components/app, or a feature part, with tests for its logic. Use when a screen needs a component that does not exist and cannot be a variant of one that does. Not for whole pages (use create-ui) or new tokens (use extend-design-system).
---

# Create a UI component

## Purpose

Add a component once, in the design system, so every screen can use it the
same way. Check first that it does not already exist.

## Context and prerequisites

- [pencil.md](../_reference/pencil.md), [conventions.md](../_reference/conventions.md).
- `docs/design-system/components.md` (every primitive and composite),
  `guidelines.md`, `tokens.md`, `principles.md`, `audit.md` (known
  inconsistencies to avoid repeating).
- Code layers: `web/src/components/ui/` (shadcn `new-york` primitives on
  `radix-ui`, variants with `class-variance-authority`, `cn` from
  `web/src/lib/utils.ts`), `web/src/components/app/` (app composites:
  `page.tsx`, `confirm-button.tsx`, `state-badge.tsx`...),
  `web/src/features/<area>/` (parts used by one area).

## Procedure

1. **Search** `components.md`, `components/ui`, `components/app` and the
   Pencil component sections for something close. If a variant of an
   existing component works, use extend-design-system instead.
2. **Choose the layer**: generic primitive (`ui`), app-wide composite
   (`app`), or one area (`features/<area>`). Do not put feature logic in
   `ui`.
3. **Design in Pencil** as a `...Component` with variants for each
   variant × size × state (default, hover, focus, active, disabled,
   loading, error, selected), light and dark, using token variables only.
   Add a DocNote: anatomy, props, when to use and not, accessibility.
4. **Build** — typed props, variants via `cva`, `className` merged with
   `cn`, `asChild` where it must render a link, forwarding refs/props as
   the shadcn primitives do. Use radix for behaviour (focus traps, menus,
   dialogs) instead of writing it.
5. **Accessibility** — semantic element, label (`aria-label` for icon-only
   buttons), visible focus ring from tokens, keyboard operation, `role`
   and `aria-*` states, colour not the only signal.
6. **Responsive** — define how it behaves in narrow layouts (wraps,
   truncates with a title, collapses).
7. **Use it** in the screen that needed it, replacing ad-hoc markup.
8. **Document** — add it to `docs/design-system/components.md`.

## Architectural constraints

- Tokens only; no hex values or arbitrary pixel sizes where a token exists.
- One component per concern; no "god" props bags.
- No new UI library; build on `radix-ui` and existing primitives.
- Keep components pure; data fetching stays in pages or hooks.

## Validation

- Vitest tests for any non-trivial logic, extracted to `web/src/lib/`.
- `make web-check`.
- In the running page: each variant and state, keyboard only, dark theme,
  narrow width; compare with the Pencil component.

## Deliverables

Pencil component with DocNote, the React component, its first use, the
components doc entry, tests for logic.

## References

- Skills: extend-design-system, create-ui, implement-ui-interactions
