//! Schema changes after the first one.
//!
//! The base `SCHEMA` only creates what is missing, which cannot change an
//! existing table. Each later change is a migration, applied once in order;
//! `PRAGMA user_version` counts the ones a database already has.

use crate::workflow::{builtin, model::Graph};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

/// Migration `n` (from 1) is `MIGRATIONS[n - 1]`. Never edit a migration
/// that shipped: add another.
pub(super) const MIGRATIONS: &[&str] = &[
    WORKFLOWS,
    CONFIGURATION,
    SESSION_COSTS,
    CRON,
    TICKET_KINDS,
    TICKET_VERSION,
    ACCOUNT_PROJECTS,
    MCP_SERVERS,
    PROFILE_REASONING,
    SESSION_TOTALS,
    COMMENT_CURSORS,
];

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

/// Cost of each agent session, one row per turn.
const SESSION_COSTS: &str = "
CREATE TABLE session_costs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ticket_id INTEGER REFERENCES tickets (id),
    repo TEXT NOT NULL,
    runtime TEXT NOT NULL,
    agent_profile TEXT,
    model TEXT,
    input_tokens INTEGER,
    output_tokens INTEGER,
    cache_tokens INTEGER,
    cost_usd REAL,
    turns INTEGER,
    duration_secs INTEGER NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX session_costs_ticket ON session_costs (ticket_id);
CREATE INDEX session_costs_repo ON session_costs (repo, created_at);
";

/// Periodic jobs and their execution logs.
const CRON: &str = "
CREATE TABLE cron_jobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    schedule TEXT NOT NULL,
    type TEXT NOT NULL CHECK (type IN ('shell', 'session', 'workflow')),
    config TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE cron_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id INTEGER NOT NULL REFERENCES cron_jobs (id),
    started_at TEXT NOT NULL,
    finished_at TEXT,
    exit_code INTEGER,
    stdout TEXT,
    stderr TEXT
);
CREATE INDEX cron_logs_job ON cron_logs (job_id, started_at);
";

/// What each ticket's number names (`Kind`), in a column and in the
/// ticket's data. An adopted pull request has its own number as
/// `pr_number`, and a Jira issue has a key. The other tickets stay NULL
/// until `Store::settle_kinds` gives them their project's kind.
const TICKET_KINDS: &str = "
ALTER TABLE tickets ADD COLUMN kind TEXT;
UPDATE tickets SET kind = 'pull_request'
    WHERE json_extract(data, '$.origin') = 'adopted'
    AND json_extract(data, '$.pr_number') = number;
UPDATE tickets SET kind = 'jira'
    WHERE kind IS NULL AND json_extract(data, '$.key') IS NOT NULL;
UPDATE tickets SET data = json_set(data, '$.kind', kind) WHERE kind IS NOT NULL;
";

/// The version of each ticket row, counted up by every save: a save of a
/// copy read at an older version is refused (see `Store::save`).
const TICKET_VERSION: &str = "
ALTER TABLE tickets ADD COLUMN version INTEGER NOT NULL DEFAULT 0;
";

/// The projects an account may run on. An account without rows may run on
/// any project, unless the project takes only its own accounts. `account`
/// is a stored account's id or a runtime's `default:<runtime>`.
const ACCOUNT_PROJECTS: &str = "
CREATE TABLE account_projects (
    account TEXT NOT NULL,
    repo TEXT NOT NULL COLLATE NOCASE,
    PRIMARY KEY (account, repo)
);
";

