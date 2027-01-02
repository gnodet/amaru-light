//! SQLite persistence for tickets and their event log.
//!
//! Every state change is saved before the side effect that follows it, so a
//! restarted daemon resumes each ticket from its last saved state.

use crate::ticket::{Goal, Kind, Origin, State, Ticket};
use anyhow::{Context, Result, anyhow};
use parking_lot::ReentrantMutex;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::Value;
use std::{path::Path, time::Duration};

mod agents;
mod config;
pub mod costs;
mod cron;
mod follow_ups;
mod insights;
mod marketplaces;
mod mcp;
mod migrate;
mod notices;
mod notifications;
mod page;
mod plugins;
mod workflows;

pub use config::{Adopted, BrokenBuild, BrokenBuilds, SecretInfo, SetupState, UsageLimit};
pub use costs::{
    CostBreakdown, CostSummary, ProfileBreakdown, RecordCost, SessionCost, SessionTotals,
};
pub use cron::{CronJob, CronJobSpec, CronLog, CronLogSummary};
pub use follow_ups::{FollowUp, FollowUpStatus};
pub use insights::{AgentCost, History, Move, Span};
pub use notifications::{Notification, NotificationFilter};
pub use page::{ProjectEvent, SortBy, TicketQuery};
pub use workflows::{Finish, RunQuery};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tickets (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    state TEXT NOT NULL,
    data TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS tickets_issue ON tickets (repo, number);
CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ticket_id INTEGER NOT NULL REFERENCES tickets (id),
    at TEXT NOT NULL,
    kind TEXT NOT NULL,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS events_ticket ON events (ticket_id, id);
CREATE TABLE IF NOT EXISTS guidance (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ticket_id INTEGER NOT NULL REFERENCES tickets (id),
    at TEXT NOT NULL,
    by TEXT NOT NULL,
    text TEXT NOT NULL,
    stopped TEXT,
    delivered_at TEXT
);
CREATE INDEX IF NOT EXISTS guidance_ticket ON guidance (ticket_id, delivered_at);
CREATE TABLE IF NOT EXISTS check_skips (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ticket_id INTEGER NOT NULL REFERENCES tickets (id),
    at TEXT NOT NULL,
    by TEXT NOT NULL,
    used_at TEXT
);
CREATE INDEX IF NOT EXISTS check_skips_ticket ON check_skips (ticket_id, used_at);
CREATE TABLE IF NOT EXISTS agent_choices (
    scope TEXT PRIMARY KEY,
    agent TEXT NOT NULL,
    at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS roles (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    builtin INTEGER NOT NULL DEFAULT 0,
    data TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS resources (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    version INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS resource_versions (
    resource_id TEXT NOT NULL REFERENCES resources (id),
    version INTEGER NOT NULL,
    content TEXT NOT NULL,
    source TEXT,
    note TEXT,
    at TEXT NOT NULL,
    PRIMARY KEY (resource_id, version)
);
CREATE TABLE IF NOT EXISTS role_resources (
    role_id TEXT NOT NULL REFERENCES roles (id),
    resource_id TEXT NOT NULL REFERENCES resources (id),
    PRIMARY KEY (role_id, resource_id)
);
CREATE TABLE IF NOT EXISTS profiles (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    role_id TEXT NOT NULL REFERENCES roles (id),
    runtime TEXT NOT NULL,
    model TEXT,
    account_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS profile_resources (
    profile_id TEXT NOT NULL REFERENCES profiles (id),
    resource_id TEXT NOT NULL REFERENCES resources (id),
    project TEXT NOT NULL DEFAULT '',
    active INTEGER NOT NULL,
    PRIMARY KEY (profile_id, resource_id, project)
);
CREATE TABLE IF NOT EXISTS accounts (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    driver TEXT NOT NULL,
    method TEXT NOT NULL,
    created_at TEXT NOT NULL
);
";

/// Directions an operator wrote for a ticket's agent, kept apart from the
/// ticket row so that a running job, which saves its own copy of the
/// ticket, cannot overwrite them.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Guidance {
    pub id: i64,
    pub at: String,
    /// Where it came from: `command line` or `web`.
    pub by: String,
    pub text: String,
    /// Why the ticket was blocked when the guidance came, if it was.
    pub stopped: Option<String>,
}

/// How far a blocked ticket has read its reviewers' comments on the issue:
/// the time of the newest comment taken, and the ids of the comments taken
/// at that time. Comments can share a second, so a comment is new when it
/// is later than `at`, or made at `at` and not in `ids`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommentCursor {
    pub at: String,
    pub ids: Vec<String>,
}

/// A request to skip a ticket's next checks, not used yet.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CheckSkip {
    pub id: i64,
    pub at: String,
    /// Where it came from: `command line` or `web`.
    pub by: String,
}

/// What an operator chose an agent for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentScope {
    /// One ticket, by id.
    Ticket(i64),
    /// New tickets of a project, by repository.
    Project(String),
}

/// One entry of a ticket's event log.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Event {
    pub id: i64,
    pub at: String,
    pub kind: String,
    pub payload: Value,
    /// The workflow run and step it belongs to, if any.
    pub run_id: Option<i64>,
    pub step_id: Option<i64>,
}

/// A ticket with the times its row was created and last saved.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Listed {
    #[serde(flatten)]
    pub ticket: Ticket,
    pub created_at: String,
    pub updated_at: String,
}

/// The fields needed to queue an issue as a ticket (`Store::claim_issue`).
pub struct NewIssue<'a> {
    pub kind: &'a Kind,
    pub issue: &'a crate::forge::Issue,
    pub goal: Goal,
    pub origin: Origin,
    /// Work on this fork first and be promoted upstream (implementations
    /// only): the project's fork when claimed, pinned in `push_to` so that a
    /// settings change never moves the ticket's pull request halfway.
    pub fork_first: Option<String>,
}

impl NewIssue<'_> {
    /// The fork the ticket works on first: a fork issue's own repository
    /// always, else `fork_first`.
    fn fork(&self) -> Option<&str> {
        match self.kind {
            Kind::Fork(repo) => Some(repo),
            _ => self.fork_first.as_deref(),
        }
    }
}

/// A failed build of the base branch ([`Store::claim_build`]).
#[derive(Clone, Debug)]
pub struct NewBuild {
    pub repo: String,
    /// The CI run that failed.
    pub run: u64,
    pub title: String,
    /// What failed, with the logs.
    pub body: String,
    pub build: crate::ticket::BuildData,
}

/// A pull request to review ([`Store::claim_review`]).
#[derive(Clone, Debug)]
pub struct NewReviewTicket<'a> {
    pub repo: &'a str,
    pub pull: &'a crate::forge::Pull,
    pub origin: Origin,
    /// A second account reviews the bot's pull requests (`pr_review.own`): the
    /// review may run beside the ticket that opened it. See [`may_share_pull`].
    pub beside_work: bool,
}

/// Whether tickets `a` and `b` may both have one pull request. Never two that
/// review it. One that reviews it beside one that works on it only when a
/// second account reviews the bot's own pull requests (`beside_work`), and the
/// one that works on it opened it rather than adopted someone's.
pub fn may_share_pull(beside_work: bool, a: &Ticket, b: &Ticket) -> bool {
    let reviews = |t: &Ticket| t.goal() == Goal::Review;
    let opened = |t: &Ticket| t.origin != Origin::Adopted;
    match (reviews(a), reviews(b)) {
        (true, true) => false,
        (false, false) => true,
        (true, false) => beside_work && opened(b),
        (false, true) => beside_work && opened(a),
    }
}

/// A merged pull request to put on another branch ([`Store::claim_backport`]).
#[derive(Clone, Debug)]
pub struct NewBackport<'a> {
    pub repo: &'a str,
    pub pull: &'a crate::forge::Pull,
    /// The branch to put it on.
    pub onto: &'a str,
    pub origin: Origin,
}

/// The fields needed to adopt a pull request as a ticket.
pub struct AdoptPr {
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub branch: String,
    pub base: String,
    pub origin: Origin,
    pub adopt_mode: crate::ticket::AdoptMode,
    /// The branch name on the remote the PR comes from.
    pub head_ref: Option<String>,
    /// The repository the pull request's branch is on, when it differs from
    /// the project's fork. The upstream repository here means "push to the
    /// upstream, no fork" (a maintainer's PR); `Job::target()` reads it so.
    pub push_to: Option<String>,
}

pub fn now() -> String {
    amaru_support::now()
}

/// Thread-safe handle to the daemon database. Its lock can be taken again by the
/// thread that holds it, for the store calls inside [`Store::together`].
#[derive(Debug)]
pub struct Store {
    conn: ReentrantMutex<Connection>,
    /// Tells the open web pages what changed.
    teller: notices::Teller,
    /// What a test does right after the next write.
    #[cfg(test)]
    after_write: AfterWrite,
}

/// Runs once, when the next transaction has ended and the store is free again:
/// what someone else does at that moment, such as the scheduler.
#[cfg(test)]
#[derive(Default)]
struct AfterWrite(std::sync::Mutex<Option<Then>>);

#[cfg(test)]
type Then = Box<dyn FnOnce() + Send>;

#[cfg(test)]
impl std::fmt::Debug for AfterWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AfterWrite")
    }
}

/// Whether a ticket of the repository `?1` has the branch `?2`: its own, or
/// the head of the pull request it babysits when that is on the repository.
const HAS_BRANCH: &str = "(json_extract(data, '$.branch') = ?2
     OR (json_extract(data, '$.head_ref') = ?2
         AND COALESCE(json_extract(data, '$.push_to'), ?1) = ?1 COLLATE NOCASE))";

/// Run `f` as a part of the transaction that is open on `c`.
fn join<T>(c: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    c.execute_batch("SAVEPOINT part")?;
    let out = f(c);
    if out.is_ok() {
        c.execute_batch("RELEASE part")?;
    } else if !c.is_autocommit() {
        // SQLite itself ends the transaction on some errors, such as a full disk.
        crate::scheduler::log_err(
            c.execute_batch("ROLLBACK TO part; RELEASE part")
                .map_err(Into::into),
            "cannot undo a part of a transaction",
        );
    }
    out
}

/// A fork-first ticket whose pull request is still inside the fork:
/// `Ticket::fork_first_unpromoted`, from the implementation payload
/// (`fork_first`, `promotion.upstream_pr`) and the `kind` column (every fork
/// issue works on the fork first). Never NULL, so that it can be negated.
/// Its `pr_number` is a pull request of the fork, not of the ticket's `repo`.
const IN_FORK: &str = "coalesce(
    coalesce(json_extract(data, '$.data.goal'), 'implement') = 'implement'
    AND (json_extract(data, '$.data.fork_first') = 1
         OR substr(coalesce(kind, ''), 1, 5) = 'fork:')
    AND json_extract(data, '$.data.promotion.upstream_pr') IS NULL, 0)";

fn terminal_states() -> String {
    State::ALL
        .into_iter()
        .filter(|s| s.is_terminal())
        .map(|s| format!("'{s}'"))
        .collect::<Vec<_>>()
        .join(",")
}

/// A ticket from its row's `data` and `version`. Its host is read on its
/// own: see `Ticket::host`.
fn decode(data: &str, version: i64) -> Result<Ticket> {
    let mut ticket: Ticket = serde_json::from_str(data).context("corrupt ticket row")?;
    let placed: crate::ticket::TicketHost =
        serde_json::from_str(data).context("corrupt ticket row")?;
    ticket.set_host(placed.host.as_deref());
    ticket.version = version;
    Ok(ticket)
}

/// An event about a ticket, saved with it ([`Store::save_with`]).
#[derive(Clone, Copy, Debug)]
pub struct Note<'a> {
    /// The workflow run and step it belongs to.
    pub run: Option<(i64, Option<i64>)>,
    pub kind: &'a str,
    pub payload: &'a Value,
}

impl<'a> Note<'a> {
    /// An event that belongs to no workflow run.
    pub const fn of(kind: &'a str, payload: &'a Value) -> Self {
        Self {
            run: None,
            kind,
            payload,
        }
    }
}

/// Someone else saved the ticket since this copy of it was read: an
/// operator who cancelled it while a job held it, or a job that moved it on
/// while an operator looked at it. Saving the copy would undo their change,
/// so the save is refused; read the ticket again and decide anew.
#[derive(Debug)]
pub struct Conflict {
    pub id: i64,
}

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ticket {} changed since it was read; try again", self.id)
    }
}

impl std::error::Error for Conflict {}

/// Write the ticket's row if it is still at the version the ticket was
/// read at, moving it to the next version. A ticket that works again,
/// because a person retried or guided it, holds its issue no longer (see
/// [`Store::hold`]).
fn write_ticket(c: &Connection, ticket: &Ticket) -> Result<()> {
    let data = serde_json::to_string(ticket)?;
    let changed = update_ticket_row(c, ticket, &data)?;
    if changed == 0 {
        return Err(Conflict { id: ticket.id }.into());
    }
    Ok(())
}

/// Run the row's UPDATE, turning a `tickets_open_item` violation (a finished
/// ticket brought back while another unfinished ticket holds its item) into a
/// clear reason instead of a bare SQLite error.
fn update_ticket_row(c: &Connection, ticket: &Ticket, data: &str) -> Result<usize> {
    match c.execute(
        "UPDATE tickets SET state = ?1, data = ?2, updated_at = ?3, version = version + 1,
         held = held AND ?1 IN (?6, ?7)
         WHERE id = ?4 AND version = ?5",
        params![
            ticket.state.as_str(),
            data,
            now(),
            ticket.id,
            ticket.version,
            State::Cancelled.as_str(),
            State::Done.as_str()
        ],
    ) {
        Ok(changed) => Ok(changed),
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
        {
            Err(anyhow!(
                "{} already has another unfinished ticket",
                ticket.reference()
            ))
        }
        Err(e) => Err(e.into()),
    }
}

