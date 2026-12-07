---
name: extend-design-system
description: Extend Amaru Light's design foundations — colour, typography, spacing, radius, shadow and motion tokens, semantic tokens, component variants and sizes — keeping design/amaru-light.pen as the source of truth and web/src/styles/foundations.css, index.css and docs/design-system/ in step. Use when a screen needs a token, variant or visual rule that does not exist, or when fixing an inconsistency recorded in docs/design-system/audit.md. Not for a new component (use create-ui-component).
---

# Extend the design system

## Purpose

Grow the foundations deliberately: one token or variant added everywhere it
lives, used consistently, documented once.

## Context and prerequisites

- [pencil.md](../_reference/pencil.md).
- Token sources: `web/src/styles/foundations.css` is a copy of the Amaru
  website's foundations (`../website/app/styles/foundations.css`) and
  holds the light and dark values, including semantic tokens such as
  `--success`, `--warning`, `--info`, and their Tailwind `--color-*`
  mappings; `web/src/styles/index.css` holds the app's own additions.
  React Flow is themed in `web/src/features/workflows/canvas.css`. Read
  both files before adding anything.
- Docs: `docs/design-system/tokens.md`, `components.md`, `guidelines.md`,
  `principles.md`, `audit.md`. The README explains Observed / Inferred /
  Recommended statements.
- Pencil: tokens are variables with light and dark values; components
  live in sections 03 and 09–17.

## Procedure

1. **Justify** the change: which screen needs it, why no existing token
   or variant works. Check `audit.md` for a recorded direction.
2. **Decide the level**: a foundation or semantic token in
   `foundations.css` (shared with the website — change it there first or
   record the divergence), an app-only token in `index.css`, or a
   component variant.
3. **Pencil first**: add or change the variable (light and dark) or the
   component variant; update the token specimen and any component that
   should use it.
4. **Code**: add the CSS variable and Tailwind mapping, or the `cva`
   variant. Replace literal values it supersedes in touched code.
5. **Docs**: `tokens.md` or `components.md` with an Observed reference to
   the code; `guidelines.md` if it changes which component to use; strike
   the item from `audit.md` if it fixes one.
6. **Check consistency**: search for other uses that should switch to the
   new token; list the rest as follow-ups.

## Architectural constraints

- Pencil, CSS and docs change together; never one alone.
- Do not fork the website's foundation values silently.
- Semantic names (what it means), not visual names (what it looks like).
- Both themes always.

## Validation

- `make web-check`.
- The running page in light and dark shows the token where intended;
  contrast is readable (WCAG AA for text).
- Pencil and code agree for every place the token is used.

## Deliverables

Pencil variables/variants, CSS/variant code, updated docs, follow-up list.

## References

- `docs/design-system/README.md`
- Skills: create-ui-component, create-ui
