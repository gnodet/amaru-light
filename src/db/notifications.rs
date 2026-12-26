//! Notifications: what the classifier (`crate::notify`) found worth telling,
//! with its read and resolved state.
//!
//! A notification is written in the transaction of the event or cron log that
//! caused it, and points at that source without copying its payload. At most
//! one unresolved notification exists per subject: a repeat updates it. Read
//! state belongs to the daemon, not to a person: Amaru has one API token and
//! no user accounts, so everyone who uses the page shares it.

use super::{Store, decode, now, terminal_states};
use crate::{
    notify::{self, Draft, Effect, Severity},
    ticket::{State, Ticket},
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

/// The table, its subject index and the sources already applied.
pub(super) const SCHEMA: &str = "
CREATE TABLE notifications (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    subject TEXT NOT NULL,
    source TEXT NOT NULL,
    kind TEXT NOT NULL,
    severity TEXT NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    ticket_id INTEGER REFERENCES tickets (id),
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
CREATE UNIQUE INDEX notifications_open ON notifications (subject) WHERE resolved_at IS NULL;
CREATE INDEX notifications_unread ON notifications (read_at);
CREATE TABLE notification_sources (
    source TEXT PRIMARY KEY,
    notification_id INTEGER NOT NULL
) WITHOUT ROWID;
";

/// One notification, as the API shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Notification {
    pub id: i64,
    /// Such as `ticket:12:attention`.
    pub subject: String,
    /// The last source applied: `event:<id>` or `cron_log:<id>`.
    pub source: String,
    /// The kind of the source that supplied the text.
    pub kind: String,
    pub severity: Severity,
    pub title: String,
    pub description: String,
    pub ticket_id: Option<i64>,
    pub run_id: Option<i64>,
    pub step_id: Option<i64>,
    pub cron_job_id: Option<i64>,
    pub repo: Option<String>,
    /// How many sources it merges.
    pub count: i64,
    pub created_at: String,
    pub updated_at: String,
    pub read_at: Option<String>,
    pub resolved_at: Option<String>,
}

/// Which notifications a list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotificationFilter {
    #[default]
    All,
    Unread,
    /// Not resolved yet: alerts still waiting, and the others.
    Unresolved,
}

impl NotificationFilter {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "" | "all" => Some(Self::All),
            "unread" => Some(Self::Unread),
            "unresolved" => Some(Self::Unresolved),
            _ => None,
        }
    }

    const fn condition(self) -> &'static str {
        match self {
            Self::All => "1",
            Self::Unread => "read_at IS NULL",
            Self::Unresolved => "resolved_at IS NULL",
        }
    }
}

/// What a notification points at, besides its source.
#[derive(Clone, Debug, Default)]
pub(super) struct About {
    pub ticket_id: Option<i64>,
    pub run_id: Option<i64>,
    pub step_id: Option<i64>,
    pub cron_job_id: Option<i64>,
    pub repo: Option<String>,
}

impl About {
    fn ticket(ticket: &Ticket, run: Option<(i64, Option<i64>)>) -> Self {
        let (run_id, step_id) = run.unzip();
        Self {
            ticket_id: Some(ticket.id),
            run_id,
            step_id: step_id.flatten(),
            cron_job_id: None,
            repo: Some(ticket.repo.clone()),
        }
    }
}

/// A recorded event of a ticket, for [`on_event`].
pub(super) struct Recorded<'a> {
    pub id: i64,
    pub ticket: i64,
    pub run: Option<(i64, Option<i64>)>,
    pub kind: &'a str,
    pub payload: &'a Value,
}

/// Apply what the event `e`, just recorded, means for the notifications.
/// `known` is its ticket as saved with it, if the caller has it; otherwise it
/// is read, but only for an event kind that may matter.
pub(super) fn on_event(c: &Connection, known: Option<&Ticket>, e: &Recorded<'_>) -> Result<()> {
    if e.kind == "INTERVENTION_ANSWERED" {
        return settle(c, e.ticket, None);
    }
    if !notify::concerns(e.kind) {
        return Ok(());
    }
    let read;
    let ticket = match known {
        Some(t) => t,
        None => match read_ticket(c, e.ticket)? {
            Some(t) => {
                read = t;
                &read
            }
            None => return Ok(()),
        },
    };
    let effect = notify::classify(e.kind, e.payload, ticket);
    apply(
        c,
        &format!("event:{}", e.id),
        &effect,
        &About::ticket(ticket, e.run),
    )
}

