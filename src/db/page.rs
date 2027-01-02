//! Paging, searching and counting tickets, for the web page.

use super::{Event, Listed, Store, decode, terminal_states};
use crate::ticket::{BuildData, Decided, Kind, Origin, State, Ticket};
use anyhow::Result;
use rusqlite::{params_from_iter, types::Value as Sql};
use serde::Serialize;
use std::collections::BTreeMap;

/// The column a page of tickets is sorted by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortBy {
    #[default]
    Id,
    Updated,
    State,
    Title,
}

/// Which tickets a page shows. Every value is bound as a parameter.
#[derive(Clone, Debug, Default)]
pub struct TicketQuery {
    pub repo: Option<String>,
    pub states: Vec<State>,
    /// `manual`, `milestone` or `autonomous`.
    pub origin: Option<String>,
    /// `implement`, `analyze`, `review` or `backport`.
    pub goal: Option<String>,
    /// Leave out the tickets with this goal, as the Tickets list leaves out the
    /// reviews, which have a tab of their own.
    pub not_goal: Option<String>,
    /// The ticket kind column, e.g. `discussion` for the Discussions page.
    pub kind: Option<String>,
    /// Text found in the reference, title, branch or reason; a number
    /// matches the ticket id or the issue number.
    pub q: Option<String>,
    /// Only tickets whose workflow run has a request open for a person.
    pub waiting: bool,
    /// Only tickets whose reviewers decided this (`Ticket::review_decision`).
    pub decision: Option<Decided>,
    pub sort: SortBy,
    pub ascending: bool,
}

/// An event of one of a project's tickets.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ProjectEvent {
    #[serde(flatten)]
    pub event: Event,
    pub ticket_id: i64,
    pub reference: String,
    pub title: String,
}

/// The kind of a ticket, its Jira key, and the issue that reports its build.
pub(super) type ItemRow = (Option<String>, Option<String>, Option<u64>);

/// What `Ticket::reference` says of a ticket of which only this was read.
pub(super) fn reference(repo: &str, number: u64, (kind, key, issue): ItemRow) -> String {
    let title = String::new();
    let mut ticket = Ticket::new(0, repo.to_owned(), number, title, Origin::Manual);
    // Tickets from before kinds have none, and a later version may have others.
    ticket.kind = kind.and_then(|k| k.try_into().ok()).unwrap_or_default();
    ticket.key = key;
    if ticket.kind == Kind::Build
        && let Some(data) = ticket.impl_data_mut()
    {
        data.build = Some(Box::new(BuildData {
            issue,
            ..BuildData::default()
        }));
    }
    ticket.reference()
}

/// Binds `value` and returns its placeholder.
fn bind(args: &mut Vec<Sql>, value: Sql) -> String {
    args.push(value);
    format!("?{}", args.len())
}

/// Text anywhere in what people see of a ticket, or its id or number.
fn search(text: &str, args: &mut Vec<Sql>) -> String {
    let escaped = text
        .to_lowercase()
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let like = bind(args, Sql::Text(format!("%{escaped}%")));
    let mut alternatives: Vec<String> = [
        // As `Ticket::reference` names it: `me/app ~ 1` for a discussion.
        "repo || CASE kind WHEN 'discussion' THEN ' ~ ' ELSE '#' END || number",
        "json_extract(data, '$.key')",
        "json_extract(data, '$.title')",
        "json_extract(data, '$.branch')",
        "json_extract(data, '$.reason')",
    ]
    .iter()
    .map(|column| format!("lower(coalesce({column}, '')) LIKE {like} ESCAPE '\\'"))
    .collect();
    let trimmed = text.trim();
    // `~1` names discussion 1 only; `#1` or `1` any ticket with that id or number.
    let (discussion, bare) = match trimmed.strip_prefix('~') {
        Some(rest) => (true, rest.trim_start()),
        None => (false, trimmed.trim_start_matches('#')),
    };
    if let Ok(number) = bare.parse::<i64>() {
        let n = bind(args, Sql::Integer(number));
        alternatives.push(if discussion {
            format!("kind = 'discussion' AND number = {n}")
        } else {
            format!("id = {n} OR number = {n}")
        });
    }
    format!("({})", alternatives.join(" OR "))
}

/// The open requests for a person of the ticket in `tickets`.
const OPEN_REQUESTS: &str = "SELECT 1 FROM interventions i
    JOIN workflow_runs r ON r.id = i.run_id
    WHERE r.ticket_id = tickets.id AND i.status = 'open'";

/// The clauses of the goal filters: the goal a ticket has, or the one it has not.
fn goals(query: &TicketQuery, clauses: &mut Vec<String>, args: &mut Vec<Sql>) {
    if let Some(goal) = &query.goal {
        // The goal is the tag of the ticket's payload; a ticket without one
        // implements its issue, as `TicketData::default` does.
        let p = bind(args, Sql::Text(goal.clone()));
        // A discussion keeps the default payload but has no goal: it is found
        // by its kind. Older rows can have no kind.
        clauses.push(format!(
            "coalesce(json_extract(data, '$.data.goal'), 'implement') = {p}
             AND coalesce(kind, '') <> 'discussion'"
        ));
    }
    if let Some(goal) = &query.not_goal {
        let p = bind(args, Sql::Text(goal.clone()));
        clauses.push(format!(
            "coalesce(json_extract(data, '$.data.goal'), 'implement') <> {p}"
        ));
    }
}

