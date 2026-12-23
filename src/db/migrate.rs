//! Schema changes after the first one.
//!
//! The base `SCHEMA` only creates what is missing, which cannot change an
//! existing table. Each later change is a migration, applied once in order;
//! `PRAGMA user_version` counts the ones a database already has.

use crate::workflow::{builtin, model::Graph};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

/// One schema change: either a batch of SQL, or a step that needs Rust (the
/// open-item index first cancels the duplicates it would refuse, with an
/// event for each, which plain SQL cannot).
enum Step {
    Sql(&'static str),
    OpenItemIndex,
    ReconcileLegacyDev,
}

/// Migration `n` (from 1) is `MIGRATIONS[n - 1]`. Never edit a migration
/// that shipped: add another.
const MIGRATIONS: &[Step] = &[
    Step::Sql(WORKFLOWS),
    Step::Sql(CONFIGURATION),
    Step::Sql(SESSION_COSTS),
    Step::Sql(CRON),
    Step::Sql(TICKET_KINDS),
    Step::Sql(TICKET_VERSION),
    Step::Sql(ACCOUNT_PROJECTS),
    Step::Sql(MCP_SERVERS),
    Step::Sql(PROFILE_REASONING),
    Step::Sql(TICKET_DATA),
    Step::OpenItemIndex,
    // The `dev` lineage shipped migrations 1..=11 in a different order and
    // left stores this branch cannot read: see `reconcile_legacy_dev`.
    Step::ReconcileLegacyDev,
    Step::Sql(SESSION_TOTALS),
    Step::Sql(COMMENT_CURSORS),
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

/// Move the goal-specific flat fields into a typed `data` sub-object, so
/// each goal carries only its own payload (see `ticket::TicketData`), and
/// store the goal once, as the tag of that payload: the flat `goal` key goes.
/// `fix_rounds` and `fork_point` stay flat fields: the check budget and the
/// rebase fork point are used whatever the goal. `COALESCE` on `goal` handles
/// tickets from before goals, which implement their issue.
const TICKET_DATA: &str = "
UPDATE tickets
SET data = json_set(
    json_remove(data, '$.adopt_mode', '$.awaiting_mode', '$.supersedes'),
    '$.data', json_object(
        'goal',          'implement',
        'adopt_mode',    json_extract(data, '$.adopt_mode'),
        'awaiting_mode', json_extract(data, '$.awaiting_mode'),
        'supersedes',    json_extract(data, '$.supersedes')
    )
)
WHERE json_extract(data, '$.data') IS NULL
  AND COALESCE(json_extract(data, '$.goal'), 'implement') != 'analyze';

UPDATE tickets
SET data = json_set(data, '$.data', json_object('goal', 'analyze'))
WHERE json_extract(data, '$.data') IS NULL
  AND json_extract(data, '$.goal') = 'analyze';

UPDATE tickets SET data = json_remove(data, '$.goal');
";

/// Bring the schema up to date.
pub fn migrate(conn: &Connection) -> Result<()> {
    migrate_to(conn, MIGRATIONS.len())
}

/// Apply the migrations up to version `last`.
pub(super) fn migrate_to(conn: &Connection, last: usize) -> Result<()> {
    let applied: usize = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (index, step) in MIGRATIONS.iter().enumerate().take(last).skip(applied) {
        let version = index + 1;
        let tx = conn.unchecked_transaction()?;
        let result = match step {
            Step::Sql(sql) => tx.execute_batch(sql).map_err(anyhow::Error::from),
            Step::OpenItemIndex => create_open_item_index(&tx),
            Step::ReconcileLegacyDev => reconcile_legacy_dev(&tx),
        };
        result.with_context(|| format!("database migration {version}"))?;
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

/// The partial unique index behind ticket uniqueness: at most one unfinished
/// ticket per `(repo, kind, number)`, whatever its goal. The `WHERE` matches
/// [`crate::ticket::State::is_terminal`], so a repository may claim an item
/// again once its earlier ticket is done or cancelled. It also closes the
/// check-then-insert race in `Store::insert`. Rows whose `kind` is still NULL
/// (before `Store::settle_kinds`) never collide: SQLite treats NULLs as
/// distinct in a unique index.
///
/// A store may already hold two unfinished tickets for one item (the race the
/// index closes). Refusing to migrate would stop the daemon from starting, so
/// the newest of them is kept and the others are cancelled first.
fn create_open_item_index(tx: &Connection) -> Result<()> {
    let terminal = crate::db::terminal_states();
    let shadowed = format!(
        "SELECT t.id, MAX(n.id) FROM tickets t JOIN tickets n
         ON n.repo = t.repo COLLATE NOCASE AND n.kind = t.kind AND n.number = t.number
         AND n.id > t.id AND n.state NOT IN ({terminal})
         WHERE t.state NOT IN ({terminal}) GROUP BY t.id"
    );
    cancel_shadowed(tx, &shadowed, [])?;
    tx.execute_batch(&format!(
        "CREATE UNIQUE INDEX tickets_open_item
         ON tickets (repo COLLATE NOCASE, kind, number)
         WHERE state NOT IN ({terminal});"
    ))?;
    Ok(())
}

/// Reconcile a store written by the `dev` lineage, which shipped the same
/// eleven migrations in a different order and so reaches `user_version = 11`
/// with a different schema. `migrate_to` skips what a store already counts,
/// so the mismatch is otherwise silent until a query hits it.
///
/// Every action is conditional: a store from this branch's own lineage is
/// already correct and must come through untouched, so this cannot be plain
/// SQL (`ALTER TABLE ... ADD COLUMN` on a column that is already there fails
/// the whole migration, and with it the daemon's start).
///
/// Four differences, and the legacy rows the first one leaves behind:
///
/// - `profiles.reasoning_effort` is missing: `dev` never reached the
///   migration that adds it, which here is 9.
/// - `tickets.goal` is an extra column, and `tickets_open_item` indexes it.
///   The typed payload keeps the goal in `data`, so the column is dead
///   weight and the index must key `(repo, kind, number)` like this
///   branch's.
/// - Tickets whose `kind` is `'discussion'`, from a design this branch does
///   not have: `Kind::try_from` refuses the value, so `decode` fails and
///   *every* store read with it. They are deleted with what hangs off them,
///   their spend kept by detaching it (`session_costs.ticket_id` is
///   nullable) so the cost history stays whole.
/// - The workflows those tickets ran, whose graphs use step kinds this
///   branch does not have: the same read failure, one table over.
fn reconcile_legacy_dev(tx: &Connection) -> Result<()> {
    if !has_column(tx, "profiles", "reasoning_effort")? {
        tx.execute_batch("ALTER TABLE profiles ADD COLUMN reasoning_effort TEXT;")?;
    }
    delete_legacy_discussions(tx)?;
    delete_unreadable_workflows(tx)?;
    if has_column(tx, "tickets", "goal")? {
        tx.execute_batch("DROP INDEX IF EXISTS tickets_open_item;")?;
        tx.execute_batch("ALTER TABLE tickets DROP COLUMN goal;")?;
        let terminal = crate::db::terminal_states();
        tx.execute_batch(&format!(
            "CREATE UNIQUE INDEX tickets_open_item
             ON tickets (repo COLLATE NOCASE, kind, number)
             WHERE state NOT IN ({terminal});"
        ))?;
    }
    Ok(())
}

/// Delete the workflows whose graph this branch cannot parse, and the rows
/// that reference them. The `dev` lineage shipped step kinds that are not
/// variants here (`await_guidance`), so `serde_json` refuses the graph and
/// every read of the workflow table fails with it -- which is every call
/// that lists agents, since a profile carries the workflows it may run.
///
/// Decided by parsing, not by a list of names: any graph that round-trips
/// into `Graph` stays, whatever wrote it, and a workflow this branch was
/// going to break on goes. Runs in flight on such a workflow are already
/// unreadable, so they go too; their tickets stay and fall back to the
/// Default pipeline.
fn delete_unreadable_workflows(tx: &Connection) -> Result<()> {
    let bad = unreadable_workflow_ids(tx)?;
    if bad.is_empty() {
        return Ok(());
    }
    for id in &bad {
        delete_workflow_row(tx, id)?;
    }
    crate::scheduler::log(&format!(
        "removed {} workflow(s) this version cannot read: {}",
        bad.len(),
        bad.join(", ")
    ));
    Ok(())
}

/// The ids of the workflows holding at least one version whose graph does
/// not deserialize, sorted and without repeats.
fn unreadable_workflow_ids(tx: &Connection) -> Result<Vec<String>> {
    let mut stmt = tx.prepare("SELECT workflow_id, graph FROM workflow_versions")?;
    let rows: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut bad: Vec<String> = rows
        .into_iter()
        .filter(|(_, graph)| serde_json::from_str::<Graph>(graph).is_err())
        .map(|(id, _)| id)
        .collect();
    bad.sort();
    bad.dedup();
    Ok(bad)
}

/// Delete one workflow and everything that references it, children first.
fn delete_workflow_row(tx: &Connection, id: &str) -> Result<()> {
    let runs = "SELECT id FROM workflow_runs WHERE workflow_id = ?1";
    tx.execute(
        &format!("DELETE FROM step_runs WHERE run_id IN ({runs})"),
        [id],
    )?;
    tx.execute(
        &format!("DELETE FROM interventions WHERE run_id IN ({runs})"),
        [id],
    )?;
    tx.execute("DELETE FROM workflow_runs WHERE workflow_id = ?1", [id])?;
    tx.execute("DELETE FROM project_workflows WHERE workflow_id = ?1", [id])?;
    tx.execute("DELETE FROM workflow_versions WHERE workflow_id = ?1", [id])?;
    tx.execute("DELETE FROM workflows WHERE id = ?1", [id])?;
    Ok(())
}

/// Whether `table` has `column`, asked of SQLite itself: the store's shape
/// depends on which lineage wrote it, not on its `user_version`.
fn has_column(c: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = c.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut names = stmt.query_map([], |r| r.get::<_, String>(1))?;
    Ok(names.any(|name| name.as_deref() == Ok(column)))
}

/// Delete the tickets whose `kind` this branch cannot parse, and the rows
/// that reference them: every foreign key to `tickets` is `NO ACTION`, so
/// the children go first. Their `session_costs` are kept and detached
/// instead, so what was spent stays in the totals.
fn delete_legacy_discussions(tx: &Connection) -> Result<()> {
    let ids: Vec<i64> = tx
        .prepare("SELECT id FROM tickets WHERE kind = 'discussion'")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if ids.is_empty() {
        return Ok(());
    }
    for id in &ids {
        delete_ticket_row(tx, *id)?;
    }
    crate::scheduler::log(&format!(
        "removed {} legacy discussion ticket(s) this version cannot read",
        ids.len()
    ));
    Ok(())
}

/// Delete one ticket and everything that references it, children first.
fn delete_ticket_row(tx: &Connection, id: i64) -> Result<()> {
    let runs = "SELECT id FROM workflow_runs WHERE ticket_id = ?1";
    tx.execute(
        &format!("DELETE FROM step_runs WHERE run_id IN ({runs})"),
        [id],
    )?;
    tx.execute(
        &format!("DELETE FROM interventions WHERE run_id IN ({runs})"),
        [id],
    )?;
    tx.execute("DELETE FROM workflow_runs WHERE ticket_id = ?1", [id])?;
    tx.execute("DELETE FROM guidance WHERE ticket_id = ?1", [id])?;
    tx.execute("DELETE FROM check_skips WHERE ticket_id = ?1", [id])?;
    tx.execute("DELETE FROM events WHERE ticket_id = ?1", [id])?;
    tx.execute(
        "UPDATE session_costs SET ticket_id = NULL WHERE ticket_id = ?1",
        [id],
    )?;
    tx.execute("DELETE FROM tickets WHERE id = ?1", [id])?;
    Ok(())
}

/// Cancel each unfinished ticket that `find` returns as `(id, kept)`, where
/// `kept` is the newer unfinished ticket of the same item that stays. Each one
/// gets a reason, a `CANCELLED` event and its active workflow run ended, as
/// `actions::cancel` would do. Returns how many were cancelled.
pub(super) fn cancel_shadowed(
    c: &Connection,
    find: &str,
    args: impl rusqlite::Params,
) -> Result<usize> {
    let pairs: Vec<(i64, i64)> = c
        .prepare(find)?
        .query_map(args, |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for &(id, kept) in &pairs {
        let reason = format!("Ticket {kept} works on the same item: only one may be unfinished.");
        cancel_ticket_row(c, id, &reason)?;
        let payload = serde_json::json!({ "by": "amaru", "reason": reason, "kept": kept });
        crate::db::insert_event(c, id, None, "CANCELLED", &payload)?;
        crate::scheduler::log(&format!("cancelled ticket {id}: {reason}"));
    }
    Ok(pairs.len())
}

/// Mark the ticket's row cancelled and end its active run, in SQL: the row may
/// predate the current `Ticket` shape, so it is not read into one.
fn cancel_ticket_row(c: &Connection, id: i64, reason: &str) -> Result<()> {
    let at = crate::db::now();
    let cancelled = crate::ticket::State::Cancelled.as_str();
    c.execute(
        "UPDATE tickets SET state = ?2, updated_at = ?4, version = version + 1,
         data = json_set(data, '$.state', ?2, '$.reason', ?3) WHERE id = ?1",
        params![id, cancelled, reason, at],
    )?;
    end_active_run(c, id, &at)
}

/// End the ticket's active workflow run as cancelled, as `Store::end_run`
/// does when a ticket is cancelled.
fn end_active_run(c: &Connection, id: i64, at: &str) -> Result<()> {
    let runs = "SELECT id FROM workflow_runs WHERE ticket_id = ?1
        AND status IN ('running', 'suspended')";
    c.execute(
        &format!(
            "UPDATE step_runs SET status = 'cancelled', finished_at = ?2
             WHERE run_id IN ({runs}) AND status IN ('pending', 'running', 'waiting')"
        ),
        params![id, at],
    )?;
    c.execute(
        &format!("UPDATE interventions SET status = 'cancelled' WHERE run_id IN ({runs}) AND status = 'open'"),
        [id],
    )?;
    c.execute(
        &format!(
            "UPDATE workflow_runs SET status = 'cancelled', error = ?3, updated_at = ?2,
             finished_at = ?2 WHERE id IN ({runs})"
        ),
        params![id, at, "the ticket is CANCELLED"],
    )?;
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
    use crate::ticket::{AdoptMode, Goal, State, Ticket, TicketData};

    /// The version just before the session totals.
    const BEFORE_SESSION_TOTALS: usize = 12;

    /// A database at that version with one ticket and one cost row.
    fn before_session_totals(path: &std::path::Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(crate::db::SCHEMA).unwrap();
        assert!(matches!(
            MIGRATIONS[BEFORE_SESSION_TOTALS],
            Step::Sql(SESSION_TOTALS)
        ));
        migrate_to(&conn, BEFORE_SESSION_TOTALS).unwrap();
        conn.execute(
            "INSERT INTO tickets (repo, number, state, data, created_at, updated_at)
             VALUES ('me/a', 1, 'QUEUED', ?1, 'x', 'x')",
            params![old_row(1, r#""number":1,"kind":"issue""#)],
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
        before_session_totals(&path);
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

    /// The fields every stored ticket has, besides the ones a test varies.
    const COMMON: &str = r#""reason":null,"branch":null,"base":null,"stacked_on":null,
        "worktree":null,"session_id":null,"review_rounds":0,"handled_feedback":[],
        "blocked_at":null,"state":"QUEUED","repo":"me/app","title":"t""#;

    /// A ticket row as a binary from before this change saved it.
    fn old_row(id: i64, fields: &str) -> String {
        format!(r#"{{"id":{id},{fields},{COMMON}}}"#)
    }

    /// A database with the base schema and these rows, from before every
    /// migration: `(number, data)` each.
    fn old_database(rows: &[(u64, &str)]) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(crate::db::SCHEMA).unwrap();
        for (number, data) in rows {
            conn.execute(
                "INSERT INTO tickets (repo, number, state, data, created_at, updated_at) \
                 VALUES ('me/app', ?1, 'QUEUED', ?2, '', '')",
                rusqlite::params![number, data],
            )
            .unwrap();
        }
        conn
    }

    /// The stored JSON of the ticket on `number`.
    fn json(conn: &Connection, number: u64) -> serde_json::Value {
        let data: String = conn
            .query_row(
                "SELECT data FROM tickets WHERE number = ?1",
                [number],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&data).unwrap()
    }

    /// Run every migration over old rows and read each ticket back.
    fn migrated(rows: &[(u64, &str)]) -> Vec<Ticket> {
        let conn = old_database(rows);
        migrate(&conn).unwrap();
        for (number, _) in rows {
            let json = json(&conn, *number);
            assert!(
                json.get("goal").is_none(),
                "the goal is stored once: {json}"
            );
        }
        rows.iter()
            .map(|(number, _)| serde_json::from_value(json(&conn, *number)).unwrap())
            .collect()
    }

    /// Old rows: a takeover of an adopted pull request, an implementation
    /// awaiting a mode, an analysis, and a ticket from before goals.
    const OLD_ROWS: [(u64, &str); 4] = [
        (
            42,
            r#""number":42,"origin":"adopted","goal":"implement","pr_number":42,
            "adopt_mode":"takeover","supersedes":42,"fix_rounds":2"#,
        ),
        (
            8,
            r#""number":8,"origin":"autonomous","goal":"implement","pr_number":null,
            "awaiting_mode":50,"fix_rounds":0"#,
        ),
        (
            7,
            r#""number":7,"origin":"manual","goal":"analyze","pr_number":null,"fix_rounds":0"#,
        ),
        (
            9,
            r#""number":9,"origin":"manual","pr_number":null,"fix_rounds":5"#,
        ),
    ];

    /// The flat fields of an old implementation ticket move into
    /// `ImplementationData`, an analyze ticket becomes `TicketData::Analyze`,
    /// and a ticket from before goals (no `goal` key) implements its issue.
    #[test]
    fn ticket_data_migration_moves_flat_fields() {
        let rows: Vec<(u64, String)> = (1..)
            .zip(OLD_ROWS)
            .map(|(id, (number, fields))| (number, old_row(id, fields)))
            .collect();
        let rows: Vec<(u64, &str)> = rows.iter().map(|(n, d)| (*n, d.as_str())).collect();
        let t = migrated(&rows);

        let data = t[0].impl_data().unwrap();
        assert_eq!(data.adopt_mode, Some(AdoptMode::Takeover));
        assert_eq!((data.supersedes, data.awaiting_mode), (Some(42), None));
        assert_eq!(
            (t[0].goal(), t[0].fix_rounds, t[0].fork_point.as_deref()),
            (Goal::Implement, 2, None)
        );
        assert_eq!(t[1].awaiting_mode(), Some(50));
        assert_eq!(t[1].impl_data().unwrap().adopt_mode, None);
        assert_eq!(
            (t[2].goal(), &t[2].data),
            (Goal::Analyze, &TicketData::Analyze)
        );
        assert_eq!((t[3].goal(), t[3].fix_rounds), (Goal::Implement, 5));
        assert!(t[3].impl_data().unwrap().adopt_mode.is_none());
    }

    /// Two unfinished adopted-PR tickets on me/app#5 in a store from before
    /// this change (migration 9), the older one waiting in a workflow run.
    fn duplicated(path: &std::path::Path) {
        let row = r#""number":5,"kind":"pull_request","origin":"adopted","goal":"implement",
            "pr_number":5,"adopt_mode":"babysit","fix_rounds":0"#;
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(crate::db::SCHEMA).unwrap();
        super::migrate_to(&conn, 9).unwrap();
        for id in [1, 2] {
            conn.execute(
                "INSERT INTO tickets (id, repo, number, kind, state, data, created_at, updated_at)
                 VALUES (?1, 'me/app', 5, 'pull_request', 'QUEUED', ?2, '', '')",
                rusqlite::params![id, old_row(id, row)],
            )
            .unwrap();
        }
        conn.execute_batch(
            "INSERT INTO workflows (id, name, created_at, updated_at)
                VALUES ('flow', 'Flow', '', '');
            INSERT INTO workflow_runs (id, ticket_id, workflow_id, version, status,
                started_at, updated_at) VALUES (1, 1, 'flow', 1, 'suspended', '', '');
            INSERT INTO step_runs (run_id, node_id, visit, attempt, status, created_at)
                VALUES (1, 'approve', 1, 1, 'waiting', '');
            INSERT INTO interventions (run_id, step_id, kind, request, status, created_at)
                VALUES (1, 1, 'approval', '{}', 'open', '');",
        )
        .unwrap();
    }

    /// A store holding two unfinished tickets for one item migrates and starts:
    /// the newest stays, the other is cancelled with a reason, an event and its
    /// workflow run ended, and the index then refuses another.
    #[test]
    fn a_store_with_duplicate_open_items_migrates_and_starts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("amaru.db");
        duplicated(&path);
        let store = Store::open(&path).unwrap();
        let (old, kept) = (
            store.get(1).unwrap().unwrap(),
            store.get(2).unwrap().unwrap(),
        );
        assert_eq!((old.state, kept.state), (State::Cancelled, State::Queued));
        assert!(
            old.reason
                .unwrap()
                .contains("Ticket 2 works on the same item")
        );
        let events = store.events(1, 0).unwrap();
        assert_eq!(
            events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
            ["CANCELLED"]
        );
        assert!(store.events(2, 0).unwrap().is_empty());
        assert!(store.active_run(1).unwrap().is_none(), "the run ended");
        let open = "SELECT COUNT(*) FROM interventions WHERE status = 'open'";
        let conn = Connection::open(&path).unwrap();
        assert_eq!(conn.query_row(open, [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        let again = conn.execute(
            "INSERT INTO tickets (repo, number, kind, state, data, created_at, updated_at)
             VALUES ('me/app', 5, 'pull_request', 'QUEUED', '{}', '', '')",
            [],
        );
        assert!(again.is_err(), "the index refuses a third");
    }

    /// A store as the `dev` lineage leaves it: `user_version` already 11, so
    /// `migrate_to` skips every shipped step, but the schema is the other
    /// order's — no `profiles.reasoning_effort`, an extra `tickets.goal` that
    /// `tickets_open_item` keys on, and a discussion ticket with the events,
    /// guidance, run and costs that hang off it.
    fn as_dev_leaves_it(path: &std::path::Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(crate::db::SCHEMA).unwrap();
        super::migrate_to(&conn, 11).unwrap();
        // Undo what this branch's lineage has and `dev`'s has not.
        conn.execute_batch(
            "ALTER TABLE profiles DROP COLUMN reasoning_effort;
             DROP INDEX tickets_open_item;
             ALTER TABLE tickets ADD COLUMN goal TEXT;
             CREATE UNIQUE INDEX tickets_open_item
                ON tickets (repo COLLATE NOCASE, kind, goal, number)
                WHERE state NOT IN ('DONE', 'CANCELLED');",
        )
        .unwrap();
        dev_rows(&conn);
    }

    /// The rows a `dev` store holds: a discussion this version cannot parse,
    /// a GitHub ticket it can, and what hangs off the discussion.
    fn dev_rows(conn: &Connection) {
        let row = r#""number":1,"kind":"discussion","origin":"manual","goal":"implement""#;
        conn.execute(
            "INSERT INTO tickets (id, repo, number, kind, state, goal, data, created_at, updated_at)
             VALUES (1, 'me/app', 1, 'discussion', 'DONE', 'implement', ?1, '', '')",
            rusqlite::params![old_row(1, row)],
        )
        .unwrap();
        let keep =
            r#""number":2,"kind":"github","origin":"manual","goal":"implement","fix_rounds":0"#;
        conn.execute(
            "INSERT INTO tickets (id, repo, number, kind, state, goal, data, created_at, updated_at)
             VALUES (2, 'me/app', 2, 'github', 'QUEUED', 'implement', ?1, '', '')",
            rusqlite::params![old_row(2, keep)],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO workflows (id, name, created_at, updated_at)
                VALUES ('flow', 'Flow', '', '');
            INSERT INTO workflow_runs (id, ticket_id, workflow_id, version, status,
                started_at, updated_at) VALUES (1, 1, 'flow', 1, 'suspended', '', '');
            INSERT INTO step_runs (run_id, node_id, visit, attempt, status, created_at)
                VALUES (1, 'respond', 1, 1, 'waiting', '');
            INSERT INTO events (ticket_id, at, kind, payload) VALUES (1, '', 'CREATED', '{}');
            INSERT INTO guidance (ticket_id, at, by, text) VALUES (1, '', 'me', 'go on');
            INSERT INTO session_costs (ticket_id, repo, runtime, cost_usd, duration_secs,
                created_at) VALUES (1, 'me/app', 'claude', 1.5, 1, '');",
        )
        .unwrap();
        dev_workflow(conn);
    }

    /// The `discuss` workflow as the `dev` lineage published it: its
    /// `await_guidance` step is not a variant here, so the graph does not
    /// parse and every read of the workflow table fails with it. A valid
    /// workflow sits beside it to show the migration keeps what it can read.
    fn dev_workflow(conn: &Connection) {
        let unreadable = r#"{"start":"respond","nodes":[
            {"id":"respond","name":"Respond","kind":"agent","position":{"x":0.0,"y":0.0}},
            {"id":"await_guidance","name":"Wait","kind":"system",
             "position":{"x":0.0,"y":1.0}}],"edges":[]}"#;
        insert_workflow(conn, "discuss", "Discuss", unreadable);
        let good = serde_json::to_string(&builtin::adopt_graph()).unwrap();
        insert_workflow(conn, "keep", "Keep", &good);
        conn.execute(
            "INSERT INTO project_workflows (repo, label, workflow_id)
             VALUES ('me/app', 'chat', 'discuss')",
            [],
        )
        .unwrap();
    }

    /// A workflow with one published version holding `graph`.
    fn insert_workflow(conn: &Connection, id: &str, name: &str, graph: &str) {
        conn.execute(
            "INSERT INTO workflows (id, name, builtin, created_at, updated_at)
             VALUES (?1, ?2, 0, '', '')",
            rusqlite::params![id, name],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workflow_versions (workflow_id, version, graph, issues, note,
             created_at, updated_at, published_at) VALUES (?1, 1, ?2, '[]', '', '', '', '')",
            rusqlite::params![id, graph],
        )
        .unwrap();
    }

    /// A store from the `dev` lineage opens: the discussion rows it holds,
    /// which this version cannot parse, are gone with what referenced them,
    /// their spend stays in the totals, the schema matches this branch, and
    /// the tickets it can read survive.
    #[test]
    fn a_store_as_dev_leaves_it_migrates_and_starts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("amaru.db");
        as_dev_leaves_it(&path);
        // Without the migration the unknown kind fails every read.
        let store = Store::open(&path).unwrap();
        assert!(store.get(1).unwrap().is_none(), "the discussion is gone");
        let kept = store.get(2).unwrap().unwrap();
        assert_eq!((kept.number, kept.state), (2, State::Queued));
        assert_eq!(store.listed(10).unwrap().len(), 1);

        let conn = Connection::open(&path).unwrap();
        assert_dev_store_reconciled(&conn);
    }

    /// The rows the migration removed, the spend it kept, and the schema it
    /// put back to this branch's.
    fn assert_dev_store_reconciled(conn: &Connection) {
        let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM events WHERE ticket_id = 1"), 0);
        assert_eq!(
            count("SELECT COUNT(*) FROM guidance WHERE ticket_id = 1"),
            0
        );
        assert_eq!(count("SELECT COUNT(*) FROM workflow_runs"), 0);
        assert_eq!(count("SELECT COUNT(*) FROM step_runs"), 0);
        // The spend stays, detached from the ticket that is gone.
        assert_eq!(count("SELECT COUNT(*) FROM session_costs"), 1);
        assert_eq!(
            count("SELECT COUNT(*) FROM session_costs WHERE ticket_id IS NULL"),
            1
        );
        // The schema is this branch's again.
        assert!(super::has_column(conn, "profiles", "reasoning_effort").unwrap());
        assert!(!super::has_column(conn, "tickets", "goal").unwrap());
        let index: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE name = 'tickets_open_item'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!index.contains("goal"), "the index drops the goal: {index}");
        assert_workflows_readable(conn);
    }

    /// The workflow whose graph does not parse is gone, with its version and
    /// the project that ran it; the one that parses stays, and everything
    /// left reads back.
    fn assert_workflows_readable(conn: &Connection) {
        let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM project_workflows"), 0);
        let ids = |sql: &str| {
            let mut stmt = conn.prepare(sql).unwrap();
            let rows: Vec<String> = stmt
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            rows
        };
        let left = ids("SELECT id FROM workflows ORDER BY id");
        assert!(!left.contains(&"discuss".to_string()), "left: {left:?}");
        assert!(left.contains(&"keep".to_string()), "left: {left:?}");
        assert!(!ids("SELECT workflow_id FROM workflow_versions").contains(&"discuss".to_string()));
        for graph in ids("SELECT graph FROM workflow_versions") {
            serde_json::from_str::<super::Graph>(&graph).expect("a graph this branch cannot read");
        }
    }

    /// A store this branch wrote is already right: the reconciling migration
    /// must leave it alone rather than fail on what is already there.
    #[test]
    fn a_store_of_this_lineage_is_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("amaru.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(crate::db::SCHEMA).unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap(); // idempotent
        assert!(super::has_column(&conn, "profiles", "reasoning_effort").unwrap());
        assert!(!super::has_column(&conn, "tickets", "goal").unwrap());
        let version: usize = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, super::latest());
    }
}