fn read_ticket(c: &Connection, id: i64) -> Result<Option<Ticket>> {
    let row: Option<(String, i64)> = c
        .query_row(
            "SELECT data, version FROM tickets WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    row.map(|(data, version)| decode(&data, version))
        .transpose()
}

/// Apply an effect once per source: a source applied before changes nothing,
/// after a restart too.
pub(super) fn apply(c: &Connection, source: &str, effect: &Effect, about: &About) -> Result<()> {
    if effect.draft.is_some() {
        let fresh = c.execute(
            "INSERT OR IGNORE INTO notification_sources (source, notification_id) VALUES (?1, 0)",
            [source],
        )?;
        if fresh == 0 {
            return Ok(());
        }
    }
    let at = now();
    for subject in &effect.resolves {
        resolve(c, subject, &at)?;
    }
    if let Some(draft) = &effect.draft {
        let new = Applied {
            source,
            draft,
            about,
            at: &at,
        };
        let id = upsert(c, &new)?;
        c.execute(
            "UPDATE notification_sources SET notification_id = ?2 WHERE source = ?1",
            params![source, id],
        )?;
    }
    Ok(())
}

fn resolve(c: &Connection, subject: &str, at: &str) -> Result<()> {
    c.execute(
        "UPDATE notifications SET resolved_at = ?2 WHERE subject = ?1 AND resolved_at IS NULL",
        params![subject, at],
    )?;
    Ok(())
}

/// The text and severity a notification shows.
struct Shown {
    kind: String,
    severity: Severity,
    title: String,
    description: String,
}

/// A source applied to a notification: what it is, what it says, what it
/// points at, and when.
struct Applied<'a> {
    source: &'a str,
    draft: &'a Draft,
    about: &'a About,
    at: &'a str,
}

/// Merge the draft into the unresolved notification of its subject, or add
/// one. Returns the notification's id.
fn upsert(c: &Connection, new: &Applied<'_>) -> Result<i64> {
    let open: Option<(i64, String, String, String, String)> = c
        .query_row(
            "SELECT id, kind, severity, title, description FROM notifications
             WHERE subject = ?1 AND resolved_at IS NULL",
            [&new.draft.subject],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((id, kind, severity, title, description)) = open else {
        return insert(c, new);
    };
    let old = Shown {
        kind,
        severity: stored_severity(&severity),
        title,
        description,
    };
    merge(c, id, &old, new)?;
    Ok(id)
}

fn insert(c: &Connection, new: &Applied<'_>) -> Result<i64> {
    let (d, about) = (new.draft, new.about);
    c.execute(
        "INSERT INTO notifications (subject, source, kind, severity, title, description,
         ticket_id, run_id, step_id, cron_job_id, repo, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
        params![
            d.subject,
            new.source,
            d.kind,
            d.severity.as_str(),
            d.title,
            d.description,
            about.ticket_id,
            about.run_id,
            about.step_id,
            about.cron_job_id,
            about.repo,
            new.at
        ],
    )?;
    Ok(c.last_insert_rowid())
}

/// Count a repeat in: the more important severity and the more specific
/// text win. A repeat that changes nothing the user sees leaves a read
/// notification read.
fn merge(c: &Connection, id: i64, old: &Shown, new: &Applied<'_>) -> Result<()> {
    let d = new.draft;
    let severity = old.severity.min(d.severity);
    let text = if notify::outranks(&d.kind, &old.kind) {
        (&d.kind, &d.title, &d.description)
    } else {
        (&old.kind, &old.title, &old.description)
    };
    let (kind, title, description) = text;
    let seen = severity == old.severity && *title == old.title && *description == old.description;
    c.execute(
        "UPDATE notifications SET source = ?2, kind = ?3, severity = ?4, title = ?5,
         description = ?6, run_id = COALESCE(?7, run_id), step_id = COALESCE(?8, step_id),
         count = count + 1, updated_at = ?9, read_at = CASE WHEN ?10 THEN read_at END
         WHERE id = ?1",
        params![
            id,
            new.source,
            kind,
            severity.as_str(),
            title,
            description,
            new.about.run_id,
            new.about.step_id,
            new.at,
            seen
        ],
    )?;
    Ok(())
}

/// Resolve the ticket's alerts whose cause is gone: it waits for no review,
/// is not blocked and has no open intervention, or it is finished. `known` is
/// the ticket as just saved, if this is a save: the alert that stays is worded
/// as it is now.
pub(super) fn settle(c: &Connection, ticket: i64, known: Option<&Ticket>) -> Result<()> {
    let at = now();
    c.execute(
        &format!(
            "UPDATE notifications SET resolved_at = ?3 WHERE subject = ?2 AND resolved_at IS NULL
             AND NOT EXISTS (SELECT 1 FROM tickets WHERE id = ?1 AND state IN (?4, ?5))
             AND NOT {ASKS}"
        ),
        params![
            ticket,
            notify::attention(ticket),
            at,
            State::AwaitingReview.as_str(),
            State::Blocked.as_str()
        ],
    )?;
    let terminal = terminal_states();
    c.execute(
        &format!(
            "UPDATE notifications SET resolved_at = ?3 WHERE subject = ?2 AND resolved_at IS NULL
             AND EXISTS (SELECT 1 FROM tickets WHERE id = ?1 AND state IN ({terminal}))"
        ),
        params![ticket, notify::sign_in(ticket), at],
    )?;
    known.map_or(Ok(()), |t| retext(c, t, &at))
}

/// Whether the ticket has an open intervention, in SQL with the ticket as `?1`.
const ASKS: &str = "EXISTS (SELECT 1 FROM interventions i JOIN workflow_runs r ON r.id = i.run_id
                    WHERE r.ticket_id = ?1 AND i.status = 'open')";

