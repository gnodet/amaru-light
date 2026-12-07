---
name: create-database-change
description: Change Amaru Light's SQLite store safely — new tables, columns, indexes or JSON fields, migrations in src/db/migrate.rs counted by PRAGMA user_version, Store methods in src/db/<area>.rs, transactions, compatibility with existing databases and stored JSON, and tests. Use whenever data the daemon keeps changes shape. Not for in-memory types that are never stored, or for settings files (use add-setting).
---

# Create a database change

## Purpose

The daemon resumes everything from its database after a restart, on
machines that already have data. A schema change must apply once, in
order, on any existing database, and old rows must still read.

## Context and prerequisites

- [conventions.md](../_reference/conventions.md) "Store".
- `src/db.rs`: `SCHEMA` (base tables, `CREATE ... IF NOT EXISTS`),
  `Store`, `now()`, `event`.
- `src/db/migrate.rs`: `MIGRATIONS`, `migrate`, `latest()`.
- Area modules: `src/db/workflows.rs`, `src/db/agents.rs`,
  `src/db/page.rs` and their `tests` modules.
- Stored JSON: `tickets.data` (the `Ticket` struct), workflow graphs,
  step outcomes, intervention requests. Their Rust types are the schema.

## Procedure

1. **Pick the form of the change.**
   - New field on a JSON-stored struct (`Ticket`, `Graph`, `Outcome`):
     no migration; add it with `#[serde(default)]` (and
     `skip_serializing_if` when absent should stay absent). Old rows must
     deserialize — test it with a JSON literal from before the change.
   - New table, column or index: a migration.
2. **Write the migration** as a new `const` and append it to
   `MIGRATIONS`. Never edit or reorder a migration that shipped. SQLite
   limits: `ALTER TABLE` can add a column but not change one; to change a
   column, create a new table, copy, drop, rename — in the same migration.
   New `NOT NULL` columns need a `DEFAULT`.
3. **Constraints** — foreign keys to the owning row, `UNIQUE` and partial
   unique indexes for invariants the code relies on
   (`workflow_runs_active` is the pattern), indexes for the queries you
   add.
4. **Store methods** — in the area's `impl Store`, mapping rows with a
   `*_row` function. Multi-statement changes run in one transaction
   (`unchecked_transaction` / `transaction`). Return domain types, not
   rows.
5. **Write before the side effect** — the caller saves the new state
   before acting on it, so a restart resumes correctly.
6. **Expose** the data through the API only via the domain types (see
   implement-api).

## Architectural constraints

- `SCHEMA` is only for tables that existed before migrations started;
  new tables go in a migration.
- No destructive migration (dropping data) without the user's approval and
  a note in the release.
- Times are RFC 3339 strings; ids are `INTEGER PRIMARY KEY AUTOINCREMENT`
  or text ids from `free_id`-style helpers, as the area already does.
- Do not hold the connection lock across `await`.

## Validation

- A test that opens a database at the previous `user_version` with
  representative rows, migrates, and reads them back through the store.
- Area store tests for each new method, including transaction rollback
  on failure.
- Old JSON literals deserialize into the new types.
- `make check`.

## Deliverables

Migration, store methods, type changes with defaults, and tests.

## References

- Skills: implement-api, implement-feature-tests, prepare-release (a
  migration is release-note material)