/// The clauses of the origin, goal and decision filters, on the ticket's JSON.
fn facets(query: &TicketQuery, clauses: &mut Vec<String>, args: &mut Vec<Sql>) {
    if let Some(origin) = &query.origin {
        let p = bind(args, Sql::Text(origin.clone()));
        clauses.push(format!("json_extract(data, '$.origin') = {p}"));
    }
    goals(query, clauses, args);
    if let Some(decision) = query.decision {
        // As in `Ticket::review_decision`; one that waits is not stored.
        let p = bind(args, Sql::Text(decision.as_str().into()));
        let terminal = terminal_states();
        clauses.push(format!(
            "coalesce(json_extract(data, '$.decision.verdict'), 'waiting') = {p}
             AND json_extract(data, '$.pr_number') IS NOT NULL
             AND coalesce(json_extract(data, '$.data.goal'), 'implement')
                 IN ('implement', 'backport')
             AND state NOT IN ({terminal})"
        ));
    }
    if let Some(kind) = &query.kind {
        // The kind is its own column; a discussion has kind = 'discussion'.
        let p = bind(args, Sql::Text(kind.clone()));
        clauses.push(format!("kind = {p}"));
    }
}

/// The WHERE clause of `query` and the values it binds.
fn filter(query: &TicketQuery) -> (String, Vec<Sql>) {
    let mut args = Vec::new();
    let mut clauses = vec!["1 = 1".to_string()];
    if let Some(repo) = &query.repo {
        let p = bind(&mut args, Sql::Text(repo.clone()));
        clauses.push(format!("repo = {p} COLLATE NOCASE"));
    }
    if !query.states.is_empty() {
        let marks: Vec<String> = query
            .states
            .iter()
            .map(|s| bind(&mut args, Sql::Text(s.as_str().into())))
            .collect();
        clauses.push(format!("state IN ({})", marks.join(", ")));
    }
    facets(query, &mut clauses, &mut args);
    if let Some(text) = query.q.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        clauses.push(search(text, &mut args));
    }
    if query.waiting {
        clauses.push(format!("EXISTS ({OPEN_REQUESTS})"));
    }
    (clauses.join(" AND "), args)
}

fn order(query: &TicketQuery) -> String {
    let column = match query.sort {
        SortBy::Id => "id",
        SortBy::Updated => "updated_at",
        SortBy::State => "state",
        SortBy::Title => "lower(json_extract(data, '$.title'))",
    };
    let dir = if query.ascending { "ASC" } else { "DESC" };
    format!("{column} {dir}, id {dir}")
}

impl Store {
    /// How many tickets `query` finds.
    pub fn count_tickets(&self, query: &TicketQuery) -> Result<i64> {
        let (clause, args) = filter(query);
        let sql = format!("SELECT COUNT(*) FROM tickets WHERE {clause}");
        self.with(|c| Ok(c.query_row(&sql, params_from_iter(args), |r| r.get(0))?))
    }

    /// One page of the tickets `query` finds, with their times.
    pub fn tickets_page(
        &self,
        query: &TicketQuery,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Listed>> {
        let (clause, mut args) = filter(query);
        let limit = bind(&mut args, Sql::Integer(limit));
        let offset = bind(&mut args, Sql::Integer(offset));
        let sql = format!(
            "SELECT data, version, created_at, updated_at FROM tickets WHERE {clause}
             ORDER BY {} LIMIT {limit} OFFSET {offset}",
            order(query)
        );
        let rows: Vec<(String, i64, String, String)> = self.with(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(args), |r| {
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

    /// Tickets by state, of one project or of all.
    pub fn state_counts(
        &self,
        repo: Option<&str>,
        (goal, not_goal): (Option<&str>, Option<&str>),
    ) -> Result<BTreeMap<String, i64>> {
        let sql = "SELECT state, COUNT(*) FROM tickets
                   WHERE (?1 IS NULL OR repo = ?1 COLLATE NOCASE)
                   AND (?2 IS NULL OR coalesce(json_extract(data, '$.data.goal'), 'implement') <> ?2)
                   AND (?3 IS NULL OR coalesce(json_extract(data, '$.data.goal'), 'implement') = ?3)
                   GROUP BY state";
        self.with(|c| {
            let mut stmt = c.prepare(sql)?;
            let args = [repo, not_goal, goal];
            let rows = stmt.query_map(args, |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
}

type EventRow = (
    i64,
    String,
    String,
    String,
    i64,
    String,
    u64,
    ItemRow,
    String,
);

impl Store {
    /// The newest events of a project's tickets, before the event `before`.
    pub fn project_events(
        &self,
        repo: &str,
        before: Option<i64>,
        limit: i64,
    ) -> Result<Vec<ProjectEvent>> {
        let sql = "SELECT e.id, e.at, e.kind, e.payload, t.id, t.repo, t.number,
                          json_extract(t.data, '$.kind'),
                          json_extract(t.data, '$.key'),
                          json_extract(t.data, '$.data.build.issue'),
                          coalesce(json_extract(t.data, '$.title'), '')
                   FROM events e JOIN tickets t ON t.id = e.ticket_id
                   WHERE t.repo = ?1 COLLATE NOCASE AND (?2 IS NULL OR e.id < ?2)
                   ORDER BY e.id DESC LIMIT ?3";
        let rows: Vec<EventRow> = self.with(|c| {
            let mut stmt = c.prepare(sql)?;
            let rows = stmt.query_map(rusqlite::params![repo, before, limit], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    (r.get(7)?, r.get(8)?, r.get(9)?),
                    r.get(10)?,
                ))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })?;
        rows.into_iter().map(project_event).collect()
    }
}

fn project_event(row: EventRow) -> Result<ProjectEvent> {
    let (id, at, kind, payload, ticket_id, repo, number, item, title) = row;
    Ok(ProjectEvent {
        event: Event {
            id,
            at,
            kind,
            payload: serde_json::from_str(&payload)?,
            run_id: None,
            step_id: None,
        },
        ticket_id,
        reference: reference(&repo, number, item),
        title,
    })
}
