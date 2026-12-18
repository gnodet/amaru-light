//! Schema changes after the first one.
//!
//! The base `SCHEMA` only creates what is missing, which cannot change an
//! existing table. Each later change is a migration, applied once in order;
//! `PRAGMA user_version` counts the ones a database already has.

use crate::workflow::{builtin, model::Graph};
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};

/// One schema change: either a batch of SQL, or a step that needs Rust (the
/// open-item index names existing duplicates before it refuses them, and the
/// legacy-row rewrite numbers each converted discussion in turn, which plain
/// SQL cannot).
enum Step {
    Sql(&'static str),
    OpenItemIndex,
    LegacyRows,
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
    Step::Sql(TICKET_DATA),
    Step::OpenItemIndex,
    Step::LegacyRows,
    // Added after 135's migrations: stores deployed at version 11 already
    // have the three above, so this ships as migration 12.
    Step::Sql(PROFILE_REASONING),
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

/// Move the goal-specific flat fields into a typed `data` sub-object, so
/// each goal carries only its own payload (see `ticket::TicketData`). The
/// flat keys are stripped and replaced in one pass. `fix_rounds` and
/// `fork_point` stay flat fields: the check budget and the rebase fork point
/// are used whatever the goal, not implementation data, so they are neither
/// removed nor moved here. `COALESCE` on `goal` handles pre-goal tickets with
/// no `goal` key, as `db::page` does.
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

-- A `goal` column beside `kind`, kept in step by `write_ticket` and `insert`,
-- so a repository can number and key its tickets by goal. `OPEN_ITEM_INDEX`
-- then builds the unique index over it.
ALTER TABLE tickets ADD COLUMN goal TEXT;
UPDATE tickets SET goal = COALESCE(json_extract(data, '$.goal'), 'implement');
";

/// Bring the schema up to date.
pub fn migrate(conn: &Connection) -> Result<()> {
    let applied: usize = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (index, step) in MIGRATIONS.iter().enumerate().skip(applied) {
        let version = index + 1;
        let tx = conn.unchecked_transaction()?;
        let result = match step {
            Step::Sql(sql) => tx.execute_batch(sql).map_err(anyhow::Error::from),
            Step::OpenItemIndex => create_open_item_index(&tx),
            Step::LegacyRows => rewrite_legacy_rows(&tx),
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
/// ticket per `(repo, kind, goal, number)`. The `WHERE` matches
/// [`crate::ticket::State::is_terminal`], so a repository may claim an item
/// again once its earlier ticket is done or cancelled. It also closes the
/// check-then-insert race in `Store::insert`. Rows whose `kind` is still NULL
/// (before `Store::settle_kinds`) never collide: SQLite treats NULLs as
/// distinct in a unique index, so the pre-check skips them too.
fn create_open_item_index(tx: &Connection) -> Result<()> {
    let terminal = crate::db::terminal_states();
    // Name any pre-existing duplicate rather than let CREATE UNIQUE INDEX abort
    // startup with a bare SQLite error.
    let dups = duplicate_open_items(tx, &terminal)?;
    if !dups.is_empty() {
        bail!(
            "cannot enforce one unfinished ticket per item; resolve these first:\n{}",
            dups.join("\n")
        );
    }
    tx.execute_batch(&format!(
        "CREATE UNIQUE INDEX tickets_open_item
         ON tickets (repo COLLATE NOCASE, kind, goal, number)
         WHERE state NOT IN ({terminal});"
    ))?;
    Ok(())
}

/// Items that already have more than one unfinished ticket for the same
/// `(repo, kind, goal, number)`, each named for the error. NULL-kind rows are
/// skipped: they are distinct in the unique index, so they never collide.
fn duplicate_open_items(tx: &Connection, terminal: &str) -> Result<Vec<String>> {
    let find = format!(
        "SELECT repo, kind, goal, number, COUNT(*) FROM tickets
         WHERE state NOT IN ({terminal}) AND kind IS NOT NULL
         GROUP BY repo COLLATE NOCASE, kind, goal, number HAVING COUNT(*) > 1"
    );
    let mut stmt = tx.prepare(&find)?;
    let dups = stmt
        .query_map([], |r| {
            let repo: String = r.get(0)?;
            let kind: String = r.get(1)?;
            let goal: Option<String> = r.get(2)?;
            let number: i64 = r.get(3)?;
            let count: i64 = r.get(4)?;
            Ok(format!(
                "{repo}#{number} ({kind}/{}) has {count} unfinished tickets",
                goal.as_deref().unwrap_or("implement")
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(dups)
}

/// Rewrite ticket rows two earlier iterations of this work left in shapes the
/// current [`crate::ticket::Ticket`] cannot read, so `Store::get` stops failing
/// with "corrupt ticket row" (and `Store::listed` with it). Two shapes:
///
/// 1. A row that kept its check-fix count inside the typed payload
///    (`"data":{…,"fix_rounds":N}`) instead of as the flat `fix_rounds` field
///    the struct now requires. Lift it to the top level and default a missing
///    `fix_rounds` or `review_rounds` to 0.
/// 2. A DONE row from the dropped `Goal::Discuss` design (`"goal":"discuss"`),
///    from before discussions became [`crate::ticket::Kind::Discussion`]. Turn
///    it into a discussion: kind `discussion`, the default implementation goal
///    and payload, numbered in its repository's discussion namespace exactly as
///    [`crate::db::Store::create_discussion`] numbers one so the numbers do not
///    collide, keeping its `topic` as the discussion's body (where a discussion
///    keeps its subject). It must not stay kind `github`, where its number would
///    name a GitHub issue.
///
/// A store without such rows is left untouched: each guard matches only the
/// broken shapes, and every upstream store has neither.
fn rewrite_legacy_rows(tx: &Connection) -> Result<()> {
    lift_payload_rounds(tx)?;
    convert_discuss_rows(tx)?;
    Ok(())
}

/// Shape 1: lift the check-fix count out of the payload and give the row the
/// flat round counts the struct needs. The `fix_rounds` value and the guard
/// read the original column; `json_remove` drops the stale payload copy. A row
/// that already has a flat `fix_rounds` (every healthy one does) is skipped.
fn lift_payload_rounds(tx: &Connection) -> Result<()> {
    tx.execute_batch(
        "UPDATE tickets
         SET data = json_set(
             json_remove(data, '$.data.fix_rounds'),
             '$.fix_rounds',
             COALESCE(json_extract(data, '$.data.fix_rounds'), json_extract(data, '$.fix_rounds'), 0),
             '$.review_rounds',
             COALESCE(json_extract(data, '$.review_rounds'), 0)
         )
         WHERE json_extract(data, '$.fix_rounds') IS NULL;",
    )?;
    Ok(())
}

/// Shape 2: turn each dropped-goal discuss row into a discussion. Number them
/// one at a time (oldest first), each picking up the next number in its
/// repository's discussion namespace, so two in one repository do not share a
/// number and none collides with a discussion the current code already made.
fn convert_discuss_rows(tx: &Connection) -> Result<()> {
    let legacy: Vec<(i64, String)> = {
        let mut stmt =
            tx.prepare("SELECT id, repo FROM tickets WHERE goal = 'discuss' ORDER BY id")?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (id, repo) in legacy {
        let number: i64 = tx.query_row(
            "SELECT COALESCE(MAX(number), 0) + 1 FROM tickets
             WHERE repo = ?1 COLLATE NOCASE AND kind = 'discussion'",
            params![repo],
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE tickets
             SET kind = 'discussion', goal = 'implement', number = ?2,
                 data = json_set(
                     json_remove(data, '$.data'),
                     '$.kind', 'discussion',
                     '$.goal', 'implement',
                     '$.number', ?2,
                     '$.body', COALESCE(json_extract(data, '$.data.topic'), json_extract(data, '$.body')),
                     '$.data', json_object('goal', 'implement')
                 )
             WHERE id = ?1;",
            params![id, number],
        )?;
    }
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

    use crate::db::Store;
    use crate::ticket::{AdoptMode, Kind, Ticket, TicketData};

    /// Insert tickets whose JSON still has the flat goal fields, run every
    /// migration, and read each ticket back.
    fn migrated(rows: &[(u64, &str)]) -> Vec<Ticket> {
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
        migrate(&conn).unwrap();
        rows.iter()
            .map(|(number, _)| {
                let data: String = conn
                    .query_row(
                        "SELECT data FROM tickets WHERE number = ?1",
                        [number],
                        |r| r.get(0),
                    )
                    .unwrap();
                serde_json::from_str(&data).unwrap()
            })
            .collect()
    }

    /// The flat fields of an old implementation ticket move into
    /// `ImplementationData`, an analyze ticket becomes `TicketData::Analyze`,
    /// and a pre-goal ticket (no `goal` key) is treated as an implementation.
    #[test]
    fn ticket_data_migration_moves_flat_fields() {
        let common = r#""reason":null,"branch":null,"base":null,"stacked_on":null,
            "worktree":null,"session_id":null,"review_rounds":0,"handled_feedback":[],
            "blocked_at":null"#;
        let implement = format!(
            r#"{{"id":1,"repo":"me/app","number":42,"title":"t","origin":"adopted",
                "goal":"implement","state":"QUEUED","pr_number":42,"adopt_mode":"takeover",
                "supersedes":42,"fix_rounds":2,{common}}}"#
        );
        let analyze = format!(
            r#"{{"id":2,"repo":"me/app","number":7,"title":"a","origin":"manual",
                "goal":"analyze","state":"QUEUED","pr_number":null,"fix_rounds":0,{common}}}"#
        );
        // No `goal` key: a ticket from before goals existed.
        let pre_goal = format!(
            r#"{{"id":3,"repo":"me/app","number":9,"title":"old","origin":"manual",
                "state":"QUEUED","pr_number":null,"fix_rounds":5,{common}}}"#
        );
        let tickets = migrated(&[(42, &implement), (7, &analyze), (9, &pre_goal)]);

        let taken_over = tickets[0].impl_data().unwrap();
        assert_eq!(taken_over.adopt_mode, Some(AdoptMode::Takeover));
        assert_eq!(taken_over.supersedes, Some(42));
        assert_eq!(taken_over.awaiting_mode, None);
        // `fix_rounds` and `fork_point` stay flat fields, not part of the payload.
        assert_eq!(tickets[0].fix_rounds, 2);
        assert_eq!(tickets[0].fork_point, None);

        assert_eq!(tickets[1].data, TicketData::Analyze);
        assert!(tickets[1].impl_data().is_none());
        assert_eq!(tickets[1].fix_rounds, 0);

        assert!(tickets[2].impl_data().unwrap().adopt_mode.is_none());
        assert_eq!(tickets[2].fix_rounds, 5);
    }

    /// The open-item index will not build over a database that already holds
    /// two unfinished tickets for one item; it names them instead of failing
    /// with a bare SQLite error that would stop the daemon from starting.
    #[test]
    fn migration_refuses_pre_existing_duplicates() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(crate::db::SCHEMA).unwrap();
        // Two unfinished adopted-PR tickets on me/app#5: `TICKET_KINDS` gives
        // both kind `pull_request`, so they share (repo, kind, goal, number).
        let data = r#"{"origin":"adopted","pr_number":5,"goal":"implement"}"#;
        for _ in 0..2 {
            conn.execute(
                "INSERT INTO tickets (repo, number, state, data, created_at, updated_at)
                 VALUES ('me/app', 5, 'QUEUED', ?1, '', '')",
                [data],
            )
            .unwrap();
        }
        let message = format!("{:#}", migrate(&conn).unwrap_err());
        assert!(message.contains("me/app#5"), "{message}");
        assert!(message.contains("resolve these first"), "{message}");
    }

    /// A store at `user_version` 10 holding the two legacy shapes earlier
    /// iterations wrote — a ticket whose check-fix count lived inside the
    /// payload, and DONE `Goal::Discuss` rows — migrates so that `Store::get`
    /// and `Store::listed` read them again: `fix_rounds` keeps its value and the
    /// discuss rows come out as `Kind::Discussion`.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn migration_rewrites_legacy_payload_and_discuss_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.db");

        // The common tail every row needs: the flat Option fields with no serde
        // default, so the row is otherwise a valid ticket.
        let common = r#""reason":null,"branch":null,"base":null,"stacked_on":null,
            "worktree":null,"session_id":null,"handled_feedback":[],"blocked_at":null"#;
        // Shape 1: no flat `fix_rounds`/`review_rounds`; the count is in `data`.
        let payload_round = format!(
            r#"{{"id":1,"repo":"me/app","number":42,"title":"t","origin":"manual",
                "goal":"implement","state":"IMPLEMENTING","kind":"github","pr_number":null,
                "data":{{"goal":"implement","adopt_mode":"babysit","fix_rounds":3}},{common}}}"#
        );
        // Shape 2: a dropped-goal discussion, kind github, numbers 1 and 2.
        let discuss = |id: i64, number: u64, topic: &str| {
            format!(
                r#"{{"id":{id},"repo":"me/app","number":{number},"title":"Caching?",
                    "origin":"manual","goal":"discuss","state":"DONE","kind":"github",
                    "pr_number":null,"fix_rounds":0,"review_rounds":0,
                    "data":{{"goal":"discuss","topic":"{topic}","rounds":4}},{common}}}"#
            )
        };
        let rows = [
            (1_i64, 42_u64, "github", "implement", payload_round),
            (2, 1, "github", "discuss", discuss(2, 1, "mind the TTLs")),
            (3, 2, "github", "discuss", discuss(3, 2, "scope it first")),
        ];

        // Build the schema fully, then step `user_version` back to 10 so the
        // legacy-row migration (11) runs over the rows, as it will on a store
        // deployed at version 10.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(crate::db::SCHEMA).unwrap();
            migrate(&conn).unwrap();
            // Rewinding to 10 must also undo what the migrations above 10 did
            // to the schema, or they fail on replay: a real store at 10 has
            // no `reasoning_effort` column (migration 12 adds it).
            conn.execute_batch(
                "ALTER TABLE profiles DROP COLUMN reasoning_effort;
                 PRAGMA user_version = 10;",
            )
            .unwrap();
            for (id, number, kind, goal, data) in &rows {
                let state = if *goal == "discuss" {
                    "DONE"
                } else {
                    "IMPLEMENTING"
                };
                conn.execute(
                    "INSERT INTO tickets
                     (id, repo, number, state, data, kind, goal, version, created_at, updated_at)
                     VALUES (?1, 'me/app', ?2, ?3, ?4, ?5, ?6, 0, '', '')",
                    params![id, number, state, data, kind, goal],
                )
                .unwrap();
            }
            migrate(&conn).unwrap();
        }

        // Both reads that failed before now succeed, over every row.
        let store = Store::open(&path).unwrap();
        let listed = store.listed(100).unwrap();
        assert_eq!(listed.len(), 3);

        // The check-fix count moved out of the payload and kept its value.
        let implement = store.get(1).unwrap().unwrap();
        assert_eq!(implement.fix_rounds, 3);
        assert_eq!(implement.kind, Kind::GitHub);

        // Both discuss rows are discussions now, numbered in their own namespace,
        // with the topic kept as the discussion's body.
        for (id, topic) in [(2, "mind the TTLs"), (3, "scope it first")] {
            let d = store.get(id).unwrap().unwrap();
            assert!(d.is_discussion(), "ticket {id} should be a discussion");
            assert_eq!(d.kind, Kind::Discussion);
            assert_eq!(d.data, TicketData::default());
            assert_eq!(d.body, topic);
        }
        let numbers: Vec<u64> = [2, 3]
            .into_iter()
            .map(|id| store.get(id).unwrap().unwrap().number)
            .collect();
        assert_eq!(numbers, vec![1, 2]);
    }
}