/// Unsettled tickets of `repo` share an item once they take `kind`, with each
/// other or with a ticket that already has it, and the `tickets_open_item`
/// index would refuse the change. Keep the newest unfinished one of each item
/// and cancel the others, as the migration that built the index did.
fn cancel_unsettled_duplicates(c: &Connection, repo: &str, kind: &str) -> Result<usize> {
    let terminal = terminal_states();
    let same_item = "(t.kind IS NULL OR t.kind = ?2)";
    let find = format!(
        "SELECT t.id, MAX(n.id) FROM tickets t JOIN tickets n
         ON n.repo = t.repo COLLATE NOCASE AND (n.kind IS NULL OR n.kind = ?2)
         AND n.number = t.number AND n.id > t.id AND n.state NOT IN ({terminal})
         WHERE t.repo = ?1 COLLATE NOCASE AND {same_item}
         AND t.state NOT IN ({terminal}) GROUP BY t.id"
    );
    migrate::cancel_shadowed(c, &find, params![repo, kind])
}

/// Insert the row of a new ticket with an empty payload and give `ticket`
/// its id. The caller writes the payload with [`fill_new_row`] in the same
/// transaction, so no reader ever sees the empty row.
fn insert_ticket_row(c: &Connection, ticket: &mut Ticket) -> rusqlite::Result<()> {
    let at = now();
    c.execute(
        "INSERT INTO tickets (repo, number, kind, state, data, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, '{}', ?5, ?5)",
        params![
            ticket.repo,
            ticket.number,
            ticket.kind.name(),
            ticket.state.as_str(),
            at
        ],
    )?;
    ticket.id = c.last_insert_rowid();
    Ok(())
}

/// Write the payload of the row [`insert_ticket_row`] added and its first
/// event, in the transaction that added the row.
fn fill_new_row(tx: &Connection, ticket: &mut Ticket, event: &str, payload: &Value) -> Result<()> {
    write_ticket(tx, ticket)?;
    record_event(tx, ticket.id, &Note::of(event, payload))?;
    ticket.version += 1;
    Ok(())
}

/// Add an event only, for the migrations: they run before the tables of later
/// ones exist. Everything else uses [`record_event`].
fn insert_event(
    c: &Connection,
    ticket: i64,
    run: Option<(i64, Option<i64>)>,
    kind: &str,
    payload: &Value,
) -> Result<i64> {
    let payload = serde_json::to_string(payload)?;
    let (run, step) = run.unzip();
    c.execute(
        "INSERT INTO events (ticket_id, at, kind, payload, run_id, step_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![ticket, now(), kind, payload, run, step.flatten()],
    )?;
    Ok(c.last_insert_rowid())
}

/// Add an event and the notification it makes, if any. For a transaction.
fn record_event(c: &Connection, ticket: i64, note: &Note<'_>) -> Result<()> {
    let id = insert_event(c, ticket, note.run, note.kind, note.payload)?;
    notifications::event_recorded(c, id, ticket, note)
}

