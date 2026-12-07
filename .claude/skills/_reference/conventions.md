# Code conventions

How code is written in this repository, from the code itself. Build, test
and CI commands are in [validation.md](validation.md); the layout is in
[docs/architecture.md](../../../docs/architecture.md#modules).

## Rust

- **Lints** (`Cargo.toml` `[workspace.lints]`, `clippy.toml`): no `unwrap`,
  `expect`, `panic` or `unsafe` outside tests; functions under 30 lines;
  at most 5 arguments and 2 bool parameters; no `std::thread::sleep` or
  `spawn` (use tokio); futures under 4096 bytes and stack frames under
  16384 bytes. Long async calls are wrapped in `Box::pin(...)` to keep
  frames small, as in `src/lifecycle/graph/system.rs`.
- **Errors**: `anyhow::Result` with `.context(...)`/`with_context`.
  A blocked ticket is `lifecycle::blocked("reason")`; the reason is posted
  on the issue, so write it for a person.
- **Typed data**: every settings and model struct is
  `#[serde(deny_unknown_fields)]`, usually with `#[serde(default)]`.
  Enums are `rename_all = "snake_case"`. A struct with a `#[serde(flatten)]`
  field cannot deny unknown fields; the flattened kind's struct does it
  (see `Node` in `src/workflow/model.rs`).
- **Specs and records**: input is a `*Spec` with a `clean()` that trims and
  checks limits (`RoleSpec::clean`, `WorkflowSpec::clean`); the stored item
  is a separate struct with ids and times.
- **Doc comments** say what a thing is for, in plain sentences. Module
  headers (`//!`) explain the module's role and its rules.
- **Tests** live next to the code: `mod tests;` in a sibling `tests.rs`
  or a `tests/` directory. Shared doubles are in `src/testing.rs`.

## Store (SQLite, `src/db.rs`, `src/db/`)

- `SCHEMA` in `src/db.rs` only creates what is missing. Every later change
  is a migration in `src/db/migrate.rs` (`MIGRATIONS`), applied once and
  counted by `PRAGMA user_version`. Never edit a migration that shipped:
  add another.
- Store methods are grouped per area in `src/db/<area>.rs` as
  `impl Store`. A change that must be atomic runs in one transaction.
- Times are RFC 3339 strings from `db::now()`. Structured columns hold
  JSON (`tickets.data`, `workflow_versions.graph`, `step_runs.outcome`).
- Events: `Store::event(ticket, KIND, payload)` and, for runs,
  `Store::run_event(ticket, (run, step), KIND, payload)`. Kinds are
  `SCREAMING_SNAKE_CASE`; the web page reads them (`web/src/lib/events.ts`).

## Web API (axum, `src/web/`)

- One module per area with `pub(super) fn routes() -> Router<Web>`, merged
  in `src/web/mod.rs`. Handlers return `ApiResult<T>`
  (`Result<Json<T>, ApiError>`).
- Errors are `{"error": "..."}`: 404 via `not_found(kind, id)`, 422 for
  invalid input (`ApiError::rejected`, `cleaned(spec.clean())`), 409 for
  conflicts (`InUse` or a local `conflict(...)`), 500 for anything else.
- Every request but `GET` must carry `X-Amaru-Action`; with
  `AMARU_WEB_TOKEN` set, every API request needs `Authorization: Bearer`.
  Do not weaken `guard` in `src/web/mod.rs`.
- Request bodies are `#[serde(deny_unknown_fields)]` structs.
- Shared actions (anything the CLI can also do) go in `src/actions.rs`,
  not in a handler.

## Web page (`web/`)

- React 19, TypeScript, TanStack Router (file routes in `web/src/routes/`,
  `routeTree.gen.ts` generated), Query, Table and Form, Tailwind v4,
  shadcn primitives on `radix-ui` (`web/src/components/ui/`), lucide icons,
  React Flow (`@xyflow/react`) for workflows.
- Layers: `components/ui` (primitives), `components/app` (app composites),
  `features/<area>` (pages and their parts), `lib` (pure logic, API client,
  queries), `routes` (thin route files that render a feature page).
- API types are hand-written in `web/src/lib/api/types.ts` and
  `workflow-types.ts`; keep them in step with the Rust structs. Queries and
  mutations live in `queries.ts` / `workflow-queries.ts` with key factories
  (`wfKeys`).
- Tokens only: colours, spacing and radii come from
  `web/src/styles/foundations.css` and `index.css`, never literal values.
  The rules are in [docs/design-system/](../../../docs/design-system/README.md).
- The daemon sends a strict content security policy: no inline scripts or
  styles; React Flow's stylesheet is imported from the bundle.
- Unit tests are Vitest files next to pure logic (`web/src/lib/*.test.ts`).
  Keep logic that needs testing out of components.

## Writing

- Docs, prompts, comments and UI text use short, plain sentences, present
  tense, no marketing words. Match the surrounding text.
- Commit subjects follow Conventional Commits in plain English
  (`feat: wait for a dependency instead of blocking on it`).
- Prompts in `prompts/` are compiled into the binary; `{{name}}`
  placeholders are filled by `src/prompts.rs`.
