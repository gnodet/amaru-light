//! Schema changes after the first one.
//!
//! The base `SCHEMA` only creates what is missing, which cannot change an
//! existing table. Each later change is a migration, applied once in order;
//! `PRAGMA user_version` counts the ones a database already has.

mod references;

use anyhow::{Context, Result};
use rusqlite::{Connection, params};

/// One schema change: either a batch of SQL, or a step that needs Rust (the
/// open-item index first cancels the duplicates it would refuse, with an
/// event for each, and the references of projects need profiles made for them,
/// which plain SQL cannot).
enum Step {
    Sql(&'static str),
    OpenItemIndex,
    References,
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
    Step::Sql(SESSION_TOTALS),
    Step::Sql(COMMENT_CURSORS),
    Step::Sql(TICKET_HELD),
    Step::Sql(TICKET_DATA),
    Step::OpenItemIndex,
    Step::Sql(ASSIGNMENT),
    Step::References,
    Step::Sql(NOTIFICATIONS),
    Step::Sql(ATTRIBUTION),
    Step::Sql(BACKPORT),
    Step::Sql(FOLLOW_UPS),
    Step::Sql(FOLLOW_UP_PULL),
    Step::Sql(PLUGINS),
    Step::Sql(MARKETPLACES),
    Step::Sql(EVENTS_MOVES),
    Step::Sql(PROMOTE),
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
/// declared was not stored here until migration 16 (`references`).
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

/// The notes in approvals that a person may follow up on (`Store::follow_ups`).
/// `feedback_id` is the id of the review or comment, `feedback` all of it.
const FOLLOW_UPS: &str = "
CREATE TABLE follow_ups (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ticket_id INTEGER NOT NULL REFERENCES tickets (id),
    feedback_id TEXT NOT NULL,
    at TEXT NOT NULL,
    feedback TEXT NOT NULL,
    status TEXT NOT NULL,
    issue TEXT,
    issue_url TEXT,
    UNIQUE (ticket_id, feedback_id)
);
";

/// Whether the operator cancelled the ticket and its issue stays out of the
/// intake (`Store::cancel`). Apart from the ticket's data, which a job that
/// stops saves its own copy of over the operator's.
const TICKET_HELD: &str = "
ALTER TABLE tickets ADD COLUMN held INTEGER NOT NULL DEFAULT 0;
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

/// The label mappings become the rows of an ordered assignment, each for one
/// item type: the only one its workflow could run on until now. A label that
/// asked for an analysis won over the others, so those rows go first. Which label
/// that is only the settings say, so `converted` marks the rows that no person
/// saved as such (`Store::mappings`).
const ASSIGNMENT: &str = "
ALTER TABLE project_workflows RENAME TO label_mappings;
CREATE TABLE project_workflows (
    repo TEXT NOT NULL COLLATE NOCASE,
    item TEXT NOT NULL,
    label TEXT NOT NULL DEFAULT '' COLLATE NOCASE,
    position INTEGER NOT NULL,
    workflow_id TEXT NOT NULL REFERENCES workflows (id),
    converted INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (repo, item, label)
);
WITH steps AS (
    SELECT m.repo, m.label, m.workflow_id,
           json_extract(n.value, '$.kind') AS kind,
           json_extract(n.value, '$.action') AS action
    FROM label_mappings m
    JOIN workflow_versions v ON v.workflow_id = m.workflow_id
     AND v.version = (SELECT MAX(version) FROM workflow_versions
                      WHERE workflow_id = m.workflow_id AND published_at IS NOT NULL)
    JOIN json_each(v.graph, '$.nodes') n
), kinds AS (
    SELECT repo, label, workflow_id,
           MAX(action IS 'review') AS reviews,
           MAX(action IS 'analyze')
             AND NOT MAX(kind = 'agent' OR (kind = 'system' AND action != 'analyze')) AS analyzes
    FROM steps GROUP BY repo, label, workflow_id
)
INSERT OR IGNORE INTO project_workflows (repo, item, label, position, workflow_id, converted)
SELECT repo, CASE WHEN reviews THEN 'pull_request' ELSE 'issue' END, label,
       ROW_NUMBER() OVER (ORDER BY analyzes DESC, label), workflow_id, 1
FROM kinds ORDER BY analyzes DESC, label;
DROP TABLE label_mappings;
";

/// What a person needs to know (`src/notify.rs`): at most one unresolved row for
/// each subject. No foreign keys: a notification outlives a deleted cron job.
const NOTIFICATIONS: &str = "
CREATE TABLE notifications (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    subject TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    severity TEXT NOT NULL,
    title TEXT NOT NULL,
    description TEXT,
    ticket_id INTEGER,
    run_id INTEGER,
    step_id INTEGER,
    cron_job_id INTEGER,
    repo TEXT,
    count INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    read_at TEXT,
    resolved_at TEXT
);
CREATE UNIQUE INDEX notifications_unresolved ON notifications (subject)
    WHERE resolved_at IS NULL;
CREATE INDEX notifications_subject ON notifications (subject, id);
CREATE INDEX notifications_unread ON notifications (id) WHERE read_at IS NULL;
";

/// Who a project's commits are by, as JSON.
const ATTRIBUTION: &str = "ALTER TABLE projects ADD COLUMN attribution TEXT;";

/// How a project backports merged pull requests.
const BACKPORT: &str = "ALTER TABLE projects ADD COLUMN backport TEXT;";

/// The pull request the ticket worked on when a note was kept. NULL for the notes
/// of older builds, which did not say.
const FOLLOW_UP_PULL: &str = "ALTER TABLE follow_ups ADD COLUMN pr_number INTEGER;";

/// Installed plugins and their versions, each with its file. `approval` is NULL
/// until a person approved what the version asks for.
const PLUGINS: &str = "
CREATE TABLE plugins (
    id TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE plugin_versions (
    plugin_id TEXT NOT NULL REFERENCES plugins (id),
    version TEXT NOT NULL,
    digest TEXT NOT NULL,
    manifest TEXT NOT NULL,
    approval TEXT,
    file BLOB NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (plugin_id, version)
);
";

/// The repositories that offer plugins, each with what was last read of it:
/// `plugins` is its index, NULL until it was read once, and `tried_at` is when
/// Amaru last began to read it. Every installation starts with the default one,
/// which can be removed. `source` is the marketplace a version came from.
const MARKETPLACES: &str = "
CREATE TABLE marketplaces (
    repo TEXT PRIMARY KEY COLLATE NOCASE,
    plugins TEXT,
    error TEXT,
    read_at TEXT,
    tried_at TEXT,
    created_at TEXT NOT NULL
);
INSERT INTO marketplaces (repo, created_at)
    VALUES ('amaru-oss/amaru-plugins', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'));
ALTER TABLE plugin_versions ADD COLUMN source TEXT NOT NULL DEFAULT '';
";

/// Finds the tickets that moved in a period without reading what the agents
/// said (`Store::moved`): the condition is the one of that query.
const EVENTS_MOVES: &str = "
CREATE INDEX events_moves ON events (at)
    WHERE kind IN ('STATE', 'UNBLOCKED', 'PUBLISH', 'CANCELLED');
";

/// When a project promotes the work it does on its fork first upstream.
const PROMOTE: &str = "ALTER TABLE projects ADD COLUMN promote TEXT;";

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
            Step::References => references::apply(&tx),
        };
        result.with_context(|| format!("database migration {version}"))?;
        tx.execute_batch(&format!("PRAGMA user_version = {version};"))?;
        tx.commit()?;
    }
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
    use super::migrate;
    use crate::db::Store;
    use crate::ticket::{AdoptMode, Goal, Kind, Origin, State, Ticket, TicketData};
    use crate::workflow::records::{Item, Mapping};
    use rusqlite::Connection;
    use serde_json::json;

    /// A database at version 9 with one ticket and one cost row.
    fn version_9(path: &std::path::Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(super::super::SCHEMA).unwrap();
        super::migrate_to(&conn, 9).unwrap();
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
    /// this change (migration 12), the older one waiting in a workflow run.
    fn duplicated(path: &std::path::Path) {
        let row = r#""number":5,"kind":"pull_request","origin":"adopted","goal":"implement",
            "pr_number":5,"adopt_mode":"babysit","fix_rounds":0"#;
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(crate::db::SCHEMA).unwrap();
        super::migrate_to(&conn, 12).unwrap();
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

    /// A mapping of an older store: its label, its workflow, and the kind and
    /// action of each step of it.
    type OldMapping<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

    /// A database at version 14 whose project maps labels to these workflows.
    fn mapped_at_14(path: &std::path::Path, rows: &[OldMapping<'_>]) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(super::super::SCHEMA).unwrap();
        super::migrate_to(&conn, 14).unwrap();
        for (label, id, steps) in rows {
            let step = |(kind, action): &(&str, &str)| json!({ "id": action, "name": action, "kind": kind, "action": action });
            let mut nodes: Vec<_> = steps.iter().map(step).collect();
            nodes.push(
                json!({ "id": "end", "name": "end", "kind": "terminal", "result": "success" }),
            );
            let graph = json!({ "start": nodes[0]["id"], "nodes": nodes, "edges": [] }).to_string();
            conn.execute_batch(&format!(
                "INSERT INTO workflows (id, name, created_at, updated_at)
                    VALUES ('{id}', '{id}', '', '');
                INSERT INTO workflow_versions (workflow_id, version, graph, issues,
                    created_at, updated_at, published_at)
                    VALUES ('{id}', 1, '{graph}', '[]', '', '', '');
                INSERT INTO workflow_versions (workflow_id, version, graph, issues,
                    created_at, updated_at) VALUES ('{id}', 2, '{{\"nodes\":[]}}', '[]', '', '');
                INSERT INTO project_workflows (repo, label, workflow_id)
                    VALUES ('me/app', '{label}', '{id}');"
            ))
            .unwrap();
        }
    }

    /// A store as #46 leaves it (migration 10, before discussions): an
    /// unfinished GitHub ticket on me/app#1 and a finished analysis of #2,
    /// written as that version writes them, and no Discuss workflow.
    fn as_46_leaves_it(path: &std::path::Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(crate::db::SCHEMA).unwrap();
        super::migrate_to(&conn, 10).unwrap();
        let mut analysis = Ticket::new(2, "me/app".into(), 2, "Two".into(), Origin::Manual);
        analysis.data = TicketData::Analyze;
        analysis.state = State::Done;
        let tickets = [
            Ticket::new(1, "me/app".into(), 1, "One".into(), Origin::Manual),
            analysis,
        ];
        for t in tickets {
            let data = serde_json::to_string(&t).unwrap();
            conn.execute(
                "INSERT INTO tickets (id, repo, number, kind, state, data, created_at, updated_at)
                 VALUES (?1, 'me/app', ?2, 'github', ?3, ?4, '', '')",
                rusqlite::params![t.id, t.number, t.state.as_str(), data],
            )
            .unwrap();
        }
    }

    /// The label mappings of an older store, once this build opened it.
    fn converted() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("amaru.db");
        let analyze = ("system", "analyze");
        mapped_at_14(
            &path,
            &[
                ("", "fix", &[("agent", "")]),
                ("a", "both", &[analyze, ("system", "implement")]),
                ("needs-review", "check", &[("system", "review")]),
                ("z", "look", &[analyze]),
            ],
        );
        let store = Store::open(&path).unwrap();
        (dir, store)
    }

    /// The rows for a project with this intake, as `(item, label, workflow)`.
    fn rows(store: &Store, intake: &str) -> Vec<(Item, String, String)> {
        let yaml = format!("repo: Me/App\nagent: claude\nintake: {{{intake}}}");
        let project = serde_yaml::from_str(&yaml).unwrap();
        let rows = store.mappings(&project).unwrap();
        rows.into_iter()
            .map(|m| (m.item, m.label, m.workflow_id))
            .collect()
    }

    fn row(item: Item, label: &str, workflow: &str) -> (Item, String, String) {
        (item, label.into(), workflow.into())
    }

    /// Each becomes a row for the item its published workflow could run on,
    /// analyses first.
    #[test]
    fn label_mappings_become_rows_by_item() {
        let (_dir, store) = converted();
        let expected = [
            row(Item::Issue, "z", "look"),
            row(Item::Issue, "a", "both"),
            row(Item::PullRequest, "needs-review", "check"),
            row(Item::Issue, "", "fix"),
        ];
        assert_eq!(rows(&store, ""), expected);
    }

    /// The older build analyzed an issue with the analysis label, whatever that
    /// label mapped to: no code is written for one until a person saves the row.
    #[test]
    fn the_analysis_label_still_analyzes_after_the_upgrade() {
        let (_dir, store) = converted();
        let analysis = row(Item::Issue, "a", "builtin_analysis");
        let upgraded = rows(&store, "analyze_label: a");
        assert_eq!(upgraded[0], analysis);
        assert_eq!(upgraded.iter().filter(|r| r.1 == "a").count(), 1);
        let own = rows(&store, "analyze_label: z");
        assert_eq!(own[0], row(Item::Issue, "z", "look"), "it only analyzes");
        let saved = Mapping {
            item: Item::Issue,
            label: "a".into(),
            workflow_id: "both".into(),
        };
        store.set_mappings("me/app", &[saved]).unwrap();
        let both = row(Item::Issue, "a", "both");
        assert_eq!(rows(&store, "analyze_label: a"), [both]);
    }

    /// Discussions need no migration: a store as #46 leaves it opens at the
    /// latest version with the Discuss workflow seeded, numbers discussions
    /// apart from the issue of the same number, and reads every row.
    #[test]
    fn a_store_as_46_leaves_it_holds_discussions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("amaru.db");
        as_46_leaves_it(&path);
        let store = Store::open(&path).unwrap();
        let conn = Connection::open(&path).unwrap();
        let version: usize = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, super::latest());
        let discuss = store.workflow(crate::workflow::builtin::DISCUSS_ID);
        assert!(discuss.unwrap().unwrap().published.is_some());
        let ids: Vec<(i64, u64)> = ["First", "Second"]
            .map(|title| store.test_discussion(title).unwrap())
            .iter()
            .map(|d| (d.id, d.number))
            .collect();
        assert_eq!(ids.iter().map(|(_, n)| *n).collect::<Vec<_>>(), [1, 2]);
        let open = |k: &Kind| store.open_ticket("me/app", k, 1).unwrap().map(|t| t.id);
        assert_eq!(open(&Kind::GitHub), Some(1));
        assert_eq!(open(&Kind::Discussion), Some(ids[0].0));
        let listed = store.listed(10).unwrap();
        assert_eq!(listed.len(), 4);
        let analysis = store.get(2).unwrap().unwrap();
        assert_eq!(
            (analysis.goal(), analysis.state),
            (Goal::Analyze, State::Done)
        );
    }
}