/// MCP servers, the roles that make them available, and the profiles that
/// add one or switch a role's off, for every project (`''`) or one.
const MCP_SERVERS: &str = "
CREATE TABLE mcp_servers (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    catalog TEXT,
    data TEXT NOT NULL,
    last_test TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE role_mcp_servers (
    role_id TEXT NOT NULL REFERENCES roles (id),
    server_id TEXT NOT NULL REFERENCES mcp_servers (id),
    PRIMARY KEY (role_id, server_id)
);
CREATE TABLE profile_mcp_servers (
    profile_id TEXT NOT NULL REFERENCES profiles (id),
    server_id TEXT NOT NULL REFERENCES mcp_servers (id),
    project TEXT NOT NULL DEFAULT '' COLLATE NOCASE,
    active INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (profile_id, server_id, project)
);
";

/// How hard a profile's model thinks: its reasoning effort, next to the
/// model. A profile saved before this reads as NULL (none).
const PROFILE_REASONING: &str = "
ALTER TABLE profiles ADD COLUMN reasoning_effort TEXT;
";

/// The session a cost row belongs to and the running totals the CLI
/// reported for it, so that a resumed turn records only its own share.
/// Rows saved before this have no session.
const SESSION_TOTALS: &str = "
ALTER TABLE session_costs ADD COLUMN session_id TEXT;
ALTER TABLE session_costs ADD COLUMN session_cost_usd REAL;
ALTER TABLE session_costs ADD COLUMN session_api_ms INTEGER;
CREATE INDEX session_costs_session ON session_costs (session_id);
";

/// How far a blocked ticket has read its reviewers' comments on the issue
/// (`Store::comment_cursor`), kept apart from the ticket row: taking a
/// comment must neither move the ticket's `blocked_at`, which is the
/// worktree retention clock, nor count up its version. A cursor counts only
/// for the block it was written in (`blocked_at`); `at` is the newest
/// comment taken and `ids` (a JSON array) the comments taken at that time,
/// since several can share the same second.
const COMMENT_CURSORS: &str = "
CREATE TABLE comment_cursors (
    ticket_id INTEGER PRIMARY KEY REFERENCES tickets (id),
    blocked_at TEXT NOT NULL,
    at TEXT NOT NULL,
    ids TEXT NOT NULL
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
    add_default_plan_step(conn)?;
    Ok(())
}

/// Give the built-in Default workflow its plan step (#29), once, in a database
/// that still has the unedited pre-plan Default. A project that changed the
/// Default is left alone, and so are runs in flight, which keep their version.
/// Idempotent: a Default that already has the plan step is left as it is.
fn add_default_plan_step(conn: &Connection) -> Result<()> {
    // No published Default yet: a new database seeds the plan step as version 1.
    let Some(current) = latest_default_graph(conn)? else {
        return Ok(());
    };
    if current == builtin::default_graph() {
        return Ok(()); // Already has the plan step.
    }
    if current != builtin::default_graph_v1() {
        crate::scheduler::log("the Default workflow was edited: its plan step (#29) was not added");
        return Ok(());
    }
    publish_default_plan_step(conn)
}

/// The graph of the Default workflow's latest published version, if any.
fn latest_default_graph(conn: &Connection) -> Result<Option<Graph>> {
    let graph: Option<String> = conn
        .query_row(
            "SELECT graph FROM workflow_versions
             WHERE workflow_id = ?1 AND published_at IS NOT NULL
             ORDER BY version DESC LIMIT 1",
            [builtin::DEFAULT_ID],
            |r| r.get(0),
        )
        .optional()?;
    graph
        .map(|g| serde_json::from_str(&g).context("corrupt Default workflow graph"))
        .transpose()
}

/// Insert and publish a new Default version with the plan step.
fn publish_default_plan_step(conn: &Connection) -> Result<()> {
    let next: i64 = conn.query_row(
        "SELECT MAX(version) + 1 FROM workflow_versions WHERE workflow_id = ?1",
        [builtin::DEFAULT_ID],
        |r| r.get(0),
    )?;
    let at = crate::db::now();
    let graph = serde_json::to_string(&builtin::default_graph())?;
    conn.execute(
        "INSERT INTO workflow_versions (workflow_id, version, graph, issues, note,
         created_at, updated_at, published_at) VALUES (?1, ?2, ?3, '[]', ?4, ?5, ?5, ?5)",
        params![builtin::DEFAULT_ID, next, graph, "Built in: plan step", at],
    )?;
    conn.execute(
        "UPDATE workflows SET updated_at = ?2 WHERE id = ?1",
        params![builtin::DEFAULT_ID, at],
    )?;
    crate::scheduler::log(&format!(
        "added the plan step to the Default workflow as version {next}"
    ));
    Ok(())
}