fn find_tool_event(
    c: &Connection,
    ticket: i64,
    tool_use_id: Option<&str>,
) -> rusqlite::Result<Option<(i64, String)>> {
    if let Some(id) = tool_use_id {
        c.query_row(
            "SELECT id, payload FROM events \
             WHERE ticket_id = ?1 AND kind = 'AGENT_TOOL' \
             AND json_extract(payload, '$.tool_use_id') = ?2 \
             ORDER BY id DESC LIMIT 1",
            params![ticket, id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
    } else {
        c.query_row(
            "SELECT id, payload FROM events \
             WHERE ticket_id = ?1 AND kind = 'AGENT_TOOL' \
             ORDER BY id DESC LIMIT 1",
            params![ticket],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
    }
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        // It holds the secrets set on the web page: only the daemon's user
        // may read it.
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .with_context(|| format!("cannot make {} private", path.display()))?;
        conn.busy_timeout(Duration::from_secs(10))?;
        conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        conn.execute_batch(SCHEMA)?;
        migrate::migrate(&conn)?;
        let mut store = Self {
            conn: ReentrantMutex::new(conn),
            teller: notices::Teller::default(),
            #[cfg(test)]
            after_write: AfterWrite::default(),
        };
        store.seed_roles()?;
        store.seed_workflows()?;
        store.seed_notifications()?;
        store.teller = notices::Teller::new(store.conn.get_mut())?;
        Ok(store)
    }

    fn with<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let c = self.conn.lock();
        let out = f(&c);
        self.teller.tell(&c);
        out
    }

    /// Run `f` in one transaction: all it writes is kept, or none when it
    /// fails. Inside [`Store::together`], or another write, it joins that one,
    /// and only what `f` itself wrote is undone when it fails. Before the
    /// transaction ends, the alerts of the tickets it wrote are brought in step.
    fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let out = self.with(|c| {
            if !c.is_autocommit() {
                return join(c, f);
            }
            // Takes the write lock at once: `f` may read before it writes, and
            // the CLI writes from a process of its own.
            let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
            let out = f(&tx)?;
            notifications::settle_written(&tx, &self.teller)?;
            tx.commit()?;
            Ok(out)
        });
        #[cfg(test)]
        self.run_after_write();
        out
    }

    /// Run `f` once, right after the next transaction has ended.
    #[cfg(test)]
    pub(crate) fn after_next_write(&self, f: impl FnOnce() + Send + 'static) {
        *crate::scheduler::lock(&self.after_write.0) = Some(Box::new(f));
    }

    #[cfg(test)]
    fn run_after_write(&self) {
        // A write inside another one has not ended the transaction.
        if !self.conn.lock().is_autocommit() {
            return;
        }
        let next = crate::scheduler::lock(&self.after_write.0).take();
        if let Some(f) = next {
            f();
        }
    }

    /// Make every store call in `f` in one transaction: all are kept, or none
    /// when `f` fails. Nobody else writes the store meanwhile. To save
    /// a ticket the caller goes on with, use [`Store::save_with`]: a ticket
    /// saved in `f` is at a version that is gone when `f` fails later.
    pub fn together<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.write(|_| f())
    }

    /// Queue a GitHub issue of `repo` unless an unfinished ticket for it
    /// already exists.
    pub fn claim(
        &self,
        repo: &str,
        number: u64,
        title: &str,
        origin: Origin,
    ) -> Result<Option<Ticket>> {
        let mut ticket = Ticket::new(0, repo.into(), number, title.into(), origin);
        let claimed = serde_json::json!({ "origin": origin });
        Ok(self.insert(&mut ticket, &claimed)?.then_some(ticket))
    }

    /// Add a new ticket with its `CLAIMED` event, unless an unfinished ticket
    /// for the same item exists, whatever its goal; gives `ticket` its id and
    /// returns whether it was added. The check and the insert run under
    /// separate locks, so two claims can both pass the check: the
    /// `tickets_open_item` index then refuses the second insert, which is
    /// reported the same way, as already claimed.
    fn insert(&self, ticket: &mut Ticket, claimed: &Value) -> Result<bool> {
        if self
            .open_ticket(&ticket.repo, &ticket.kind, ticket.number)?
            .is_some()
        {
            return Ok(false);
        }
        self.insert_row(ticket, claimed)
    }

    /// Insert the complete ticket and its `CLAIMED` event in one transaction,
    /// so no other claim ever reads a half-written row; `false` when the
    /// `tickets_open_item` index refuses it: another claim of the item won.
    fn insert_row(&self, ticket: &mut Ticket, claimed: &Value) -> Result<bool> {
        self.write(|tx| {
            match insert_ticket_row(tx, ticket) {
                Ok(()) => {}
                Err(rusqlite::Error::SqliteFailure(e, _))
                    if e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
                {
                    return Ok(false);
                }
                Err(e) => return Err(e.into()),
            }
            fill_new_row(tx, ticket, "CLAIMED", claimed)?;
            Ok(true)
        })
    }

    /// `insert_row` without the duplicate check, for tests that play the
    /// winner of a claim race.
    #[cfg(test)]
    pub(crate) fn insert_unchecked(&self, ticket: &mut Ticket) -> Result<bool> {
        self.insert_row(ticket, &serde_json::json!({ "origin": ticket.origin }))
    }

    /// A discussion of me/app on `title`, as `actions::start_discussion`
    /// adds it but without its Discuss run.
    #[cfg(test)]
    pub(crate) fn test_discussion(&self, title: &str) -> Result<Ticket> {
        let mut d = Ticket::new(0, "me/app".into(), 0, title.into(), Origin::Manual);
        d.state = State::Implementing;
        d.base = Some("main".into());
        let created = serde_json::json!({ "title": title });
        self.create_discussion(&mut d, &created, |n| format!("amaru/discuss-{n}"))?;
        Ok(d)
    }

    /// Queue a pull request for adoption: creates a ticket from a PR number,
    /// setting its PR number and branch so the lifecycle checks out the
    /// existing branch instead of creating one.
    pub fn claim_pr(&self, pr: &AdoptPr) -> Result<Option<Ticket>> {
        let mut ticket = Ticket::new(0, pr.repo.clone(), pr.number, pr.title.clone(), pr.origin);
        ticket.kind = Kind::PullRequest;
        ticket.work_on_pull(pr.number);
        ticket.branch = Some(pr.branch.clone());
        ticket.base = Some(pr.base.clone());
        let d = ticket.impl_data_mut_or_err()?;
        d.adopt_mode = Some(pr.adopt_mode);
        if pr.adopt_mode == crate::ticket::AdoptMode::Takeover {
            d.supersedes = Some(pr.number);
        }
        ticket.head_ref.clone_from(&pr.head_ref);
        ticket.push_to.clone_from(&pr.push_to);
        let claimed = serde_json::json!({ "origin": pr.origin, "pr": pr.number, "adopt_mode": pr.adopt_mode });
        Ok(self.insert(&mut ticket, &claimed)?.then_some(ticket))
    }

    /// The unfinished tickets that have pull request `pr` of `repo`, whatever
    /// their own number names: they opened it, adopted it or review it. Not
    /// ticket `but`, and not one whose pull request is still inside the fork
    /// ([`IN_FORK`]): that number is the fork's. At most one reviews it, and
    /// one works on it ([`may_share_pull`]).
    pub fn pull_owners(&self, repo: &str, pr: u64, but: i64) -> Result<Vec<Ticket>> {
        let sql = format!(
            "SELECT data, version FROM tickets WHERE repo = ?1 COLLATE NOCASE
             AND json_extract(data, '$.pr_number') = ?2 AND id <> ?3
             AND state NOT IN ({}) AND NOT {IN_FORK} ORDER BY id",
            terminal_states()
        );
        let rows: Vec<(String, i64)> = self.with(|c| {
            let mut stmt = c.prepare(&sql)?;
            let read = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?));
            let rows = stmt.query_map(params![repo, pr, but], read)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })?;
        rows.iter()
            .map(|(data, version)| decode(data, *version))
            .collect()
    }

    /// Queue the review of a pull request, unless an unfinished ticket has it
    /// already that it may not share it with ([`may_share_pull`]). Checked in the
    /// transaction that adds the ticket, as the adoption of one is, so that only
    /// one of the two wins.
    pub fn claim_review(&self, new: &NewReviewTicket) -> Result<Option<Ticket>> {
        let clashes = |t: &Ticket| {
            t.goal() == Goal::Review || !new.beside_work || t.origin == Origin::Adopted
        };
        let has_one = || {
            let owners = self.pull_owners(new.repo, new.pull.number, 0)?;
            Ok(owners.iter().any(clashes))
        };
        // Most often it has, and a read is enough to know.
        let has: Result<bool> = has_one();
        if has? {
            return Ok(None);
        }
        self.together(|| {
            if has_one()? {
                return Ok(None);
            }
            self.insert_review(new)
        })
    }

    fn insert_review(&self, new: &NewReviewTicket) -> Result<Option<Ticket>> {
        let (repo, pull) = (new.repo.to_owned(), new.pull);
        let mut ticket = Ticket::new(0, repo, pull.number, pull.title.clone(), new.origin);
        ticket.kind = Kind::PullRequest;
        let data = crate::ticket::ReviewData {
            author: Some(pull.author.clone()).filter(|a| !a.is_empty()),
            adopted_in: None,
        };
        ticket.data = crate::ticket::TicketData::Review(Box::new(data));
        ticket.work_on_pull(pull.number);
        let claimed = serde_json::json!({
            "origin": new.origin, "goal": Goal::Review.as_str(), "pr": pull.number,
        });
        Ok(self.insert(&mut ticket, &claimed)?.then_some(ticket))
    }

    /// Queue the backport of a merged pull request to a branch, unless an
    /// unfinished ticket does that already.
    pub fn claim_backport(&self, new: &NewBackport) -> Result<Option<Ticket>> {
        let (repo, pull) = (new.repo.to_owned(), new.pull);
        let mut ticket = Ticket::new(0, repo, pull.number, pull.title.clone(), new.origin);
        ticket.kind = Kind::Backport(new.onto.to_owned());
        ticket.data = crate::ticket::TicketData::Backport;
        ticket.base = Some(new.onto.to_owned());
        let claimed = serde_json::json!({
            "origin": new.origin, "goal": Goal::Backport.as_str(), "onto": new.onto,
        });
        Ok(self.insert(&mut ticket, &claimed)?.then_some(ticket))
    }

    /// Whether the item ever had a ticket, finished or not.
    pub fn had_ticket(&self, repo: &str, kind: &Kind, number: u64) -> Result<bool> {
        self.with(|c| {
            let sql = "SELECT EXISTS (SELECT 1 FROM tickets
                       WHERE repo = ?1 COLLATE NOCASE AND kind = ?2 AND number = ?3)";
            Ok(c.query_row(sql, params![repo, kind.name(), number], |r| r.get(0))?)
        })
    }

    /// Queue an issue of the given kind and goal, keeping its Jira key, unless
    /// an unfinished ticket for it already exists, whatever its goal.
    /// `--analyze` passes `Goal::Analyze` so the ticket is created with its
    /// goal from the start.
    pub fn claim_issue(&self, repo: &str, new: &NewIssue) -> Result<Option<Ticket>> {
        let mut ticket = Ticket::new(
            0,
            repo.into(),
            new.issue.number,
            new.issue.title.clone(),
            new.origin,
        );
        ticket.kind = new.kind.clone();
        ticket.key.clone_from(&new.issue.key);
        if new.goal == Goal::Analyze {
            ticket.set_analyze();
        } else if let Some(fork) = new.fork() {
            ticket.impl_data_mut_or_err()?.fork_first = true;
            ticket.push_to = Some(fork.to_owned());
        }
        let fork_first = new.goal != Goal::Analyze && new.fork().is_some();
        let claimed = serde_json::json!({
            "origin": new.origin, "goal": new.goal.as_str(), "fork_first": fork_first,
        });
        Ok(self.insert(&mut ticket, &claimed)?.then_some(ticket))
    }

    /// Queue a failed build, unless an unfinished ticket for its run exists.
    pub fn claim_build(&self, new: NewBuild) -> Result<Option<Ticket>> {
        let origin = Origin::Autonomous;
        let mut ticket = Ticket::new(0, new.repo, new.run, new.title, origin);
        ticket.kind = Kind::Build;
        ticket.body = new.body;
        ticket.impl_data_mut_or_err()?.build = Some(Box::new(new.build));
        let claimed = serde_json::json!({ "origin": origin, "run": new.run });
        Ok(self.insert(&mut ticket, &claimed)?.then_some(ticket))
    }

    /// Give the tickets of `repo` claimed before tickets had a kind the
    /// kind of the project's issues. The migration could tell only adopted
    /// pull requests and Jira issues apart; the rest depend on the project
    /// settings, which the database does not hold. A Jira issue has a key,
    /// which the migration already found: a row left without one in a
    /// project that moved to Jira was a GitHub issue.
    pub fn settle_kinds(&self, repo: &str, kind: &Kind) -> Result<usize> {
        let kind = match kind {
            Kind::Jira => Kind::GitHub,
            other => other.clone(),
        };
        self.write(|tx| {
            cancel_unsettled_duplicates(tx, repo, &kind.name())?;
            let settled = tx.execute(
                "UPDATE tickets SET kind = ?2, data = json_set(data, '$.kind', ?2),
                 version = version + 1
                 WHERE repo = ?1 COLLATE NOCASE AND kind IS NULL",
                params![repo, kind.name()],
            )?;
            Ok(settled)
        })
    }

    /// Make every ticket look claimed before tickets had a kind, as the
    /// migration leaves the ones it cannot tell.
    #[cfg(test)]
    pub fn unsettle_kinds(&self) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE tickets SET kind = NULL, data = json_remove(data, '$.kind')",
                [],
            )?;
            Ok(())
        })
    }

    /// Save the ticket unless someone else saved it since it was read: then
    /// fail with [`Conflict`] and leave the stored ticket as it is.
    pub fn save(&self, ticket: &mut Ticket) -> Result<()> {
        self.save_with(ticket, None, |_| Ok(()))
    }

    /// Save the ticket as [`Store::save`] does and record an event about
    /// it, of its workflow run and step if `run` is given, in one
    /// transaction: both are written or neither is.
    pub fn save_with_event(
        &self,
        ticket: &mut Ticket,
        run: Option<(i64, Option<i64>)>,
        kind: &str,
        payload: &Value,
    ) -> Result<()> {
        let note = Note { run, kind, payload };
        self.save_with(ticket, Some(&note), |_| Ok(()))
    }

    /// Save the ticket as [`Store::save`] does, with an event about it, and make
    /// the store calls in `also` (what the change means for its workflow run),
    /// in one transaction: all is written or nothing is. `also` must not save
    /// the ticket.
    pub fn save_with<T>(
        &self,
        ticket: &mut Ticket,
        note: Option<&Note<'_>>,
        also: impl FnOnce(&Ticket) -> Result<T>,
    ) -> Result<T> {
        let out = self.write(|c| {
            write_ticket(c, ticket)?;
            if let Some(n) = note {
                record_event(c, ticket.id, n)?;
            }
            also(ticket)
        })?;
        ticket.version += 1;
        Ok(out)
    }

    /// Save the ticket as cancelled by the operator, with an event about it,
    /// and hold its issue: the intake does not claim it again while it stays
    /// listed (see [`Store::is_held`] and [`Store::release_held`]). `also` is as
    /// in [`Store::save_with`].
    pub fn cancel(
        &self,
        ticket: &mut Ticket,
        payload: &Value,
        also: impl FnOnce(&Ticket) -> Result<()>,
    ) -> Result<()> {
        ticket.state = State::Cancelled;
        let note = Note::of("CANCELLED", payload);
        self.save_with(ticket, Some(&note), |t| {
            self.hold(t.id)?;
            also(t)
        })
    }

    /// Hold the item of a finished ticket, which the operator cancelled or
    /// whose pull request merged: the intake does not claim it again only
    /// because it is still listed.
    pub fn hold(&self, id: i64) -> Result<()> {
        self.with(|c| {
            c.execute("UPDATE tickets SET held = 1 WHERE id = ?1", [id])?;
            Ok(())
        })
    }

    /// Whether the item's latest ticket is one that holds it (see
    /// [`Store::hold`]). An unsettled ticket matches any kind, as in
    /// [`Store::open_ticket`].
    pub fn is_held(&self, repo: &str, kind: &Kind, number: u64) -> Result<bool> {
        self.with(|c| {
            let held: Option<bool> = c
                .query_row(
                    "SELECT held FROM tickets WHERE repo = ?1 COLLATE NOCASE
                     AND (kind = ?2 OR kind IS NULL) AND number = ?3
                     ORDER BY id DESC LIMIT 1",
                    params![repo, kind.name(), number],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(held.unwrap_or(false))
        })
    }

    /// The finished tickets that hold an item of this kind in `repo`: the
    /// latest ticket of each, as in [`Store::is_held`].
    pub fn held(&self, repo: &str, kind: &Kind) -> Result<Vec<Ticket>> {
        let rows: Vec<(String, i64)> = self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT data, version FROM tickets t WHERE held = 1
                 AND repo = ?1 COLLATE NOCASE AND (kind = ?2 OR kind IS NULL)
                 AND NOT EXISTS (SELECT 1 FROM tickets n WHERE n.id > t.id
                   AND n.repo = ?1 COLLATE NOCASE AND n.number = t.number
                   AND (n.kind = ?2 OR n.kind IS NULL))
                 ORDER BY id",
            )?;
            let rows =
                stmt.query_map(params![repo, kind.name()], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })?;
        rows.iter().map(|(d, v)| decode(d, *v)).collect()
    }

    /// Stop holding the item of a finished ticket: the intake may claim it
    /// when it is listed again. The ticket itself does not change, so its
    /// version stays.
    pub fn release_held(&self, id: i64) -> Result<()> {
        self.with(|c| {
            c.execute("UPDATE tickets SET held = 0 WHERE id = ?1", [id])?;
            Ok(())
        })
    }

    pub fn get(&self, id: i64) -> Result<Option<Ticket>> {
        let row: Option<(String, i64)> = self.with(|c| {
            Ok(c.query_row(
                "SELECT data, version FROM tickets WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?;
        row.map(|(data, version)| decode(&data, version))
            .transpose()
    }

    /// The unfinished ticket for an item of this kind, if there is one: a
    /// pull request and an issue with the same number are different items.
    /// A ticket whose kind is not settled yet (see [`Store::settle_kinds`])
    /// matches any kind, as every ticket did before kinds.
    pub fn open_ticket(&self, repo: &str, kind: &Kind, number: u64) -> Result<Option<Ticket>> {
        let sql = format!(
            "SELECT data, version FROM tickets WHERE repo = ?1 COLLATE NOCASE
             AND (kind = ?2 OR kind IS NULL)
             AND number = ?3 AND state NOT IN ({}) ORDER BY id DESC LIMIT 1",
            terminal_states()
        );
        let row: Option<(String, i64)> = self.with(|c| {
            Ok(c.query_row(&sql, params![repo, kind.name(), number], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?)
        })?;
        row.map(|(data, version)| decode(&data, version))
            .transpose()
    }

    /// Unfinished tickets stacked on the issue `number` of this kind, as any
    /// of their parents, or following it as a dependency of their integration
    /// branch that is not a parent yet (`Ticket::dependencies`), so that its
    /// publish wakes them. A child may stack on a ticket of another kind: an
    /// issue on the pull request ticket that adopted what it depends on, an
    /// adopted pull request on the issue that owns its base branch. Only fork
    /// issues stay apart, since their numbers are another repository's: a
    /// fork issue's children are not an upstream issue's with the same
    /// number. A ticket whose kind is not settled yet matches any kind, as in
    /// [`Store::open_ticket`]. `json_each` reads a row
    /// saved with one number as that number, and one saved with null as no
    /// parent.
    pub fn dependents(&self, repo: &str, kind: &Kind, number: u64) -> Result<Vec<Ticket>> {
        let sql = format!(
            "SELECT data, version FROM tickets WHERE repo = ?1 COLLATE NOCASE
             AND (kind IS NULL OR kind = ?2
                  OR (substr(?2, 1, 5) <> 'fork:' AND substr(kind, 1, 5) <> 'fork:'))
             AND (EXISTS (SELECT 1 FROM json_each(data, '$.stacked_on') WHERE value = ?3)
                  OR EXISTS (SELECT 1 FROM json_each(data, '$.integrating.dependencies') WHERE value = ?3))
             AND state NOT IN ({}) ORDER BY id",
            terminal_states()
        );
        let rows: Vec<(String, i64)> = self.with(|c| {
            let mut stmt = c.prepare(&sql)?;
            let args = params![repo, kind.name(), number];
            let rows = stmt.query_map(args, |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })?;
        rows.iter().map(|(d, v)| decode(d, *v)).collect()
    }

    /// Add a new discussion with its `CREATED` event, giving `ticket` its id
    /// and number, and the branch `branch` names from the number. Unlike
    /// [`Store::insert`], it does not look for an open ticket of the same
    /// number first: a discussion has no forge issue, so its number comes from
    /// its own `kind = 'discussion'` namespace and never stands for an issue or
    /// pull request. The number, the complete row and the event share one
    /// transaction, so two discussions started at once cannot take the same
    /// number and no reader sees a row without its payload.
    pub fn create_discussion(
        &self,
        ticket: &mut Ticket,
        created: &Value,
        branch: impl FnOnce(u64) -> String,
    ) -> Result<()> {
        ticket.kind = Kind::Discussion;
        self.write(|tx| {
            ticket.number = tx.query_row(
                "SELECT COALESCE(MAX(number), 0) + 1 FROM tickets
                 WHERE repo = ?1 COLLATE NOCASE AND kind = ?2",
                params![ticket.repo, ticket.kind.name()],
                |r| r.get(0),
            )?;
            ticket.branch = Some(branch(ticket.number));
            insert_ticket_row(tx, ticket)?;
            fill_new_row(tx, ticket, "CREATED", created)
        })
    }

    /// Whether a ticket for the item reached DONE: its pull request merged.
    /// An unsettled ticket matches any kind, as in [`Store::open_ticket`].
    pub fn was_done(&self, repo: &str, kind: &Kind, number: u64) -> Result<bool> {
        self.ended_in(repo, kind, number, State::Done)
    }

    /// Whether a ticket for the item was cancelled, as [`Store::was_done`].
    pub fn was_cancelled(&self, repo: &str, kind: &Kind, number: u64) -> Result<bool> {
        self.ended_in(repo, kind, number, State::Cancelled)
    }

    fn ended_in(&self, repo: &str, kind: &Kind, number: u64, state: State) -> Result<bool> {
        self.with(|c| {
            Ok(c.query_row(
                "SELECT EXISTS (SELECT 1 FROM tickets WHERE repo = ?1 COLLATE NOCASE
                 AND (kind = ?2 OR kind IS NULL) AND number = ?3 AND state = ?4)",
                params![repo, kind.name(), number, state.as_str()],
                |r| r.get(0),
            )?)
        })
    }

    /// Whether a ticket of `repo`, finished or not, had pull request `pr`;
    /// not one whose pull request is still inside the fork ([`IN_FORK`]).
    pub fn had_pull(&self, repo: &str, pr: u64) -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM tickets WHERE repo = ?1 COLLATE NOCASE
             AND json_extract(data, '$.pr_number') = ?2 AND NOT {IN_FORK})"
        );
        self.with(|c| Ok(c.query_row(&sql, params![repo, pr], |r| r.get(0))?))
    }

    /// The latest ticket for the item that is DONE with a pull request, which a
    /// workflow of the project's own can leave open. An unsettled ticket matches
    /// any kind, as in [`Store::open_ticket`].
    pub fn done_with_pr(&self, repo: &str, kind: &Kind, number: u64) -> Result<Option<Ticket>> {
        let row: Option<(String, i64)> = self.with(|c| {
            Ok(c.query_row(
                "SELECT data, version FROM tickets WHERE repo = ?1 COLLATE NOCASE
                 AND (kind = ?2 OR kind IS NULL) AND number = ?3 AND state = ?4
                 AND json_extract(data, '$.pr_number') IS NOT NULL
                 ORDER BY id DESC LIMIT 1",
                params![repo, kind.name(), number, State::Done.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?;
        row.map(|(data, version)| decode(&data, version))
            .transpose()
    }

    /// Whether a ticket for the item ran `workflow` to its end and is done
    /// without a pull request.
    pub fn ended_without_pr(
        &self,
        repo: &str,
        kind: &Kind,
        number: u64,
        workflow: &str,
    ) -> Result<bool> {
        self.with(|c| {
            Ok(c.query_row(
                "SELECT EXISTS (SELECT 1 FROM tickets t JOIN workflow_runs r ON r.ticket_id = t.id
                 WHERE t.repo = ?1 COLLATE NOCASE AND (t.kind = ?2 OR t.kind IS NULL)
                 AND t.number = ?3 AND t.state = ?4
                 AND json_extract(t.data, '$.pr_number') IS NULL
                 AND r.status = 'succeeded' AND r.workflow_id = ?5)",
                params![repo, kind.name(), number, State::Done.as_str(), workflow],
                |r| r.get(0),
            )?)
        })
    }

    /// The unfinished ticket whose pull request has `branch` of the repository
    /// `repo` itself as its head, not one of the same name in a fork.
    /// `push_repo` is where the project's tickets push by default.
    pub fn branch_owner(
        &self,
        repo: &str,
        branch: &str,
        push_repo: &str,
    ) -> Result<Option<Ticket>> {
        let sql = format!(
            "SELECT data, version FROM tickets WHERE repo = ?1 COLLATE NOCASE
             AND json_extract(data, '$.pr_number') IS NOT NULL
             AND COALESCE(json_extract(data, '$.head_ref'), json_extract(data, '$.branch')) = ?2
             AND COALESCE(json_extract(data, '$.push_to'), ?3) = ?1 COLLATE NOCASE
             AND state NOT IN ({}) ORDER BY id DESC LIMIT 1",
            terminal_states()
        );
        let row: Option<(String, i64)> = self.with(|c| {
            let read = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?));
            let args = params![repo, branch, push_repo];
            Ok(c.query_row(&sql, args, read).optional()?)
        })?;
        row.map(|(data, version)| decode(&data, version))
            .transpose()
    }

    /// The latest ticket `number` with `branch`, which another ticket is stacked
    /// on, in whatever state: the branch holds the same code once it ended.
    pub fn stack_parent(&self, repo: &str, number: u64, branch: &str) -> Result<Option<Ticket>> {
        let sql = format!(
            "SELECT data, version FROM tickets WHERE repo = ?1 COLLATE NOCASE
             AND {HAS_BRANCH} AND number = ?3 ORDER BY id DESC LIMIT 1"
        );
        let row: Option<(String, i64)> = self.with(|c| {
            let read = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?));
            Ok(c.query_row(&sql, params![repo, branch, number], read)
                .optional()?)
        })?;
        row.map(|(data, version)| decode(&data, version))
            .transpose()
    }

    /// The merged ticket `number` that a stacked branch sits on, by its
    /// `branch`; its base is where the change went. None while an unfinished
    /// ticket has the branch: a sibling for the same issue (a "Part of" PR that
    /// merged while the issue stays open and is claimed again) is not mistaken
    /// for the parent. Nor is an earlier merge of a branch that outlives them,
    /// such as a release branch, which was another ticket's.
    pub fn merged_parent(&self, repo: &str, number: u64, branch: &str) -> Result<Option<Ticket>> {
        let has_branch = format!("repo = ?1 COLLATE NOCASE AND {HAS_BRANCH}");
        let sql = format!(
            "SELECT data, version FROM tickets WHERE {has_branch} AND number = ?3 AND state = ?4
             AND NOT EXISTS (SELECT 1 FROM tickets WHERE {has_branch} AND state NOT IN ({}))
             ORDER BY id DESC LIMIT 1",
            terminal_states()
        );
        let row: Option<(String, i64)> = self.with(|c| {
            let read = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?));
            let args = params![repo, branch, number, State::Done.as_str()];
            Ok(c.query_row(&sql, args, read).optional()?)
        })?;
        row.map(|(data, version)| decode(&data, version))
            .transpose()
    }

    /// Whether a ticket other than the merged ticket `merged` still needs
    /// `branch` of `repo` on the remote, so that it must not be deleted:
    /// - an unfinished ticket with it as its own branch (the issue claimed
    ///   again), as its base (stacked on it), or as the base its pull
    ///   request still has on the forge (`retarget_pending`);
    /// - a cancelled ticket stacked on it with a pull request of its own:
    ///   cancelling leaves that pull request open, and deleting its base
    ///   would close it. When the branch is in a fork (`in_fork`), only one
    ///   whose pull request is still inside the fork ([`IN_FORK`]): no
    ///   upstream pull request can be based on it;
    /// - a cancelled ticket on the same branch claimed after `merged`: the
    ///   branch holds its unmerged work.
    pub fn branch_in_use(
        &self,
        repo: &str,
        branch: &str,
        merged: i64,
        in_fork: bool,
    ) -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM tickets WHERE repo = ?1 COLLATE NOCASE AND id != ?3 AND (
               (state NOT IN ({terminal}) AND (json_extract(data, '$.branch') = ?2
                  OR json_extract(data, '$.base') = ?2
                  OR json_extract(data, '$.retarget_pending') = ?2))
               OR (state = ?4 AND (NOT ?5 OR {IN_FORK}) AND json_extract(data, '$.pr_number') IS NOT NULL
                  AND (json_extract(data, '$.base') = ?2
                       OR json_extract(data, '$.retarget_pending') = ?2))
               OR (state = ?4 AND id > ?3 AND json_extract(data, '$.branch') = ?2)))",
            terminal = terminal_states()
        );
        let cancelled = State::Cancelled.as_str();
        self.with(|c| {
            let args = params![repo, branch, merged, cancelled, in_fork];
            Ok(c.query_row(&sql, args, |r| r.get(0))?)
        })
    }

    /// The merged tickets whose branch is still to be deleted from the remote.
    pub fn branches_to_delete(&self) -> Result<Vec<Ticket>> {
        let sql = format!(
            "SELECT data, version FROM tickets WHERE state = '{}'
             AND json_extract(data, '$.branch_to_delete') IS NOT NULL ORDER BY id LIMIT ?1",
            State::Done
        );
        self.query(&sql, i64::MAX)
    }

    /// Ended tickets whose integration branch could not be deleted, for a
    /// later poll to try again (`Integration::failures`).
    pub fn integrations_to_delete(&self) -> Result<Vec<Ticket>> {
        let sql = format!(
            "SELECT data, version FROM tickets WHERE state IN ({})
             AND json_extract(data, '$.integration.failures') > 0 ORDER BY id LIMIT ?1",
            terminal_states()
        );
        self.query(&sql, i64::MAX)
    }

    fn query(&self, sql: &str, limit: i64) -> Result<Vec<Ticket>> {
        let rows: Vec<(String, i64)> = self.with(|c| {
            let mut stmt = c.prepare(sql)?;
            let rows = stmt.query_map([limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })?;
        rows.iter().map(|(d, v)| decode(d, *v)).collect()
    }

    /// Every ticket that is not finished, oldest first.
    pub fn unfinished(&self) -> Result<Vec<Ticket>> {
        let sql = format!(
            "SELECT data, version FROM tickets WHERE state NOT IN ({}) ORDER BY id LIMIT ?1",
            terminal_states()
        );
        self.query(&sql, i64::MAX)
    }

    /// The most recent tickets with their times, newest first.
    pub fn listed(&self, limit: i64) -> Result<Vec<Listed>> {
        self.listed_where("1 = ?1", 1, limit)
    }

    /// One ticket with its times.
    pub fn get_listed(&self, id: i64) -> Result<Option<Listed>> {
        Ok(self.listed_where("id = ?1", id, 1)?.pop())
    }

    fn listed_where(&self, filter: &str, value: i64, limit: i64) -> Result<Vec<Listed>> {
        let sql = format!(
            "SELECT data, version, created_at, updated_at FROM tickets WHERE {filter}
             ORDER BY id DESC LIMIT ?2"
        );
        let rows: Vec<(String, i64, String, String)> = self.with(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params![value, limit], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })?;
        rows.into_iter()
            .map(|(data, version, created_at, updated_at)| {
                Ok(Listed {
                    ticket: decode(&data, version)?,
                    created_at,
                    updated_at,
                })
            })
            .collect()
    }

    /// The most recent tickets, newest first.
    pub fn recent(&self, limit: i64) -> Result<Vec<Ticket>> {
        self.query(
            "SELECT data, version FROM tickets ORDER BY id DESC LIMIT ?1",
            limit,
        )
    }

    pub fn event(&self, ticket: i64, kind: &str, payload: &Value) -> Result<()> {
        self.write(|c| record_event(c, ticket, &Note::of(kind, payload)))
    }

    /// When the newest event of a ticket was recorded, leaving out the kinds
    /// in `except`; `None` when it has none.
    pub fn last_event_at(&self, ticket: i64, except: &[&str]) -> Result<Option<String>> {
        let except = serde_json::to_string(except)?;
        self.with(|c| {
            Ok(c.query_row(
                "SELECT at FROM events WHERE ticket_id = ?1
                 AND kind NOT IN (SELECT value FROM json_each(?2))
                 ORDER BY id DESC LIMIT 1",
                params![ticket, except],
                |r| r.get(0),
            )
            .optional()?)
        })
    }

    /// Merge `extra` into the `AGENT_TOOL` event that matches `tool_use_id`,
    /// or the most recent one when no id is given.
    pub fn patch_tool_event(
        &self,
        ticket: i64,
        tool_use_id: Option<&str>,
        extra: &Value,
    ) -> Result<bool> {
        self.with(|c| {
            let row = find_tool_event(c, ticket, tool_use_id)?;
            let Some((id, json)) = row else {
                return Ok(false);
            };
            let mut payload: Value = serde_json::from_str(&json)?;
            if let (Some(obj), Some(ext)) = (payload.as_object_mut(), extra.as_object()) {
                obj.extend(ext.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
            let updated = serde_json::to_string(&payload)?;
            c.execute(
                "UPDATE events SET payload = ?1 WHERE id = ?2",
                params![updated, id],
            )?;
            Ok(true)
        })
    }

    /// Keep guidance for the ticket's agent until a turn delivers it.
    pub fn add_guidance(
        &self,
        ticket: i64,
        by: &str,
        text: &str,
        stopped: Option<&str>,
    ) -> Result<i64> {
        self.with(|c| {
            c.execute(
                "INSERT INTO guidance (ticket_id, at, by, text, stopped)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![ticket, now(), by, text, stopped],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    /// Guidance not yet given to the agent, oldest first.
    pub fn pending_guidance(&self, ticket: i64) -> Result<Vec<Guidance>> {
        self.guidance_where(ticket, "delivered_at IS NULL")
    }

    /// Guidance already given to the agent, oldest first: what a session that
    /// ends takes with it, unless the next one is told again.
    pub fn delivered_guidance(&self, ticket: i64) -> Result<Vec<Guidance>> {
        self.guidance_where(ticket, "delivered_at IS NOT NULL")
    }

    /// The ticket's guidance that `filter`, a fixed condition, selects.
    fn guidance_where(&self, ticket: i64, filter: &str) -> Result<Vec<Guidance>> {
        let sql = format!(
            "SELECT id, at, by, text, stopped FROM guidance
             WHERE ticket_id = ?1 AND {filter} ORDER BY id"
        );
        self.with(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map([ticket], |r| {
                Ok(Guidance {
                    id: r.get(0)?,
                    at: r.get(1)?,
                    by: r.get(2)?,
                    text: r.get(3)?,
                    stopped: r.get(4)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Whether the ticket has undelivered guidance that arrived after `since`:
    /// guidance the already-running job does not know about yet.
    pub fn has_guidance_since(&self, ticket: i64, since: &str) -> Result<bool> {
        self.with(|c| {
            let count: i64 = c.query_row(
                "SELECT COUNT(*) FROM guidance
                 WHERE ticket_id = ?1 AND delivered_at IS NULL AND at > ?2",
                params![ticket, since],
                |r| r.get(0),
            )?;
            Ok(count > 0)
        })
    }

    /// Record that these guidance entries went to the agent.
    pub fn deliver_guidance(&self, ids: &[i64]) -> Result<()> {
        let at = now();
        self.with(|c| {
            for id in ids {
                c.execute(
                    "UPDATE guidance SET delivered_at = ?1 WHERE id = ?2",
                    params![at, id],
                )?;
            }
            Ok(())
        })
    }

    /// Guidance that did not reach the agent after all waits for it again.
    pub fn take_back_guidance(&self, ids: &[i64]) -> Result<()> {
        self.with(|c| {
            for id in ids {
                c.execute(
                    "UPDATE guidance SET delivered_at = NULL WHERE id = ?1",
                    [id],
                )?;
            }
            Ok(())
        })
    }

    /// How far the ticket has read its reviewers' comments during the block
    /// that started at `blocked_at`. A cursor written during an earlier
    /// block does not count. Kept apart from the ticket row so that taking
    /// a comment neither moves `blocked_at` nor counts up the version.
    pub fn comment_cursor(&self, ticket: i64, blocked_at: &str) -> Result<Option<CommentCursor>> {
        let row: Option<(String, String)> = self.with(|c| {
            Ok(c.query_row(
                "SELECT at, ids FROM comment_cursors WHERE ticket_id = ?1 AND blocked_at = ?2",
                params![ticket, blocked_at],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?;
        row.map(|(at, ids)| {
            Ok(CommentCursor {
                at,
                ids: serde_json::from_str(&ids)?,
            })
        })
        .transpose()
    }

    /// Record how far the ticket has read its reviewers' comments during
    /// the block that started at `blocked_at`.
    pub fn set_comment_cursor(
        &self,
        ticket: i64,
        blocked_at: &str,
        cursor: &CommentCursor,
    ) -> Result<()> {
        let ids = serde_json::to_string(&cursor.ids)?;
        self.with(|c| {
            c.execute(
                "INSERT INTO comment_cursors (ticket_id, blocked_at, at, ids)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (ticket_id) DO UPDATE SET blocked_at = ?2, at = ?3, ids = ?4",
                params![ticket, blocked_at, cursor.at, ids],
            )?;
            Ok(())
        })
    }

    /// Ask for the ticket's next checks to be skipped, kept apart from the
    /// ticket row for the same reason as guidance.
    pub fn add_check_skip(&self, ticket: i64, by: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO check_skips (ticket_id, at, by) VALUES (?1, ?2, ?3)",
                params![ticket, now(), by],
            )?;
            Ok(())
        })
    }

    /// Requests to skip the ticket's checks not used yet, oldest first.
    pub fn pending_check_skips(&self, ticket: i64) -> Result<Vec<CheckSkip>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT id, at, by FROM check_skips
                 WHERE ticket_id = ?1 AND used_at IS NULL ORDER BY id",
            )?;
            let rows = stmt.query_map([ticket], |r| {
                Ok(CheckSkip {
                    id: r.get(0)?,
                    at: r.get(1)?,
                    by: r.get(2)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Whether the operator asked to skip the ticket's checks, and the
    /// request is not used yet.
    pub fn wants_check_skip(&self, ticket: i64) -> Result<bool> {
        self.with(|c| {
            let count: i64 = c.query_row(
                "SELECT COUNT(*) FROM check_skips WHERE ticket_id = ?1 AND used_at IS NULL",
                [ticket],
                |r| r.get(0),
            )?;
            Ok(count > 0)
        })
    }

    /// Use up the requests to skip the ticket's checks; who asked, when
    /// anyone did.
    pub fn take_check_skip(&self, ticket: i64) -> Result<Option<String>> {
        self.with(|c| {
            let by: Option<String> = c
                .query_row(
                    "SELECT by FROM check_skips WHERE ticket_id = ?1 AND used_at IS NULL
                     ORDER BY id DESC LIMIT 1",
                    [ticket],
                    |r| r.get(0),
                )
                .optional()?;
            if by.is_some() {
                c.execute(
                    "UPDATE check_skips SET used_at = ?1 WHERE ticket_id = ?2 AND used_at IS NULL",
                    params![now(), ticket],
                )?;
            }
            Ok(by)
        })
    }

    /// Events of a ticket with an id greater than `after`, oldest first.
    pub fn events(&self, ticket: i64, after: i64) -> Result<Vec<Event>> {
        self.events_where(ticket, after, None)
    }

    /// Events of a ticket after `after`, only those of a run when given.
    pub fn events_where(&self, ticket: i64, after: i64, run: Option<i64>) -> Result<Vec<Event>> {
        let rows = self.event_rows(
            "SELECT id, at, kind, payload, run_id, step_id FROM events
             WHERE ticket_id = ?1 AND id > ?2 AND (?3 IS NULL OR run_id = ?3) ORDER BY id",
            params![ticket, after, run],
        )?;
        parse_events(rows)
    }

    /// The latest event of `kind` that belongs to `run`.
    pub fn last_run_event(&self, ticket: i64, run: i64, kind: &str) -> Result<Option<Event>> {
        let rows = self.event_rows(
            "SELECT id, at, kind, payload, run_id, step_id FROM events
             WHERE ticket_id = ?1 AND run_id = ?2 AND kind = ?3 ORDER BY id DESC LIMIT 1",
            params![ticket, run, kind],
        )?;
        Ok(parse_events(rows)?.pop())
    }

    /// The latest event of `kind` of a run whose payload names the step `node`.
    pub fn last_node_event(&self, run: i64, kind: &str, node: &str) -> Result<Option<Event>> {
        let rows = self.event_rows(
            "SELECT id, at, kind, payload, run_id, step_id FROM events
             WHERE run_id = ?1 AND kind = ?2 AND json_extract(payload, '$.node') = ?3
             ORDER BY id DESC LIMIT 1",
            params![run, kind, node],
        )?;
        Ok(parse_events(rows)?.pop())
    }

    /// The latest event of `kind` of a ticket.
    pub fn last_event(&self, ticket: i64, kind: &str) -> Result<Option<Event>> {
        let rows = self.event_rows(
            "SELECT id, at, kind, payload, run_id, step_id FROM events
             WHERE ticket_id = ?1 AND kind = ?2 ORDER BY id DESC LIMIT 1",
            params![ticket, kind],
        )?;
        Ok(parse_events(rows)?.pop())
    }

    /// Whether the last agent turn in `session` has no end on record: the daemon
    /// stopped in the middle of it. A turn that resumes a session names it with
    /// its prompt, a new session is on record once the agent names it, and
    /// `AGENT_TURN` names both when the turn ends. One written before it did
    /// ends whatever ran. One with `cut_off` ended before the agent did
    /// anything about the turn cut off before it, which is then still open.
    pub fn turn_cut_off(&self, ticket: i64, session: &str) -> Result<bool> {
        let rows = self.event_rows(
            "SELECT id, at, kind, payload, run_id, step_id FROM events
             WHERE ticket_id = ?1 AND kind IN ('AGENT_PROMPT', 'AGENT_SESSION', 'AGENT_TURN')
               AND (json_extract(payload, '$.session') = ?2
                    OR json_extract(payload, '$.resumed') = ?2
                    OR (kind = 'AGENT_TURN' AND json_extract(payload, '$.session') IS NULL))
             ORDER BY id DESC LIMIT 1",
            params![ticket, session],
        )?;
        Ok(parse_events(rows)?
            .pop()
            .is_some_and(|e| e.kind != "AGENT_TURN" || e.payload["cut_off"] == true))
    }

    /// The guidance given to a turn that has no end on record, or none in which
    /// the agent did anything: the daemon stopped in the middle of it. A round of
    /// a pull request review keeps its guidance itself (`REVIEW_DIRECTED`). An
    /// `AGENT_TURN` without `worked` is older than that field, and counts as one
    /// that took the guidance up.
    pub fn interrupted_guidance(&self, ticket: i64) -> Result<Vec<i64>> {
        let rows = self.event_rows(
            "SELECT id, at, kind, payload, run_id, step_id FROM events
             WHERE ticket_id = ?1
               AND (kind IN ('GUIDANCE_DELIVERED', 'GUIDANCE_TAKEN_BACK',
                             'GUIDANCE_EXPIRED', 'REVIEW_DIRECTED')
                    OR (kind = 'AGENT_TURN'
                        AND coalesce(json_extract(payload, '$.worked'), 1) = 1))
             ORDER BY id DESC LIMIT 1",
            params![ticket],
        )?;
        let last = parse_events(rows)?.pop();
        let given = last.filter(|e| e.kind == "GUIDANCE_DELIVERED");
        let ids = given.and_then(|e| e.payload["ids"].as_array().cloned());
        let ids = ids.unwrap_or_default();
        Ok(ids.iter().filter_map(serde_json::Value::as_i64).collect())
    }

    /// Every event of `kind` of a ticket, oldest first.
    pub fn events_of_kind(&self, ticket: i64, kind: &str) -> Result<Vec<Event>> {
        let rows = self.event_rows(
            "SELECT id, at, kind, payload, run_id, step_id FROM events
             WHERE ticket_id = ?1 AND kind = ?2 ORDER BY id",
            params![ticket, kind],
        )?;
        parse_events(rows)
    }

    /// The last `limit` events of a ticket before `before` (or from the end),
    /// oldest first. Returns the events and whether more exist.
    pub fn events_before(
        &self,
        ticket: i64,
        before: Option<i64>,
        limit: i64,
        run: Option<i64>,
    ) -> Result<(Vec<Event>, bool)> {
        let rows = self.event_rows(
            "SELECT id, at, kind, payload, run_id, step_id FROM (
                 SELECT id, at, kind, payload, run_id, step_id FROM events
                 WHERE ticket_id = ?1
                   AND (?2 IS NULL OR id < ?2)
                   AND (?4 IS NULL OR run_id = ?4)
                 ORDER BY id DESC LIMIT ?3
             ) sub ORDER BY id",
            params![ticket, before, limit + 1, run],
        )?;
        let has_more = i64::try_from(rows.len()).is_ok_and(|n| n > limit);
        let skip = if has_more { 1 } else { 0 };
        parse_events(rows.into_iter().skip(skip).collect()).map(|e| (e, has_more))
    }

    fn event_rows(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<(Event, String)>> {
        self.with(|c| {
            let mut stmt = c.prepare(sql)?;
            let rows = stmt.query_map(params, |r| {
                let event = Event {
                    id: r.get(0)?,
                    at: r.get(1)?,
                    kind: r.get(2)?,
                    payload: Value::Null,
                    run_id: r.get(4)?,
                    step_id: r.get(5)?,
                };
                Ok((event, r.get(3)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
}

fn parse_events(rows: Vec<(Event, String)>) -> Result<Vec<Event>> {
    rows.into_iter()
        .map(|(mut event, payload)| {
            event.payload = serde_json::from_str(&payload)?;
            Ok(event)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("state/amaru.db")).unwrap();
        (dir, store)
    }

    #[test]
    fn claims_an_issue_once_while_unfinished() {
        let (_dir, store) = store();
        let ticket = store
            .claim("me/demo", 7, "Fix it", Origin::Manual)
            .unwrap()
            .unwrap();
        assert_eq!(ticket.state, State::Queued);
        assert!(
            store
                .claim("ME/demo", 7, "Fix it", Origin::Autonomous)
                .unwrap()
                .is_none()
        );
        assert!(!store.was_done("me/demo", &Kind::GitHub, 7).unwrap());
        let mut done = ticket;
        done.state = State::Done;
        store.save(&mut done).unwrap();
        assert!(store.was_done("ME/demo", &Kind::GitHub, 7).unwrap());
        assert!(!store.was_done("me/demo", &Kind::PullRequest, 7).unwrap());
        assert!(
            store
                .claim("me/demo", 7, "Again", Origin::Manual)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_ticket_keeps_its_host_through_the_store() {
        let (_dir, store) = store();
        let mut ticket = store
            .claim("me/app", 5, "Remote", Origin::Manual)
            .unwrap()
            .unwrap();
        assert_eq!(ticket.host(), None);
        ticket.set_host(Some("laptop"));
        store.save(&mut ticket).unwrap();
        let read = store.get(ticket.id).unwrap().unwrap();
        assert_eq!(read.host(), Some("laptop"));
        assert_eq!(store.unfinished().unwrap()[0].host(), Some("laptop"));
        let mut local = read;
        local.set_host(None);
        store.save(&mut local).unwrap();
        assert_eq!(store.get(ticket.id).unwrap().unwrap().host(), None);
    }

    #[test]
    fn dependents_finds_a_ticket_through_any_parent() {
        let (_dir, store) = store();
        let mut two = store
            .claim("me/app", 3, "Both", Origin::Manual)
            .unwrap()
            .unwrap();
        two.stacked_on = vec![1, 2];
        store.save(&mut two).unwrap();
        let found = |n| -> Vec<u64> {
            let deps = store.dependents("me/app", &Kind::GitHub, n).unwrap();
            deps.iter().map(|t| t.number).collect()
        };
        assert_eq!(found(1), [3]);
        assert_eq!(found(2), [3], "found through its second parent");
        assert!(found(3).is_empty());
    }

    /// An issue stacked on the pull request ticket that adopted what it
    /// depends on is that ticket's dependent, and the other way round; a
    /// fork issue's dependents stay apart.
    #[test]
    fn dependents_cross_kinds_except_fork_issues() {
        let (_dir, store) = store();
        let mut child = store
            .claim("me/app", 3, "Child", Origin::Manual)
            .unwrap()
            .unwrap();
        child.stacked_on = vec![50];
        store.save(&mut child).unwrap();
        let found = |kind: &Kind| store.dependents("me/app", kind, 50).unwrap().len();
        assert_eq!(found(&Kind::PullRequest), 1, "an adopted parent");
        assert_eq!(found(&Kind::GitHub), 1);
        assert_eq!(found(&Kind::Fork("bot/app".into())), 0, "a fork issue");
    }

    #[test]
    fn dependents_finds_a_ticket_through_a_pending_dependency() {
        let (_dir, store) = store();
        let mut both = store
            .claim("me/app", 3, "Both", Origin::Manual)
            .unwrap()
            .unwrap();
        both.stacked_on = vec![1, 2];
        both.follow(&[1, 2, 5]);
        store.save(&mut both).unwrap();
        let found = |n| store.dependents("me/app", &Kind::GitHub, n).unwrap().len();
        assert_eq!(found(5), 1, "found through a dependency not stacked on yet");
        assert_eq!(found(1), 1, "listed once when it is both");
        assert_eq!(found(6), 0);
    }

    /// Set ticket 4's stored `stacked_on` to the JSON `value`, as rows saved
    /// before it was a list hold it.
    fn store_stacked_on(store: &Store, value: &str) {
        let sql = format!(
            "UPDATE tickets SET data = json_set(data, '$.stacked_on', json('{value}')) WHERE number = 4"
        );
        store
            .with(|c| {
                c.execute(&sql, [])?;
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn dependents_reads_rows_saved_with_one_number_or_null() {
        let (_dir, store) = store();
        let mut old = store
            .claim("me/app", 4, "Old", Origin::Manual)
            .unwrap()
            .unwrap();
        store.save(&mut old).unwrap();
        let found = |n| store.dependents("me/app", &Kind::GitHub, n).unwrap().len();
        store_stacked_on(&store, "2");
        assert_eq!(found(2), 1, "an old row with one number");
        assert_eq!(store.get(old.id).unwrap().unwrap().stacked_on, [2]);
        store_stacked_on(&store, "null");
        assert_eq!(found(2), 0, "an old row with null");
        assert!(store.get(old.id).unwrap().unwrap().stacked_on.is_empty());
    }

    #[test]
    fn identifies_the_merged_parent_by_its_number_and_branch() {
        let (_dir, store) = store();
        let branch = "amaru/1-fix";
        let mut done = store
            .claim("me/app", 1, "Fix", Origin::Manual)
            .unwrap()
            .unwrap();
        done.branch = Some(branch.into());
        done.state = State::Done;
        store.save(&mut done).unwrap();
        // A DONE ticket owns the branch and no live one does: the parent merged.
        let merged = |repo: &str, number: u64, branch: &str| {
            let parent = store.merged_parent(repo, number, branch).unwrap();
            parent.is_some()
        };
        assert!(merged("me/app", 1, branch));
        assert!(merged("ME/APP", 1, branch));
        assert!(!merged("me/app", 1, "amaru/other"));
        assert!(!merged("me/app", 2, branch), "another ticket's merge");
        // The issue is claimed again on the same branch (a merged "Part of" PR
        // left the issue open). The parent this branch stacks on is now the
        // live ticket, so it must not count as merged.
        let mut again = store
            .claim("me/app", 1, "Fix", Origin::Manual)
            .unwrap()
            .unwrap();
        again.branch = Some(branch.into());
        store.save(&mut again).unwrap();
        assert!(!merged("me/app", 1, branch));
    }

    /// A merged parent on `amaru/1-fix` and a ticket for issue `number`.
    fn merged_and(store: &Store, number: u64) -> (Ticket, Ticket) {
        let mut parent = store
            .claim("me/app", 1, "Fix", Origin::Manual)
            .unwrap()
            .unwrap();
        parent.branch = Some("amaru/1-fix".into());
        parent.state = State::Done;
        store.save(&mut parent).unwrap();
        let other = store
            .claim("me/app", number, "More", Origin::Manual)
            .unwrap()
            .unwrap();
        (parent, other)
    }

    #[test]
    fn a_branch_is_in_use_until_its_stacked_ticket_retargeted_on_the_forge() {
        let (_dir, store) = store();
        let branch = "amaru/1-fix";
        let (parent, mut child) = merged_and(&store, 2);
        let in_use = |s: &Store| s.branch_in_use("ME/APP", branch, parent.id, false).unwrap();
        // Only the merged ticket names it: free to delete.
        assert!(!in_use(&store));
        child.branch = Some("amaru/2-more".into());
        child.base = Some(branch.into());
        child.stacked_on = vec![1];
        child.work_on_pull(101);
        store.save(&mut child).unwrap();
        assert!(in_use(&store));
        // Retargeted onto main, but the forge has not moved the pull request.
        child.base = Some("main".into());
        child.stacked_on = Vec::new();
        child.retarget_pending = Some(crate::ticket::BranchName::boxed(branch));
        store.save(&mut child).unwrap();
        assert!(in_use(&store));
        child.retarget_pending = None;
        store.save(&mut child).unwrap();
        assert!(!in_use(&store));
        // Cancelled before it retargeted: its pull request is still open.
        child.base = Some(branch.into());
        child.state = State::Cancelled;
        store.save(&mut child).unwrap();
        assert!(in_use(&store));
        // Unless the branch is in a fork: no upstream pull request can be
        // based on it, so the cancelled one does not keep it forever.
        let in_fork = store.branch_in_use("me/app", branch, parent.id, true);
        assert!(!in_fork.unwrap());
        // Without a pull request, nothing would close.
        child.clear_pr();
        store.save(&mut child).unwrap();
        assert!(!in_use(&store));
    }

    /// A cancelled ticket stacked on a branch of the fork keeps it while its
    /// pull request is still inside the fork, which deleting its base closes.
    #[test]
    fn a_fork_branch_is_in_use_by_a_cancelled_pull_request_inside_the_fork() {
        let (_dir, store) = store();
        let branch = "amaru/1-fix";
        let (parent, mut child) = merged_and(&store, 2);
        child.base = Some(branch.into());
        child.work_on_pull(101);
        child.state = State::Cancelled;
        store.save(&mut child).unwrap();
        let in_fork = |s: &Store| s.branch_in_use("me/app", branch, parent.id, true).unwrap();
        assert!(!in_fork(&store));
        child.impl_data_mut_or_err().unwrap().fork_first = true;
        child.push_to = Some("bot/app".into());
        store.save(&mut child).unwrap();
        assert!(in_fork(&store));
    }

    #[test]
    fn a_branch_is_in_use_by_a_later_ticket_on_it_even_cancelled() {
        let (_dir, store) = store();
        let branch = "amaru/1-fix";
        // An attempt cancelled before the merged one does not hold it.
        let mut earlier = store
            .claim("me/app", 1, "Fix", Origin::Manual)
            .unwrap()
            .unwrap();
        earlier.branch = Some(branch.into());
        earlier.state = State::Cancelled;
        store.save(&mut earlier).unwrap();
        let (parent, mut again) = merged_and(&store, 1);
        let in_use = |s: &Store| s.branch_in_use("me/app", branch, parent.id, true).unwrap();
        assert!(!in_use(&store));
        // Claimed again on the same branch: its work is there, live or not.
        again.branch = Some(branch.into());
        store.save(&mut again).unwrap();
        assert!(in_use(&store));
        again.state = State::Cancelled;
        store.save(&mut again).unwrap();
        assert!(in_use(&store));
    }

    #[test]
    fn lists_the_merged_tickets_whose_branch_is_still_to_delete() {
        let (_dir, store) = store();
        let mut owed = store
            .claim("me/app", 1, "Fix", Origin::Manual)
            .unwrap()
            .unwrap();
        owed.branch_to_delete = Some(Box::new(crate::ticket::BranchToDelete {
            branch: "amaru/1-fix".into(),
            head: "abc".into(),
            failures: 0,
        }));
        store.save(&mut owed).unwrap();
        // Not merged yet.
        assert!(store.branches_to_delete().unwrap().is_empty());
        owed.state = State::Done;
        store.save(&mut owed).unwrap();
        let mut settled = store
            .claim("me/app", 2, "Fix", Origin::Manual)
            .unwrap()
            .unwrap();
        settled.state = State::Done;
        store.save(&mut settled).unwrap();
        let ids: Vec<i64> = store
            .branches_to_delete()
            .unwrap()
            .iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ids, [owed.id]);
    }

    fn issue(number: u64) -> crate::forge::Issue {
        crate::forge::Issue {
            number,
            title: "t".into(),
            ..crate::forge::Issue::default()
        }
    }

    fn claim_analysis(store: &Store, number: u64) -> Option<Ticket> {
        let issue = issue(number);
        let new = NewIssue {
            kind: &Kind::GitHub,
            issue: &issue,
            goal: Goal::Analyze,
            origin: Origin::Manual,
            fork_first: None,
        };
        store.claim_issue("me/app", &new).unwrap()
    }

    /// The goal is stored once, as the tag of the payload: an analysis reads
    /// back as one, and the row has no flat `goal` key.
    #[test]
    fn an_analysis_round_trips_with_its_goal_in_the_payload() {
        let (_dir, store) = store();
        let ticket = claim_analysis(&store, 1).unwrap();
        let stored = store.get(ticket.id).unwrap().unwrap();
        assert_eq!(stored.goal(), Goal::Analyze);
        assert_eq!(stored.data, crate::ticket::TicketData::Analyze);
        let json: Value = store
            .with(|c| {
                let data: String =
                    c.query_row("SELECT data FROM tickets WHERE id = ?1", [ticket.id], |r| {
                        r.get(0)
                    })?;
                Ok(serde_json::from_str(&data)?)
            })
            .unwrap();
        assert_eq!(json["data"]["goal"], "analyze");
        assert!(json.get("goal").is_none(), "{json}");
    }

    /// The `tickets_open_item` index refuses a second unfinished ticket for an
    /// item even when the code check is bypassed.
    #[test]
    fn the_index_refuses_a_duplicate_open_item() {
        let (_dir, store) = store();
        store
            .claim("me/app", 1, "t", Origin::Manual)
            .unwrap()
            .unwrap();
        let raw = store.with(|c| {
            c.execute(
                "INSERT INTO tickets (repo, number, kind, state, data, created_at, updated_at)
                 VALUES ('ME/app', 1, 'github', 'QUEUED', '{}', '', '')",
                [],
            )?;
            Ok(())
        });
        assert!(raw.is_err(), "the index must refuse a duplicate open item");
    }

    /// A claim that passed the duplicate check but lost the race to another
    /// claim of the item is reported as already claimed, not as an error.
    #[test]
    fn a_lost_race_is_already_claimed() {
        let (_dir, store) = store();
        let first = store
            .claim("me/app", 1, "t", Origin::Manual)
            .unwrap()
            .unwrap();
        // The other claim inserts between this one's check and its insert.
        let mut loser = Ticket::new(0, "me/app".into(), 1, "t".into(), Origin::Manual);
        let lost = store.insert_row(&mut loser, &json!({})).unwrap();
        assert!(!lost);
        let open = store
            .open_ticket("me/app", &Kind::GitHub, 1)
            .unwrap()
            .unwrap();
        assert_eq!(open.id, first.id);
        assert_eq!(store.listed(10).unwrap().len(), 1);
    }

    /// One unfinished ticket per item, whatever its goal: an analysis and an
    /// implementation of one issue would share a branch and a worktree.
    #[test]
    fn an_analysis_and_an_implementation_of_one_item_do_not_coexist() {
        let (_dir, store) = store();
        store
            .claim("me/app", 1, "t", Origin::Manual)
            .unwrap()
            .unwrap();
        assert!(claim_analysis(&store, 1).is_none());
        let (_dir2, store) = self::store();
        claim_analysis(&store, 2).unwrap();
        assert!(
            store
                .claim("me/app", 2, "t", Origin::Manual)
                .unwrap()
                .is_none()
        );
    }

    /// Two unfinished tickets of an item whose kind is not settled yet do
    /// not collide in the index; settling their kind keeps the newest and
    /// cancels the other instead of failing the reload.
    #[test]
    fn settling_kinds_cancels_a_duplicate_open_item() {
        let (_dir, store) = store();
        let mut old = store
            .claim("me/app", 1, "t", Origin::Manual)
            .unwrap()
            .unwrap();
        old.state = State::Cancelled;
        store.save(&mut old).unwrap();
        let new = store
            .claim("me/app", 1, "t", Origin::Manual)
            .unwrap()
            .unwrap();
        store.unsettle_kinds().unwrap();
        store
            .with(|c| {
                let revive = "UPDATE tickets SET state = 'QUEUED',
                    data = json_set(data, '$.state', 'QUEUED') WHERE id = ?1";
                Ok(c.execute(revive, [old.id])?)
            })
            .unwrap();
        assert_eq!(store.settle_kinds("me/app", &Kind::GitHub).unwrap(), 2);
        let old = store.get(old.id).unwrap().unwrap();
        assert_eq!(old.state, State::Cancelled);
        assert_eq!(store.get(new.id).unwrap().unwrap().state, State::Queued);
        assert_eq!(event_kinds(&store, old.id).last().unwrap(), "CANCELLED");
    }

    /// Bringing back a cancelled ticket while another unfinished ticket holds
    /// its item is refused with a clear error, not a bare SQLite one.
    #[test]
    fn reviving_a_ticket_into_a_taken_item_is_refused() {
        let (_dir, store) = store();
        let mut old = store
            .claim("me/app", 1, "t", Origin::Manual)
            .unwrap()
            .unwrap();
        old.state = State::Cancelled;
        store.save(&mut old).unwrap();
        store
            .claim("me/app", 1, "t", Origin::Manual)
            .unwrap()
            .unwrap();
        old.state = State::Queued;
        let error = format!("{:#}", store.save(&mut old).unwrap_err());
        assert!(
            error.contains("already has another unfinished ticket"),
            "{error}"
        );
    }

    /// A discussion's own `Kind::Discussion` keeps it apart from the issue that
    /// shares its number: `open_ticket` and `was_done` separate the two, so a
    /// discussion never hides issue `#N` from intake or makes it look done. Its
    /// number comes from the `kind = 'discussion'` namespace.
    #[test]
    fn a_discussion_does_not_hide_the_issue_of_the_same_number() {
        let (_dir, store) = store();
        let issue = store
            .claim("me/app", 1, "Issue one", Origin::Manual)
            .unwrap()
            .unwrap();
        let mut d = store.test_discussion("First").unwrap();
        assert_eq!((d.number, d.kind.clone()), (1, Kind::Discussion));
        assert_eq!(d.branch.as_deref(), Some("amaru/discuss-1"));
        // The row is complete as soon as it exists: it decodes, with its event.
        let stored = store.get(d.id).unwrap().unwrap();
        assert_eq!((stored.number, stored.title.as_str()), (1, "First"));
        let events = store.events(d.id, 0).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "CREATED");
        assert_eq!(store.test_discussion("Second").unwrap().number, 2);
        let did = d.id;
        // Issue #1 stays the GitHub ticket; the discussion has its own kind.
        let open = |k: &Kind| store.open_ticket("me/app", k, 1).unwrap().map(|t| t.id);
        assert_eq!(open(&Kind::GitHub), Some(issue.id));
        assert_eq!(open(&Kind::Discussion), Some(did));
        // Resolving the discussion does not make issue #1 look done.
        d.state = State::Done;
        store.save(&mut d).unwrap();
        assert!(!store.was_done("me/app", &Kind::GitHub, 1).unwrap());
        assert!(store.was_done("me/app", &Kind::Discussion, 1).unwrap());
    }

    /// A search finds a discussion by the name the page gives it, `~1` or
    /// `me/app ~ 1`, and `me/app#1` finds the issue only.
    #[test]
    fn finds_a_discussion_by_its_reference() {
        let (_dir, store) = store();
        let issue = store
            .claim("me/app", 1, "Issue one", Origin::Manual)
            .unwrap()
            .unwrap();
        let d = store.test_discussion("First").unwrap();
        let found = |q: &str| -> Vec<i64> {
            let query = page::TicketQuery {
                q: Some(q.into()),
                ..page::TicketQuery::default()
            };
            let page = store.tickets_page(&query, 10, 0).unwrap();
            let mut ids: Vec<i64> = page.iter().map(|l| l.ticket.id).collect();
            ids.sort_unstable();
            ids
        };
        assert_eq!(found("~1"), [d.id]);
        assert_eq!(found("~ 1"), [d.id]);
        assert_eq!(found("me/app ~ 1"), [d.id]);
        assert_eq!(found("me/app#1"), [issue.id]);
        let mut both = vec![issue.id, d.id];
        both.sort_unstable();
        assert_eq!(found("#1"), both);
    }

    /// Filtering by the goal `implement` lists the issue, not the discussion
    /// that keeps the default payload.
    #[test]
    fn the_implement_filter_leaves_discussions_out() {
        let (_dir, store) = store();
        let issue = store
            .claim("me/app", 1, "Issue one", Origin::Manual)
            .unwrap()
            .unwrap();
        store.test_discussion("First").unwrap();
        let query = page::TicketQuery {
            goal: Some("implement".into()),
            ..page::TicketQuery::default()
        };
        let found = store.tickets_page(&query, 10, 0).unwrap();
        let ids: Vec<i64> = found.iter().map(|l| l.ticket.id).collect();
        assert_eq!(ids, [issue.id]);
    }

    #[test]
    fn keeps_the_jira_key_of_a_claimed_issue() {
        let (_dir, store) = store();
        let issue = crate::forge::Issue {
            number: 12,
            key: Some("CAMEL-12".into()),
            title: "T".into(),
            ..crate::forge::Issue::default()
        };
        let ticket = store
            .claim_issue(
                "apache/camel",
                &NewIssue {
                    kind: &Kind::Jira,
                    issue: &issue,
                    goal: Goal::Implement,
                    origin: Origin::Manual,
                    fork_first: None,
                },
            )
            .unwrap()
            .unwrap();
        let stored = store.get(ticket.id).unwrap().unwrap();
        assert_eq!(stored.key.as_deref(), Some("CAMEL-12"));
        assert_eq!(stored.kind, Kind::Jira);
        assert_eq!(stored.reference(), "CAMEL-12");
        assert_eq!(stored.label(), "CAMEL-12");
    }

    fn adopt_pr(repo: &str, number: u64) -> AdoptPr {
        AdoptPr {
            repo: repo.into(),
            number,
            title: "PR".into(),
            branch: format!("amaru/adopt-{number}"),
            base: "main".into(),
            origin: Origin::Adopted,
            adopt_mode: crate::ticket::AdoptMode::Takeover,
            head_ref: None,
            push_to: None,
        }
    }

    /// The head of a pull request that a ticket adopted, on the repository
    /// itself or on `push_to`.
    fn babysat(store: &Store, number: u64, head: &str, push_to: Option<&str>) -> Ticket {
        let pr = AdoptPr {
            head_ref: Some(head.into()),
            push_to: push_to.map(Into::into),
            adopt_mode: crate::ticket::AdoptMode::Babysit,
            ..adopt_pr("me/app", number)
        };
        store.claim_pr(&pr).unwrap().unwrap()
    }

    #[test]
    fn finds_the_ticket_that_has_a_branch_of_the_repository() {
        let (_dir, store) = store();
        let mut one = babysat(&store, 1, "feature", None);
        babysat(&store, 2, "patch-1", Some("alice/app"));
        babysat(&store, 3, "maintained", Some("Me/App"));
        let owner = |branch: &str, push_repo: &str| {
            let found = store.branch_owner("ME/app", branch, push_repo).unwrap();
            found.map(|t| t.number)
        };
        assert_eq!(owner("feature", "me/app"), Some(1));
        assert_eq!(owner("feature", "bot/app"), None, "it is on the fork");
        assert_eq!(owner("patch-1", "me/app"), None, "it is on Alice's fork");
        assert_eq!(owner("maintained", "bot/app"), Some(3));
        let merged = || store.merged_parent("me/app", 1, "feature").unwrap();
        assert!(merged().is_none());
        one.state = State::Done;
        store.save(&mut one).unwrap();
        assert_eq!(owner("feature", "me/app"), None);
        assert_eq!(merged().and_then(|t| t.base).as_deref(), Some("main"));
    }

    #[test]
    fn a_pull_request_and_an_issue_with_one_number_are_two_tickets() {
        let (_dir, store) = store();
        let adopted = store.claim_pr(&adopt_pr("me/demo", 12)).unwrap().unwrap();
        let issue = crate::forge::Issue {
            number: 12,
            title: "Issue".into(),
            ..crate::forge::Issue::default()
        };
        let claimed = store.claim_issue(
            "me/demo",
            &NewIssue {
                kind: &Kind::Jira,
                issue: &issue,
                goal: Goal::Implement,
                origin: Origin::Manual,
                fork_first: None,
            },
        );
        let claimed = claimed.unwrap().unwrap();
        assert_ne!(adopted.id, claimed.id);
        let found = |kind: &Kind| store.open_ticket("me/demo", kind, 12).unwrap().unwrap().id;
        assert_eq!(found(&Kind::PullRequest), adopted.id);
        assert_eq!(found(&Kind::Jira), claimed.id);
        assert!(
            store
                .open_ticket("me/demo", &Kind::GitHub, 12)
                .unwrap()
                .is_none()
        );
    }

    /// Write a database from before ticket kinds, with these tickets.
    fn database_before_kinds(path: &Path, rows: &[(&str, u64, Value)]) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        for (id, (repo, number, extra)) in (1..).zip(rows) {
            let ticket = Ticket::new(id, (*repo).into(), *number, "T".into(), Origin::Manual);
            let mut data = serde_json::to_value(ticket).unwrap();
            let fields = data.as_object_mut().unwrap();
            fields.remove("kind");
            for (k, v) in extra.as_object().unwrap() {
                fields.insert(k.clone(), v.clone());
            }
            conn.execute(
                "INSERT INTO tickets (repo, number, state, data, created_at, updated_at)
                 VALUES (?1, ?2, 'QUEUED', ?3, '', '')",
                params![repo, number, data.to_string()],
            )
            .unwrap();
        }
    }

    /// Each ticket's kind column, and the kind its data reads back as.
    fn stored_kinds(store: &Store) -> Vec<(Option<String>, Kind)> {
        let columns: Vec<(i64, Option<String>)> = store
            .with(|c| {
                let mut stmt = c.prepare("SELECT id, kind FROM tickets ORDER BY id")?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .unwrap();
        columns
            .into_iter()
            .map(|(id, column)| (column, store.get(id).unwrap().unwrap().kind))
            .collect()
    }

    /// A ticket not settled yet still blocks a second claim of its number
    /// and still tells it was done, as before kinds.
    #[test]
    fn unsettled_tickets_match_any_kind() {
        let (_dir, store) = store();
        let mut ticket = store
            .claim("me/app", 4, "T", Origin::Manual)
            .unwrap()
            .unwrap();
        store.unsettle_kinds().unwrap();
        let jira = Kind::Jira;
        assert!(store.open_ticket("me/app", &jira, 4).unwrap().is_some());
        let issue = crate::forge::Issue {
            number: 4,
            ..crate::forge::Issue::default()
        };
        let again = store.claim_issue(
            "me/app",
            &NewIssue {
                kind: &jira,
                issue: &issue,
                goal: Goal::Implement,
                origin: Origin::Manual,
                fork_first: None,
            },
        );
        assert!(again.unwrap().is_none());
        ticket.kind = Kind::default();
        ticket.state = State::Done;
        store.save(&mut ticket).unwrap();
        assert!(store.was_done("me/app", &Kind::PullRequest, 4).unwrap());
    }

    /// A project that moved from GitHub issues to Jira settles its old,
    /// keyless tickets as GitHub issues; tests for another repository are
    /// not done for the same number of a new one.
    #[test]
    fn settling_keeps_keyless_tickets_github_and_external_repos_apart() {
        let (_dir, store) = store();
        let old = store
            .claim("me/app", 12, "T", Origin::Manual)
            .unwrap()
            .unwrap();
        store.unsettle_kinds().unwrap();
        assert_eq!(store.settle_kinds("me/app", &Kind::Jira).unwrap(), 1);
        let settled = store.get(old.id).unwrap().unwrap();
        assert_eq!(settled.kind, Kind::GitHub);
        assert_eq!(settled.reference(), "me/app#12");
        let lib = Kind::External("org/lib".into());
        let issue = crate::forge::Issue {
            number: 4,
            ..crate::forge::Issue::default()
        };
        let new = NewIssue {
            kind: &lib,
            issue: &issue,
            goal: Goal::Implement,
            origin: Origin::Manual,
            fork_first: None,
        };
        let mut done = store.claim_issue("me/tests", &new).unwrap().unwrap();
        done.state = State::Done;
        store.save(&mut done).unwrap();
        assert!(store.was_done("me/tests", &lib, 4).unwrap());
        let moved = Kind::External("org/new".into());
        assert!(!store.was_done("me/tests", &moved, 4).unwrap());
    }

    /// An adopted pull request, an issue that took over another pull
    /// request, a Jira issue, and two issues whose kind only the project
    /// settings tell.
    #[test]
    fn migration_backfills_ticket_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("amaru.db");
        database_before_kinds(
            &path,
            &[
                ("me/app", 7, json!({"origin": "adopted", "pr_number": 7})),
                ("me/app", 3, json!({"origin": "adopted", "pr_number": 9})),
                ("me/jira", 5, json!({"origin": "manual", "key": "APP-5"})),
                ("me/tests", 4, json!({"origin": "autonomous"})),
                ("me/app", 8, json!({"origin": "manual", "key": null})),
            ],
        );
        let store = Store::open(&path).unwrap();
        let pr = (Some("pull_request".to_owned()), Kind::PullRequest);
        let jira = (Some("jira".to_owned()), Kind::Jira);
        let unknown = (None, Kind::GitHub);
        let before = [&pr, &unknown, &jira, &unknown, &unknown].map(Clone::clone);
        assert_eq!(stored_kinds(&store), before);
        let tests = Kind::External("org/lib".into());
        assert_eq!(store.settle_kinds("ME/tests", &tests).unwrap(), 1);
        assert_eq!(store.settle_kinds("me/app", &Kind::GitHub).unwrap(), 2);
        assert_eq!(store.settle_kinds("me/app", &Kind::GitHub).unwrap(), 0);
        let github = (Some("github".to_owned()), Kind::GitHub);
        let external = (Some("external:org/lib".to_owned()), tests.clone());
        let after = [pr, github.clone(), jira, external, github];
        assert_eq!(stored_kinds(&store), after);
        let open = |kind: &Kind, n| store.open_ticket("me/app", kind, n).unwrap().is_some();
        assert!(open(&Kind::PullRequest, 7) && !open(&Kind::GitHub, 7));
        assert!(open(&Kind::GitHub, 3) && open(&Kind::GitHub, 8));
        assert!(store.open_ticket("me/tests", &tests, 4).unwrap().is_some());
    }

    /// A cursor belongs to one block: a later block of the ticket does not
    /// read it.
    #[test]
    fn keeps_a_comment_cursor_per_block() {
        let (_dir, store) = store();
        let ticket = store
            .claim("me/demo", 1, "T", Origin::Milestone)
            .unwrap()
            .unwrap();
        assert_eq!(store.comment_cursor(ticket.id, "t1").unwrap(), None);
        let cursor = CommentCursor {
            at: "2026-01-01T00:00:05Z".into(),
            ids: vec!["1".into(), "2".into()],
        };
        store.set_comment_cursor(ticket.id, "t1", &cursor).unwrap();
        assert_eq!(store.comment_cursor(ticket.id, "t1").unwrap(), Some(cursor));
        assert_eq!(store.comment_cursor(ticket.id, "t2").unwrap(), None);
        let later = CommentCursor {
            at: "2026-01-02T00:00:00Z".into(),
            ids: vec!["3".into()],
        };
        store.set_comment_cursor(ticket.id, "t2", &later).unwrap();
        assert_eq!(store.comment_cursor(ticket.id, "t1").unwrap(), None);
        assert_eq!(store.comment_cursor(ticket.id, "t2").unwrap(), Some(later));
    }

    /// A database from before the cursors (version 10) gets their table,
    /// and its blocked tickets have no cursor: they read from `blocked_at`.
    #[test]
    fn migration_adds_comment_cursors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("amaru.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            migrate::migrate_to(&conn, 10).unwrap();
        }
        database_before_kinds(&path, &[("me/app", 7, json!({"state": "BLOCKED"}))]);
        let store = Store::open(&path).unwrap();
        let version: usize = store
            .with(|c| Ok(c.query_row("PRAGMA user_version", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(version, migrate::latest());
        assert_eq!(store.comment_cursor(1, "t").unwrap(), None);
        let cursor = CommentCursor {
            at: "t".into(),
            ids: vec![],
        };
        store.set_comment_cursor(1, "t", &cursor).unwrap();
        assert_eq!(store.comment_cursor(1, "t").unwrap(), Some(cursor));
    }

    #[test]
    fn saves_and_reloads_every_field() {
        let (_dir, store) = store();
        let mut ticket = store
            .claim("me/demo", 1, "T", Origin::Milestone)
            .unwrap()
            .unwrap();
        ticket.state = State::AwaitingReview;
        ticket.session_id = Some("abc".into());
        ticket.work_on_pull(12);
        ticket.handled_feedback.push("review-1".into());
        store.save(&mut ticket).unwrap();
        assert_eq!(store.get(ticket.id).unwrap(), Some(ticket.clone()));
        assert_eq!(store.unfinished().unwrap(), vec![ticket.clone()]);
        assert_eq!(store.recent(5).unwrap().len(), 1);
    }

    fn event_kinds(store: &Store, ticket: i64) -> Vec<String> {
        let events = store.events(ticket, 0).unwrap();
        events.into_iter().map(|e| e.kind).collect()
    }

    #[test]
    fn a_reopened_ticket_holds_its_issue_no_longer() {
        let (_dir, store) = store();
        let mut ticket = store
            .claim("me/demo", 1, "T", Origin::Autonomous)
            .unwrap()
            .unwrap();
        let held = || store.is_held("ME/demo", &Kind::GitHub, 1).unwrap();
        store.cancel(&mut ticket, &json!({}), |_| Ok(())).unwrap();
        assert!(held());
        assert!(!store.is_held("me/demo", &Kind::PullRequest, 1).unwrap());
        store.save(&mut ticket).unwrap();
        assert!(held(), "a save of the cancelled ticket let go of the issue");
        ticket.state = State::Queued;
        store.save(&mut ticket).unwrap();
        // Cancelled another way, as when its pull request is closed.
        ticket.state = State::Cancelled;
        store.save(&mut ticket).unwrap();
        assert!(!held());
    }

    #[test]
    fn refuses_to_save_a_ticket_someone_saved_since_it_was_read() {
        let (_dir, store) = store();
        let mut job = store
            .claim("me/demo", 1, "T", Origin::Manual)
            .unwrap()
            .unwrap();
        let mut operator = store.get(job.id).unwrap().unwrap();
        operator.state = State::Cancelled;
        store
            .save_with_event(&mut operator, None, "CANCELLED", &json!({}))
            .unwrap();
        job.state = State::Implementing;
        let error = store.save(&mut job).unwrap_err();
        assert!(error.is::<Conflict>());
        let error = store
            .save_with_event(&mut job, None, "STATE", &json!({}))
            .unwrap_err();
        assert!(error.is::<Conflict>());
        let stored = store.get(job.id).unwrap().unwrap();
        assert_eq!(stored.state, State::Cancelled);
        assert_eq!(event_kinds(&store, job.id), ["CLAIMED", "CANCELLED"]);
        let mut fresh = stored;
        fresh.state = State::Queued;
        store.save(&mut fresh).unwrap();
        store.save(&mut fresh).unwrap();
        assert_eq!(store.get(job.id).unwrap(), Some(fresh));
    }

    #[test]
    fn saves_a_ticket_stored_before_tickets_had_versions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let ticket = Ticket::new(1, "me/demo".into(), 1, "T".into(), Origin::Manual);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute(
                "INSERT INTO tickets (repo, number, state, data, created_at, updated_at)
                 VALUES ('me/demo', 1, 'QUEUED', ?1, 'x', 'x')",
                [serde_json::to_string(&ticket).unwrap()],
            )
            .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let mut stored = store.get(1).unwrap().unwrap();
        assert_eq!((stored.version, stored.title.as_str()), (0, "T"));
        stored.state = State::Preparing;
        store.save(&mut stored).unwrap();
        assert_eq!(store.get(1).unwrap().unwrap().version, 1);
    }

    #[test]
    fn records_events_in_order() {
        let (_dir, store) = store();
        let ticket = store
            .claim("me/demo", 1, "T", Origin::Manual)
            .unwrap()
            .unwrap();
        store
            .event(ticket.id, "STATE", &json!({"to": "PREPARING"}))
            .unwrap();
        let events = store.events(ticket.id, 0).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, "CLAIMED");
        assert_eq!(events[1].payload["to"], "PREPARING");
        assert_eq!(store.events(ticket.id, events[0].id).unwrap().len(), 1);
    }

    #[test]
    fn paginates_events_backward_with_has_more() {
        let (_dir, store) = store();
        let ticket = store
            .claim("me/demo", 1, "T", Origin::Manual)
            .unwrap()
            .unwrap();
        for i in 0..4 {
            store.event(ticket.id, "STATE", &json!({ "i": i })).unwrap();
        }
        // 5 events total: 1 CLAIMED + 4 STATE.
        let (page, has_more) = store.events_before(ticket.id, None, 3, None).unwrap();
        assert_eq!(page.len(), 3);
        assert!(has_more);
        assert!(page[0].id < page[2].id);
        let (page2, has_more2) = store
            .events_before(ticket.id, Some(page[0].id), 3, None)
            .unwrap();
        assert_eq!(page2.len(), 2);
        assert!(!has_more2);
        assert!(page2.iter().all(|e| e.id < page[0].id));
    }

    #[test]
    fn keeps_guidance_until_it_is_delivered() {
        let (_dir, store) = store();
        let ticket = store
            .claim("me/demo", 1, "T", Origin::Manual)
            .unwrap()
            .unwrap();
        let first = store
            .add_guidance(ticket.id, "web", "use ring", None)
            .unwrap();
        store
            .add_guidance(ticket.id, "web", "skip docs", Some("stuck"))
            .unwrap();
        let pending = store.pending_guidance(ticket.id).unwrap();
        assert_eq!(pending.len(), 2);
        assert_eq!(pending[0].text, "use ring");
        store.deliver_guidance(&[first]).unwrap();
        let pending = store.pending_guidance(ticket.id).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].text, "skip docs");
        assert!(store.pending_guidance(99).unwrap().is_empty());
    }

    /// The project `me/demo`, and three runtimes to choose from.
    fn add_demo(store: &Store) {
        use crate::settings::{AgentSettings, DriverKind};
        for (name, driver) in [
            ("claude", DriverKind::Claude),
            ("codex", DriverKind::Codex),
            ("bob", DriverKind::Bob),
        ] {
            let runtime = AgentSettings::bare(driver, name);
            store.save_runtime(name, &runtime).unwrap();
        }
        let demo = "repo: me/demo\nagent: claude\n";
        let demo = store.save_project(&serde_yaml::from_str(demo).unwrap());
        demo.unwrap();
    }

    #[test]
    fn keeps_agent_choices_per_ticket_and_project() {
        let (_dir, store) = store();
        add_demo(&store);
        let claimed = store.claim("me/demo", 4, "Work", Origin::Manual);
        let ticket = AgentScope::Ticket(claimed.unwrap().unwrap().id);
        let project = AgentScope::Project("Me/Demo".into());
        assert_eq!(store.chosen_agent(&ticket).unwrap(), None);
        store.choose_agent(&ticket, Some("claude")).unwrap();
        store.choose_agent(&ticket, Some("codex")).unwrap();
        store.choose_agent(&project, Some("bob")).unwrap();
        assert_eq!(
            store.chosen_agent(&ticket).unwrap().as_deref(),
            Some("codex")
        );
        let same = AgentScope::Project("me/demo".into());
        assert_eq!(store.chosen_agent(&same).unwrap().as_deref(), Some("bob"));
        store.choose_agent(&same, None).unwrap();
        assert_eq!(store.chosen_agent(&project).unwrap(), None);
        assert_eq!(store.chosen_agent(&AgentScope::Ticket(5)).unwrap(), None);
        // A choice goes with the runtime it names.
        assert!(store.delete_runtime("codex").unwrap());
        assert_eq!(store.chosen_agent(&ticket).unwrap(), None);
        assert!(store.choose_agent(&ticket, Some("codex")).is_err());
    }

    #[test]
    fn claims_a_pr_for_adoption() {
        let (_dir, store) = store();
        let adopt = |title: String| AdoptPr {
            repo: "me/demo".into(),
            number: 42,
            title,
            branch: "fix-bug".into(),
            base: "main".into(),
            origin: Origin::Adopted,
            adopt_mode: crate::ticket::AdoptMode::Babysit,
            head_ref: Some("feature/fix".into()),
            push_to: Some("contributor/demo".into()),
        };
        let ticket = store.claim_pr(&adopt("Fix bug".into())).unwrap().unwrap();
        assert_eq!(ticket.origin, Origin::Adopted);
        assert_eq!(ticket.pr_number(), Some(42));
        assert_eq!(ticket.branch.as_deref(), Some("fix-bug"));
        assert_eq!(ticket.base.as_deref(), Some("main"));
        assert_eq!(
            ticket.impl_data().unwrap().adopt_mode,
            Some(crate::ticket::AdoptMode::Babysit)
        );
        assert_eq!(ticket.head_ref.as_deref(), Some("feature/fix"));
        assert_eq!(ticket.push_to.as_deref(), Some("contributor/demo"));
        assert!(store.claim_pr(&adopt("Again".into())).unwrap().is_none());
        let mut done = ticket;
        done.state = State::Done;
        store.save(&mut done).unwrap();
        assert!(store.claim_pr(&adopt("Again".into())).unwrap().is_some());
    }

    /// A fork-first ticket of `me/app` whose pull request is `bot/app#5`,
    /// before it is promoted.
    fn in_fork_pull_5(store: &Store) -> Ticket {
        let mut ticket = store
            .claim("me/app", 9, "In the fork", Origin::Manual)
            .unwrap()
            .unwrap();
        ticket.impl_data_mut_or_err().unwrap().fork_first = true;
        ticket.push_to = Some("bot/app".into());
        ticket.work_on_pull(5);
        ticket.state = State::AwaitingReview;
        store.save(&mut ticket).unwrap();
        ticket
    }

    #[test]
    fn a_pull_request_inside_the_fork_is_not_upstreams() {
        let (_dir, store) = store();
        let mut ticket = in_fork_pull_5(&store);
        assert!(store.pull_owners("me/app", 5, 0).unwrap().is_empty());
        assert!(!store.had_pull("me/app", 5).unwrap());
        ticket.impl_data_mut_or_err().unwrap().promotion =
            Some(Box::new(crate::ticket::Promotion {
                fork_pr: 5,
                upstream_pr: Some(5),
                ..Default::default()
            }));
        store.save(&mut ticket).unwrap();
        let owners = store.pull_owners("me/app", 5, 0).unwrap();
        let ids: Vec<i64> = owners.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![ticket.id]);
        assert!(store.had_pull("me/app", 5).unwrap());
    }

    #[test]
    fn lists_tickets_with_their_times() {
        let (_dir, store) = store();
        store.claim("me/a", 1, "one", Origin::Manual).unwrap();
        store.claim("me/a", 2, "two", Origin::Manual).unwrap();
        let all = store.listed(10).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].ticket.number, 2);
        assert!(!all[0].created_at.is_empty());
        let one = store.get_listed(all[1].ticket.id).unwrap().unwrap();
        assert_eq!(one.ticket.title, "one");
        assert!(store.get_listed(99).unwrap().is_none());
        let json = serde_json::to_value(&one).unwrap();
        assert_eq!(json["number"], 1);
        assert!(json["updated_at"].is_string());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn patches_tool_event_by_id() {
        let (_dir, store) = store();
        let ticket = store
            .claim("me/demo", 1, "T", Origin::Manual)
            .unwrap()
            .unwrap();
        store
            .event(
                ticket.id,
                "AGENT_TOOL",
                &json!({"tool": "Bash", "input": "ls", "tool_use_id": "t1"}),
            )
            .unwrap();
        store
            .event(
                ticket.id,
                "AGENT_TOOL",
                &json!({"tool": "Read", "input": "f.rs", "tool_use_id": "t2"}),
            )
            .unwrap();
        // Patch t1, not the most recent (t2).
        let patched = store
            .patch_tool_event(ticket.id, Some("t1"), &json!({"output": "file.txt"}))
            .unwrap();
        assert!(patched);
        let events = store.events(ticket.id, 0).unwrap();
        let t1 = events
            .iter()
            .find(|e| e.payload["tool_use_id"] == "t1")
            .unwrap();
        let t2 = events
            .iter()
            .find(|e| e.payload["tool_use_id"] == "t2")
            .unwrap();
        assert_eq!(t1.payload["output"], "file.txt");
        assert!(t2.payload.get("output").is_none());
    }

    #[test]
    fn patches_last_tool_event_without_id() {
        let (_dir, store) = store();
        let ticket = store
            .claim("me/demo", 2, "T", Origin::Manual)
            .unwrap()
            .unwrap();
        store
            .event(ticket.id, "AGENT_TOOL", &json!({"tool": "Bash"}))
            .unwrap();
        let patched = store
            .patch_tool_event(ticket.id, None, &json!({"output": "ok"}))
            .unwrap();
        assert!(patched);
        let events = store.events(ticket.id, 0).unwrap();
        let tool = events.iter().find(|e| e.kind == "AGENT_TOOL").unwrap();
        assert_eq!(tool.payload["output"], "ok");
    }

    #[test]
    fn patch_returns_false_when_no_event_matches() {
        let (_dir, store) = store();
        let ticket = store
            .claim("me/demo", 3, "T", Origin::Manual)
            .unwrap()
            .unwrap();
        let patched = store
            .patch_tool_event(ticket.id, Some("missing"), &json!({"output": "x"}))
            .unwrap();
        assert!(!patched);
    }

    #[test]
    fn patch_is_a_noop_when_payload_is_not_an_object() {
        let (_dir, store) = store();
        let ticket = store
            .claim("me/demo", 4, "T", Origin::Manual)
            .unwrap()
            .unwrap();
        // Insert an AGENT_TOOL event whose payload is a string (not a JSON object).
        store
            .event(ticket.id, "AGENT_TOOL", &json!("plain"))
            .unwrap();
        // Patching succeeds (found the row) but does not change the payload.
        let patched = store
            .patch_tool_event(ticket.id, None, &json!({"output": "x"}))
            .unwrap();
        assert!(patched);
        let events = store.events(ticket.id, 0).unwrap();
        let tool = events.iter().find(|e| e.kind == "AGENT_TOOL").unwrap();
        assert_eq!(tool.payload, json!("plain"));
    }

    #[test]
    fn calls_made_together_are_all_kept_or_all_undone() {
        let (_dir, store) = store();
        let ticket = store
            .claim("me/demo", 1, "T", Origin::Manual)
            .unwrap()
            .unwrap();
        let kinds = || -> Vec<String> {
            let events = store.events(ticket.id, 0).unwrap();
            events.into_iter().map(|e| e.kind).collect()
        };
        let event = |kind: &str| store.event(ticket.id, kind, &json!({}));
        // A part that fails is undone alone when its caller goes on.
        store
            .together(|| {
                event("ONE")?;
                let part: Result<()> = store.together(|| {
                    event("TWO")?;
                    Err(anyhow!("part"))
                });
                assert!(part.is_err());
                event("THREE")
            })
            .unwrap();
        assert_eq!(kinds(), ["CLAIMED", "ONE", "THREE"]);
        let failed: Result<()> = store.together(|| {
            store.together(|| event("FOUR"))?;
            Err(anyhow!("all"))
        });
        assert!(failed.is_err());
        assert_eq!(kinds(), ["CLAIMED", "ONE", "THREE"]);
    }

    #[test]
    fn a_ticket_whose_save_failed_can_be_saved_again() {
        let (_dir, store) = store();
        let mut ticket = store
            .claim("me/demo", 1, "T", Origin::Manual)
            .unwrap()
            .unwrap();
        ticket.state = State::Preparing;
        let failed: Result<()> = store.save_with(&mut ticket, None, |_| Err(anyhow!("run")));
        assert!(failed.is_err());
        assert_eq!(store.get(ticket.id).unwrap().unwrap().state, State::Queued);
        store.save(&mut ticket).unwrap();
        assert_eq!(store.get(ticket.id).unwrap(), Some(ticket));
    }
}