/// An alert open while no intervention is says what the ticket, just saved,
/// waits for now: a rejection saves a new reason with no event, so the text of
/// the event that opened the alert may be out of date.
fn retext(c: &Connection, ticket: &Ticket, at: &str) -> Result<()> {
    let open: Option<(i64, String, String, String)> = c
        .query_row(
            &format!(
                "SELECT id, kind, title, description FROM notifications WHERE subject = ?2
                 AND resolved_at IS NULL AND NOT {ASKS}"
            ),
            params![ticket.id, notify::attention(ticket.id)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((id, kind, title, description)) = open else {
        return Ok(());
    };
    let Some(d) = notify::standing(ticket) else {
        return Ok(());
    };
    if (d.kind.as_str(), d.title.as_str(), d.description.as_str()) == (&kind, &title, &description)
    {
        return Ok(());
    }
    c.execute(
        "UPDATE notifications SET kind = ?2, severity = ?3, title = ?4, description = ?5,
         updated_at = ?6, read_at = CASE WHEN title = ?4 AND description = ?5 THEN read_at END
         WHERE id = ?1",
        params![id, d.kind, d.severity.as_str(), d.title, d.description, at],
    )?;
    Ok(())
}

/// The first start with notifications: each ticket that waits for a person
/// (for a review, unblocking or an open intervention) gets its alert, and
/// nothing is made of older history.
pub(super) fn seed(c: &Connection) -> Result<()> {
    let rows: Vec<(String, i64)> = c
        .prepare(&format!(
            "SELECT data, version FROM tickets t WHERE state IN (?1, ?2)
             OR {}",
            ASKS.replace("?1", "t.id")
        ))?
        .query_map(
            params![State::AwaitingReview.as_str(), State::Blocked.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<rusqlite::Result<_>>()?;
    for (data, version) in rows {
        let ticket = match decode(&data, version) {
            Ok(t) => t,
            Err(e) => {
                // One unreadable row must not stop the daemon from starting:
                // its ticket only misses its first alert.
                crate::scheduler::log(&format!("notifications: skipped a ticket: {e:#}"));
                continue;
            }
        };
        let effect = Effect {
            draft: first_alert(c, &ticket)?,
            resolves: Vec::new(),
        };
        let source = format!("ticket:{}:first_start", ticket.id);
        apply(c, &source, &effect, &About::ticket(&ticket, None))?;
    }
    Ok(())
}

/// The alert of a ticket at the first start: its open intervention says the
/// most, else what its state waits for.
fn first_alert(c: &Connection, ticket: &Ticket) -> Result<Option<Draft>> {
    let asked: Option<(String, String)> = c
        .query_row(
            "SELECT i.kind, s.node_id FROM interventions i
             JOIN workflow_runs r ON r.id = i.run_id JOIN step_runs s ON s.id = i.step_id
             WHERE r.ticket_id = ?1 AND i.status = 'open' ORDER BY i.id LIMIT 1",
            [ticket.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match asked {
        Some((kind, node)) => {
            let payload = serde_json::json!({ "kind": kind, "node": node });
            notify::classify("INTERVENTION_OPENED", &payload, ticket).draft
        }
        None => notify::standing(ticket),
    })
}

/// A severity read back from the table. Only this build writes the table, so
/// an unknown one is a bug: logged, and shown as `info` rather than failing
/// the whole list.
fn stored_severity(text: &str) -> Severity {
    Severity::parse(text).unwrap_or_else(|| {
        crate::scheduler::log(&format!("notifications: unknown severity {text}"));
        Severity::Info
    })
}

const COLUMNS: &str = "id, subject, source, kind, severity, title, description, ticket_id,
    run_id, step_id, cron_job_id, repo, count, created_at, updated_at, read_at, resolved_at";

fn notification(r: &rusqlite::Row<'_>) -> rusqlite::Result<Notification> {
    let severity: String = r.get(4)?;
    Ok(Notification {
        id: r.get(0)?,
        subject: r.get(1)?,
        source: r.get(2)?,
        kind: r.get(3)?,
        severity: stored_severity(&severity),
        title: r.get(5)?,
        description: r.get(6)?,
        ticket_id: r.get(7)?,
        run_id: r.get(8)?,
        step_id: r.get(9)?,
        cron_job_id: r.get(10)?,
        repo: r.get(11)?,
        count: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
        read_at: r.get(15)?,
        resolved_at: r.get(16)?,
    })
}

impl Store {
    /// Up to `limit` notifications that `filter` keeps, newest first, with an
    /// id below `before` when given.
    pub fn notifications(
        &self,
        filter: NotificationFilter,
        before: Option<i64>,
        limit: i64,
    ) -> Result<Vec<Notification>> {
        self.with(|c| {
            let sql = format!(
                "SELECT {COLUMNS} FROM notifications WHERE {} AND (?1 IS NULL OR id < ?1)
                 ORDER BY id DESC LIMIT ?2",
                filter.condition()
            );
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params![before, limit], notification)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn notification(&self, id: i64) -> Result<Option<Notification>> {
        self.with(|c| {
            let sql = format!("SELECT {COLUMNS} FROM notifications WHERE id = ?1");
            Ok(c.query_row(&sql, [id], notification).optional()?)
        })
    }

    /// How many notifications nobody read yet.
    pub fn unread_notifications(&self) -> Result<i64> {
        self.with(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM notifications WHERE read_at IS NULL",
                [],
                |r| r.get(0),
            )?)
        })
    }

    /// Mark one notification read; false when there is no such notification.
    /// Reading does not resolve: an approval that was read still waits.
    pub fn read_notification(&self, id: i64) -> Result<bool> {
        self.write(|c| {
            c.execute(
                "UPDATE notifications SET read_at = ?2 WHERE id = ?1 AND read_at IS NULL",
                params![id, now()],
            )?;
            let exists = c
                .query_row(
                    "SELECT 1 FROM notifications WHERE id = ?1",
                    [id],
                    |_| Ok(()),
                )
                .optional()?;
            Ok(exists.is_some())
        })
    }

    /// Mark read every notification up to the id `up_to`, so that one that
    /// arrived after the page listed them stays unread. With `as_of`, the time
    /// the page listed them (the list's `as_of`), an older notification that a
    /// repeat changed since stays unread too. Returns how many.
    pub fn read_notifications(&self, up_to: i64, as_of: Option<&str>) -> Result<usize> {
        self.write(|c| {
            Ok(c.execute(
                "UPDATE notifications SET read_at = ?2 WHERE id <= ?1 AND read_at IS NULL
                 AND (?3 IS NULL OR updated_at <= ?3)",
                params![up_to, now(), as_of],
            )?)
        })
    }

    /// Delete the notifications last changed before `before` (RFC 3339) that
    /// are resolved or need no action. An unresolved alert is never deleted,
    /// read or not, and neither is an event. Returns how many went.
    pub fn prune_notifications(&self, before: &str) -> Result<usize> {
        self.write(|c| {
            let gone = c.execute(
                "DELETE FROM notifications WHERE updated_at < ?1
                 AND (resolved_at IS NOT NULL OR severity != ?2)",
                params![before, Severity::ActionRequired.as_str()],
            )?;
            if gone > 0 {
                c.execute(
                    "DELETE FROM notification_sources
                     WHERE notification_id NOT IN (SELECT id FROM notifications)",
                    [],
                )?;
            }
            Ok(gone)
        })
    }
}

/// Apply what a finished run of a cron job means, in the transaction that
/// records its end.
pub(super) fn cron_finished(c: &Connection, log: i64, exit_code: i32, stderr: &str) -> Result<()> {
    let job: Option<(i64, String)> = c
        .query_row(
            "SELECT j.id, j.name FROM cron_logs l JOIN cron_jobs j ON j.id = l.job_id
             WHERE l.id = ?1",
            [log],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((job, name)) = job else {
        return Ok(());
    };
    let about = About {
        cron_job_id: Some(job),
        ..About::default()
    };
    let effect = notify::cron(job, &name, exit_code, stderr);
    apply(c, &format!("cron_log:{log}"), &effect, &about)
}

/// Resolve the alert of a cron job that is deleted.
pub(super) fn forget_cron(c: &Connection, job: i64) -> Result<()> {
    resolve(c, &notify::cron_failed(job), &now())
}

#[cfg(test)]
mod tests;
