//! Schema changes after the first one.
//!
//! The base `SCHEMA` only creates what is missing, which cannot change an
//! existing table. Each later change is a migration, applied once in order;
//! `PRAGMA user_version` counts the ones a database already has.

use anyhow::{Context, Result};
use rusqlite::Connection;

/// Migration `n` (from 1) is `MIGRATIONS[n - 1]`. Never edit a migration
/// that shipped: add another.
const MIGRATIONS: &[&str] = &[WORKFLOWS, CONFIGURATION];

/// Project workflows: definitions, versions, runs, steps and the people
/// they wait for.
const WORKFLOWS: &str = "
CREATE TABLE workflows (
    id TEXT PRIMARY KEY,
    repo TEXT NOT NULL DEFAULT '',
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    builtin INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE workflow_versions (
    workflow_id TEXT NOT NULL REFERENCES workflows (id),
    version INTEGER NOT NULL,
    graph TEXT NOT NULL,
    issues TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    published_at TEXT,
    PRIMARY KEY (workflow_id, version)
);
CREATE TABLE project_workflows (
    repo TEXT NOT NULL COLLATE NOCASE,
    label TEXT NOT NULL DEFAULT '',
    workflow_id TEXT NOT NULL REFERENCES workflows (id),
    PRIMARY KEY (repo, label)
);
CREATE TABLE workflow_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ticket_id INTEGER NOT NULL REFERENCES tickets (id),
    workflow_id TEXT NOT NULL REFERENCES workflows (id),
    version INTEGER NOT NULL,
    status TEXT NOT NULL,
    error TEXT,
    started_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    finished_at TEXT
);
CREATE UNIQUE INDEX workflow_runs_active ON workflow_runs (ticket_id)
    WHERE status IN ('running', 'suspended');
CREATE INDEX workflow_runs_workflow ON workflow_runs (workflow_id, id);
CREATE TABLE step_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id INTEGER NOT NULL REFERENCES workflow_runs (id),
    node_id TEXT NOT NULL,
    visit INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    status TEXT NOT NULL,
    outcome TEXT,
    from_step INTEGER REFERENCES step_runs (id),
    agent TEXT,
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT,
    UNIQUE (run_id, node_id, visit, attempt)
);
CREATE TABLE interventions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id INTEGER NOT NULL REFERENCES workflow_runs (id),
    step_id INTEGER NOT NULL REFERENCES step_runs (id),
    kind TEXT NOT NULL,
    request TEXT NOT NULL,
    status TEXT NOT NULL,
    response TEXT,
    responded_by TEXT,
    created_at TEXT NOT NULL,
    responded_at TEXT
);
CREATE INDEX interventions_run ON interventions (run_id, status);
ALTER TABLE events ADD COLUMN run_id INTEGER;
ALTER TABLE events ADD COLUMN step_id INTEGER;
";

/// Settings changed on the web page: runtimes, projects, daemon-wide values
/// (the policy and the setup state) and secrets. What the daemon file
/// declares is never stored here.
const CONFIGURATION: &str = "
CREATE TABLE runtimes (
    name TEXT PRIMARY KEY,
    data TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE projects (
    repo TEXT PRIMARY KEY COLLATE NOCASE,
    data TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE secrets (
    name TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    set_at TEXT NOT NULL
);
";

/// Bring the schema up to date.
pub fn migrate(conn: &Connection) -> Result<()> {
    let applied: usize = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(applied) {
        let version = index + 1;
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql)
            .with_context(|| format!("database migration {version}"))?;
        tx.execute_batch(&format!("PRAGMA user_version = {version};"))?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
/// How many migrations exist: the version of an up-to-date database.
pub const fn latest() -> usize {
    MIGRATIONS.len()
}
