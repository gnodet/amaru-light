//! Telling the open web pages what the store changed.
//!
//! SQLite reports each row a statement writes, so no method of the store can
//! forget to. The rows are turned into [`Notice`]s once their transaction has
//! ended. One that was rolled back may still be told: the page then reads the
//! same data again.

use super::{Result, Store};
use crate::changes::{Changes, Config, Notice};
use rusqlite::{Connection, OptionalExtension, hooks::Action};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

/// The table and rowid of the rows written since the last notices, and
/// whether the row was there before.
type Rows = BTreeMap<(String, i64), bool>;

/// What the store tells the pages, and how it learns of it.
#[derive(Debug, Default)]
pub(super) struct Teller {
    changes: Arc<Changes>,
    written: Arc<Mutex<Rows>>,
    /// SQLite's `data_version` when it was last read.
    version: Mutex<i64>,
}

impl Teller {
    /// Follow what is written on `conn` from now on.
    pub(super) fn new(conn: &mut Connection) -> Result<Self> {
        let teller = Self::default();
        *crate::scheduler::lock(&teller.version) = data_version(conn)?;
        let written = Arc::clone(&teller.written);
        conn.update_hook(Some(move |action, _: &str, table: &str, row| {
            // The first write says: a new row may be updated before it is told.
            crate::scheduler::lock(&written)
                .entry((table.to_owned(), row))
                .or_insert(action != Action::SQLITE_INSERT);
        }))?;
        Ok(teller)
    }

    /// Tell what was written, unless a transaction is still open.
    pub(super) fn tell(&self, c: &Connection) {
        if !c.is_autocommit() {
            return;
        }
        let rows = std::mem::take(&mut *crate::scheduler::lock(&self.written));
        let mut all = Vec::new();
        for ((table, row), changed) in rows {
            all.extend(notices(c, &table, row, changed).unwrap_or_else(|e| {
                // The change itself is stored. The pages read everything again.
                crate::scheduler::log(&format!("cannot tell a change of {table}: {e:#}"));
                vec![Notice::Resync]
            }));
        }
        // A save of settings writes many rows of one kind.
        all.dedup();
        for notice in all {
            self.changes.publish(notice);
        }
    }
}

/// A number that moves when another connection writes to the database.
fn data_version(c: &Connection) -> Result<i64> {
    Ok(c.query_row("PRAGMA data_version", [], |r| r.get(0))?)
}

/// What the row `row` of `table` means for the pages; nothing for a row they
/// do not show, or one that is gone. `changed` when the row was there before.
fn notices(c: &Connection, table: &str, row: i64, changed: bool) -> Result<Vec<Notice>> {
    if let Some(what) = config(table) {
        return Ok(vec![Notice::Config { what }]);
    }
    Ok(match table {
        "tickets" => vec![Notice::Ticket { id: row }],
        "guidance" | "check_skips" => {
            let sql = format!("SELECT ticket_id FROM {table} WHERE rowid = ?1");
            let ticket: Option<i64> = c.query_row(&sql, [row], |r| r.get(0)).optional()?;
            ticket.map(|id| Notice::Ticket { id }).into_iter().collect()
        }
        "events" => event(c, row, changed)?.into_iter().collect(),
        "workflow_runs" | "step_runs" | "interventions" => run(c, table, row)?,
        "session_costs" => {
            let sql = "SELECT ticket_id FROM session_costs WHERE id = ?1";
            let ticket = c.query_row(sql, [row], |r| r.get(0)).optional()?;
            ticket
                .map(|ticket| Notice::Costs { ticket })
                .into_iter()
                .collect()
        }
        "cron_jobs" => vec![Notice::Cron { id: Some(row) }],
        "cron_logs" => {
            let sql = "SELECT job_id FROM cron_logs WHERE id = ?1";
            let id = c.query_row(sql, [row], |r| r.get(0)).optional()?;
            vec![Notice::Cron { id }]
        }
        "settings" => setting(c, row)?.into_iter().collect(),
        "notifications" => vec![Notice::Notifications],
        _ => Vec::new(),
    })
}

/// The settings a table holds.
fn config(table: &str) -> Option<Config> {
    Some(match table {
        "projects" => Config::Projects,
        "runtimes" => Config::Runtimes,
        "accounts" | "account_projects" => Config::Accounts,
        "roles" | "resources" | "resource_versions" | "role_resources" | "profiles"
        | "profile_resources" | "agent_choices" => Config::Agents,
        "mcp_servers" | "role_mcp_servers" | "profile_mcp_servers" => Config::Mcp,
        "workflows" | "workflow_versions" | "project_workflows" => Config::Workflows,
        "secrets" => Config::Secrets,
        _ => return None,
    })
}

fn event(c: &Connection, id: i64, changed: bool) -> Result<Option<Notice>> {
    let sql = "SELECT ticket_id, run_id, step_id FROM events WHERE id = ?1";
    let found = c.query_row(sql, [id], |r| {
        Ok(Notice::Events {
            ticket: r.get(0)?,
            last: id,
            changed,
            run: r.get(1)?,
            step: r.get(2)?,
        })
    });
    Ok(found.optional()?)
}

/// A run, one of its steps, or a request of a step: a request also shows on
/// its run, which waits for the answer.
fn run(c: &Connection, table: &str, row: i64) -> Result<Vec<Notice>> {
    let (from, step) = match table {
        "workflow_runs" => ("workflow_runs r WHERE r.id = ?1", "NULL"),
        "step_runs" => (
            "step_runs s JOIN workflow_runs r ON r.id = s.run_id WHERE s.id = ?1",
            "s.id",
        ),
        _ => (
            "interventions i JOIN workflow_runs r ON r.id = i.run_id WHERE i.id = ?1",
            "i.step_id",
        ),
    };
    let sql = format!("SELECT r.id, r.ticket_id, {step} FROM {from}");
    let found: Option<(i64, i64, Option<i64>)> = c
        .query_row(&sql, [row], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((id, ticket, step)) = found else {
        return Ok(Vec::new());
    };
    let step = step.map(|step| Notice::Step {
        run: id,
        step,
        ticket,
    });
    let run = (table != "step_runs").then_some(Notice::Run { id, ticket });
    Ok(run.into_iter().chain(step).collect())
}

/// The policy, the setup and the usage limits; the scheduler keeps notes of its
/// own there too. A row that is gone was a usage limit: nothing else is deleted.
fn setting(c: &Connection, row: i64) -> Result<Option<Notice>> {
    let sql = "SELECT key FROM settings WHERE rowid = ?1";
    let key: Option<String> = c.query_row(sql, [row], |r| r.get(0)).optional()?;
    let shown = key.is_none_or(|k| super::config::on_page(&k));
    Ok(shown.then_some(Notice::Config {
        what: Config::Settings,
    }))
}

impl Store {
    /// What changed, for the web page. The parts that keep state outside the
    /// store publish here as well.
    pub const fn changes(&self) -> &Arc<Changes> {
        &self.teller.changes
    }

    /// Tell the pages to read everything again when another process, the
    /// command line, wrote to the database since the last call.
    pub fn tell_others_changes(&self) -> Result<()> {
        let now = self.with(data_version)?;
        let before = std::mem::replace(&mut *crate::scheduler::lock(&self.teller.version), now);
        if before != now {
            self.changes().publish(Notice::Resync);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