#[cfg(test)]
/// How many migrations exist: the version of an up-to-date database.
pub const fn latest() -> usize {
    MIGRATIONS.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Store;

    /// A database at version 9 with one ticket and one cost row.
    fn version_9(path: &std::path::Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(super::super::SCHEMA).unwrap();
        for sql in &MIGRATIONS[..9] {
            conn.execute_batch(sql).unwrap();
        }
        conn.execute_batch("PRAGMA user_version = 9;").unwrap();
        conn.execute(
            "INSERT INTO tickets (repo, number, state, data, created_at, updated_at)
             VALUES ('me/a', 1, 'QUEUED', '{}', 'x', 'x')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_costs (ticket_id, repo, runtime, cost_usd,
                                        duration_secs, created_at)
             VALUES (1, 'me/a', 'claude', 0.5, 12, 'x')",
            [],
        )
        .unwrap();
    }

    #[test]
    fn keeps_cost_rows_from_before_session_totals() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        version_9(&path);
        let store = Store::open(&path).unwrap();
        let costs = store.ticket_costs(1).unwrap();
        assert_eq!(
            costs.iter().map(|c| c.cost_usd).collect::<Vec<_>>(),
            [Some(0.5)]
        );
        let session: Option<String> = store
            .with(|c| Ok(c.query_row("SELECT session_id FROM session_costs", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(session, None);
    }

    /// A database with just the two tables the plan-step migration touches,
    /// and the built-in Default workflow row.
    fn setup() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE workflows (id TEXT PRIMARY KEY, repo TEXT NOT NULL DEFAULT '',
                name TEXT, description TEXT, builtin INTEGER, archived INTEGER,
                created_at TEXT, updated_at TEXT);
             CREATE TABLE workflow_versions (workflow_id TEXT, version INTEGER, graph TEXT,
                issues TEXT, note TEXT, created_at TEXT, updated_at TEXT, published_at TEXT,
                PRIMARY KEY (workflow_id, version));",
        )
        .unwrap();
        c.execute(
            "INSERT INTO workflows (id, name, description, builtin, archived, created_at, updated_at)
             VALUES (?1, ?2, ?3, 1, 0, 't', 't')",
            params![builtin::DEFAULT_ID, builtin::DEFAULT_NAME, builtin::DEFAULT_DESCRIPTION],
        )
        .unwrap();
        c
    }

    fn insert(c: &Connection, version: i64, graph: &Graph, published: bool) {
        let at = if published { Some("t") } else { None };
        c.execute(
            "INSERT INTO workflow_versions (workflow_id, version, graph, issues, note,
             created_at, updated_at, published_at) VALUES (?1, ?2, ?3, '[]', '', 't', 't', ?4)",
            params![
                builtin::DEFAULT_ID,
                version,
                serde_json::to_string(graph).unwrap(),
                at
            ],
        )
        .unwrap();
    }

    /// The published versions, as (version, graph), newest first.
    fn published(c: &Connection) -> Vec<(i64, Graph)> {
        let mut stmt = c
            .prepare(
                "SELECT version, graph FROM workflow_versions
                 WHERE workflow_id = ?1 AND published_at IS NOT NULL ORDER BY version DESC",
            )
            .unwrap();
        let rows = stmt
            .query_map([builtin::DEFAULT_ID], |r| {
                let graph: String = r.get(1)?;
                Ok((r.get::<_, i64>(0)?, serde_json::from_str(&graph).unwrap()))
            })
            .unwrap();
        rows.map(Result::unwrap).collect()
    }

    #[test]
    fn an_unedited_default_gets_version_2() {
        let c = setup();
        insert(&c, 1, &builtin::default_graph_v1(), true);
        add_default_plan_step(&c).unwrap();
        add_default_plan_step(&c).unwrap(); // idempotent
        let versions = published(&c);
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0].0, 2);
        assert_eq!(versions[0].1, builtin::default_graph());
        // The note names the change.
        let note: String = c
            .query_row(
                "SELECT note FROM workflow_versions WHERE workflow_id = ?1 AND version = 2",
                [builtin::DEFAULT_ID],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(note, "Built in: plan step");
    }

    #[test]
    fn an_edited_default_is_left_alone() {
        let c = setup();
        let mut edited = builtin::default_graph_v1();
        edited.start = "run_checks".into();
        insert(&c, 1, &edited, true);
        add_default_plan_step(&c).unwrap();
        let versions = published(&c);
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].1, edited);
    }

    #[test]
    fn a_default_that_already_has_the_plan_step_is_untouched() {
        let c = setup();
        insert(&c, 1, &builtin::default_graph(), true);
        add_default_plan_step(&c).unwrap();
        assert_eq!(published(&c).len(), 1);
    }

    #[test]
    fn no_published_default_is_a_no_op() {
        let c = setup();
        add_default_plan_step(&c).unwrap();
        assert!(published(&c).is_empty());
    }
}
