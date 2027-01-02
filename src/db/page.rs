//! Paging, searching and counting tickets, for the web page.

use super::{Event, IN_FORK, Listed, Store, decode, terminal_states};
use crate::ticket::{BuildData, Decided, Kind, Origin, State, Ticket, WaitingOn};
use anyhow::Result;
use rusqlite::{params_from_iter, types::Value as Sql};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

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
    /// Only tickets whose reviewers decided this (`Ticket::review_decision`).
    pub decision: Option<Decided>,
    /// Only the tickets whose move it is of this side: `Ticket::waiting_on`.
    pub waiting_on: Option<WaitingOn>,
    /// The projects whose `review.by` is `me`: a ticket of theirs awaiting
    /// review upstream waits for you. Any other project, one that is gone
    /// included, is reviewed by others.
    pub own_review: Vec<String>,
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

/// Whether the row is a discussion: awaiting review, it awaits the user's
/// next message.
const TALK: &str = "coalesce(kind, '') = 'discussion'";

/// The clause of `waiting_on`: the rule of `Ticket::waiting_on`, row by row.
fn waiting_on(side: WaitingOn, own_review: &[String], args: &mut Vec<Sql>) -> String {
    let awaiting = bind(args, Sql::Text(State::AwaitingReview.as_str().into()));
    let own = if own_review.is_empty() {
        "0".to_string()
    } else {
        let marks: Vec<String> = own_review
            .iter()
            .map(|r| bind(args, Sql::Text(r.clone())))
            .collect();
        format!("repo COLLATE NOCASE IN ({})", marks.join(", "))
    };
    match side {
        WaitingOn::You => {
            let ended = terminal_states();
            format!(
                "(state NOT IN ({ended}) AND (EXISTS ({OPEN_REQUESTS})
                  OR (state = {awaiting} AND ({IN_FORK} OR {TALK} OR {own}))))"
            )
        }
        WaitingOn::Others => format!(
            "(state = {awaiting} AND NOT EXISTS ({OPEN_REQUESTS})
              AND NOT {IN_FORK} AND NOT {TALK} AND NOT ({own}))"
        ),
    }
}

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
    if let Some(side) = query.waiting_on {
        clauses.push(waiting_on(side, &query.own_review, &mut args));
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

    /// Which of `ids` are tickets whose workflow run has a request open for
    /// a person: one query for a whole page.
    pub fn with_open_requests(&self, ids: &[i64]) -> Result<HashSet<i64>> {
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        let mut args = Vec::new();
        let marks: Vec<String> = ids
            .iter()
            .map(|id| bind(&mut args, Sql::Integer(*id)))
            .collect();
        let sql = format!(
            "SELECT id FROM tickets WHERE id IN ({}) AND EXISTS ({OPEN_REQUESTS})",
            marks.join(", ")
        );
        self.with(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(args), |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        settings::ReviewBy,
        ticket::{Ticket, tests::awaiting_review_samples},
        workflow::{builtin, plan, records::InterventionKind},
    };
    use std::collections::BTreeSet;

    /// Give ticket `id` a workflow run with a request open for a person.
    fn ask(store: &Store, id: i64) {
        let graph = builtin::default_graph();
        let run = store
            .start_run(
                id,
                builtin::DEFAULT_ID,
                1,
                &plan::start_at(&graph, &graph.start),
            )
            .unwrap();
        let step = store.steps(run.id).unwrap()[0].id;
        let request = serde_json::json!({ "prompt": "Ship?" });
        store
            .open_intervention(run.id, step, InterventionKind::Approval, &request)
            .unwrap();
    }

    /// A ticket of every row of `Ticket::waiting_on` in `repo`, saved, each
    /// with whether a request of its run is open.
    fn every_row(store: &Store, repo: &str, first: u64) -> Vec<(Ticket, bool)> {
        let mut tickets: Vec<(Ticket, bool)> = awaiting_review_samples()
            .into_iter()
            .map(|(_, t, _)| (t, false))
            .collect();
        let (_, in_fork, _) = awaiting_review_samples().remove(1);
        for (state, open) in [
            (State::Done, true),
            (State::Cancelled, false),
            (State::Blocked, true),
            (State::Blocked, false),
            (State::Implementing, true),
            (State::AwaitingReview, true),
            (State::AddressingReview, false),
        ] {
            let mut t = in_fork.clone();
            t.state = state;
            tickets.push((t, open));
        }
        for (number, (t, open)) in (first..).zip(tickets.iter_mut()) {
            t.repo = repo.into();
            t.number = number;
            assert!(store.insert_unchecked(t).unwrap());
            if *open {
                ask(store, t.id);
            }
        }
        tickets
    }

    /// The ids of the tickets `waiting_on` finds, checked against its count.
    fn found(store: &Store, side: WaitingOn, own_review: &[&str]) -> BTreeSet<i64> {
        let query = TicketQuery {
            waiting_on: Some(side),
            own_review: own_review.iter().map(|r| (*r).to_string()).collect(),
            ..TicketQuery::default()
        };
        let listed: BTreeSet<i64> = store
            .tickets_page(&query, 1000, 0)
            .unwrap()
            .into_iter()
            .map(|l| l.ticket.id)
            .collect();
        let count = usize::try_from(store.count_tickets(&query).unwrap()).unwrap();
        assert_eq!(count, listed.len(), "{side:?}");
        listed
    }

    /// The ids of `saved` that `Ticket::waiting_on` puts on `side`.
    fn expected(
        saved: &[(Ticket, bool)],
        side: WaitingOn,
        by: impl Fn(&str) -> ReviewBy,
    ) -> BTreeSet<i64> {
        saved
            .iter()
            .filter(|(t, open)| t.waiting_on(by(&t.repo), *open) == Some(side))
            .map(|(t, _)| t.id)
            .collect()
    }

    /// Every row, in a project reviewed by others, one reviewed by the
    /// user (named in another case) and one that is gone: the SQL filter
    /// finds exactly the tickets the function says.
    #[test]
    fn waiting_on_finds_what_the_ticket_says() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("state/amaru.db")).unwrap();
        let mut saved = every_row(&store, "me/app", 1);
        saved.extend(every_row(&store, "me/own", 100));
        saved.extend(every_row(&store, "me/gone", 200));
        let open: BTreeSet<i64> = saved
            .iter()
            .filter(|(_, o)| *o)
            .map(|(t, _)| t.id)
            .collect();
        let ids: Vec<i64> = saved.iter().map(|(t, _)| t.id).collect();
        let asked = store.with_open_requests(&ids).unwrap();
        assert_eq!(asked.into_iter().collect::<BTreeSet<_>>(), open);
        let by = |repo: &str| match repo {
            "me/own" => ReviewBy::Me,
            _ => ReviewBy::Others,
        };
        for side in [WaitingOn::You, WaitingOn::Others] {
            let want = expected(&saved, side, by);
            assert!(!want.is_empty(), "{side:?}");
            assert_eq!(found(&store, side, &["ME/OWN"]), want, "{side:?}");
            // Without a project reviewed by the user, its tickets wait on others.
            let want = expected(&saved, side, |_| ReviewBy::Others);
            assert_eq!(found(&store, side, &[]), want, "{side:?}");
        }
    }
}
