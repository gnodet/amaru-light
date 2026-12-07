---
name: implement-api
description: Add or change an endpoint of Amaru Light's JSON API (axum, src/web/) — routes, request and response shapes, validation, the token and action-header guard, error statuses, shared actions, store calls, the matching TypeScript types and TanStack Query hooks, and tests. Use when the web page or CLI needs new data or a new action from the daemon. Not for the store schema itself (use create-database-change) or the page that calls it (use create-ui).
---

# Implement an API endpoint

## Purpose

Expose daemon behaviour to the web page safely and consistently: same
errors, same guard, same shapes on both sides, and the rules living in the
domain, not in the handler.

## Context and prerequisites

- [conventions.md](../_reference/conventions.md) "Web API" and "Web page".
- Router: `src/web/mod.rs` (`router`, `guard`, `ACTION_HEADER`,
  `TOKEN_ENV`). Errors: `ApiError`, `ApiResult`, `rejected` in
  `src/web/api.rs`; `not_found`, `cleaned` in `src/web/roles.rs`.
- The closest existing module to copy: `src/web/workflows.rs` (CRUD,
  versions, runs, interventions), `roles.rs` / `profiles.rs` (specs with
  `clean`), `api.rs` (tickets and actions).
- Client: `web/src/lib/api/client.ts` (`api.get/post/...`, adds the
  token and `X-Amaru-Action`), types in `types.ts` / `workflow-types.ts`,
  hooks in `queries.ts` / `workflow-queries.ts`.

## Procedure

1. **Shape** — choose the path under `/api/<area>` following the existing
   nouns, the method (GET reads; POST actions; PUT replace; PATCH partial;
   DELETE), the body struct (`#[serde(deny_unknown_fields)]`) and the
   response (the stored record, or a view struct with `Serialize`).
2. **Rules in the domain** — validate input with a `*Spec::clean()` or a
   domain function, not inline in the handler. If the CLI can do the same
   thing, put it in `src/actions.rs` and call it from both.
3. **Errors** — 404 `not_found`, 422 `rejected`/`unprocessable` for
   invalid input with a message a person can act on, 409 for conflicts
   (`InUse`, or a state that forbids the action), 500 only for real
   failures (via `?` on `anyhow`).
4. **Handler** — `async fn` taking `State<Web>`, `Path`, `Query`, `Json`;
   return `ApiResult<T>`. Bound list sizes (`MAX_RUNS` is the pattern).
   Register the route in the area's `routes()`; register a new module in
   `src/web/mod.rs`.
5. **Security** — never bypass `guard`; never return secrets (tokens,
   account credentials); paths from the client never reach the filesystem
   unchecked.
6. **Client** — add the TypeScript type mirroring the Rust struct exactly
   (field names, optionality, snake_case enums), a query key, and a
   `queryOptions` or `useMutation` that invalidates the right keys.
7. **Docs** — the API list in `docs/architecture.md` (Modules, `web/`) if
   a new area appears.

## Architectural constraints

- Handlers do not hold business rules or touch run state directly; they
  call the store, `lifecycle::*` or `actions::*`.
- Changes to tickets go through the same actions as the CLI.
- No new auth scheme; the token and the action header are the model.
- Keep the TS and Rust shapes identical; there is no code generation.

## Validation

- Tests in `src/web/tests.rs` or `src/web/tests/<area>.rs`: success, each
  error status, missing action header (403), token required (401) when
  set, unknown body field (422).
- Frontend: a Vitest test for any pure mapping in `web/src/lib/`.
- `make check`, `make web-check`; call the endpoint from the running page.

## Deliverables

Route, handler, domain/action changes, TS types and hooks, tests, docs.

## References

- Skills: create-database-change, implement-feature-tests, create-ui
