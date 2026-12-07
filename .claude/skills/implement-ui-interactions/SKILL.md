---
name: implement-ui-interactions
description: Implement real interactions in the Amaru Light web page — buttons and contextual actions, dialogs and drawers, forms with TanStack Form and validation, confirmations for destructive actions, mutations with TanStack Query, optimistic or pending states, toasts and inline errors, keyboard and focus — so every visible control has a defined, working outcome. Use when wiring controls on a designed screen or fixing controls that do nothing or give no feedback. Not for designing the screen (use create-ui) or the workflow canvas specifics (use implement-react-flow-editor).
---

# Implement UI interactions

## Purpose

Nothing on the page is decorative. Each control does what its Pencil
DocNote says, shows that it is working, reports success or failure, and is
disabled (with a reason) when it cannot act.

## Context and prerequisites

- The screen's Pencil frame and DocNote ([pencil.md](../_reference/pencil.md)).
- `docs/design-system/guidelines.md`: which button variant, forms,
  dialogs, tables, states, destructive flows.
- Code: `web/src/components/ui/` (`dialog`, `alert-dialog`, `sheet`,
  `dropdown-menu`, `toast`), `components/app/confirm-button.tsx`,
  `components/app/page.tsx` (`EmptyState`, `ErrorState`); forms with
  `@tanstack/react-form` (see `features/agents/role-dialog.tsx`,
  `account-dialog.tsx`, `features/settings/settings-page.tsx`); API errors
  as `ApiError` from `web/src/lib/api/client.ts`.

## Procedure

1. **Inventory** every control in the frame: trigger, outcome, enabled
   condition, pending state, success feedback, error feedback, what data
   refreshes. Anything without an outcome is removed or specified.
2. **Mutations** — `useMutation` calling `api.*`; on success invalidate
   the query keys that show the changed data (key factories in
   `queries.ts`, `workflow-queries.ts`); on error show the server's
   `error` message.
3. **Pending** — disable the trigger and show progress while the request
   runs; prevent double submits.
4. **Feedback** — a toast for actions whose result is not visible on the
   page; inline field errors for form validation (422 messages mapped to
   fields when possible); `ErrorState` for failed loads.
5. **Destructive actions** — a `destructive` outline trigger opening an
   `AlertDialog` (or `ConfirmButton`) that names what will happen; the
   solid destructive action is inside the dialog.
6. **Forms** — TanStack Form with typed values; validate on the client
   what is cheap and certain; the server stays authoritative. Submit with
   Enter; Escape closes the dialog; focus the first field on open and
   return focus to the trigger on close.
7. **Contextual actions** — menus and row actions show only actions valid
   for the item's state (for example, Unblock only for blocked tickets),
   mirroring what the API allows.
8. **Keyboard and a11y** — every action reachable by keyboard; icon-only
   buttons labelled; dialogs trap focus (radix does).

## Architectural constraints

- No control that calls nothing, and no `TODO` handlers in shipped code.
- The UI never decides lifecycle rules on its own; it shows what the API
  allows and reports what it refuses.
- No new state library; server state in TanStack Query, local state in
  React.
- Every request that changes something goes through `api` so it carries
  `X-Amaru-Action` and the token.

## Validation

- Logic (mapping errors, deciding available actions) tested in
  `web/src/lib/*.test.ts`.
- In the running page, for each control: success, server error (stop the
  daemon or send invalid input), pending, disabled; keyboard only.
- `make web-check`.

## Deliverables

Wired controls matching the DocNote, tests for their logic, and a checklist
of controls exercised in the PR description.

## References

- Skills: create-ui, implement-api, implement-react-flow-editor
