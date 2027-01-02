//! Pages of tickets, ticket counts and a project's activity, for the web
//! page. The plain ticket list of `GET /api/tickets` stays in `api.rs`.

use super::{
    Web,
    api::{ApiError, ApiResult, TicketView, views},
};
use crate::{
    db::{Listed, SortBy, TicketQuery},
    lifecycle::Services,
    settings::ReviewBy,
    ticket::{Decided, State as TicketState, Ticket, WaitingOn},
};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Tickets on one page at most.
const MAX_PER_PAGE: i64 = 100;
const DEFAULT_PER_PAGE: i64 = 25;
/// Project events returned at most by one request.
const MAX_PROJECT_EVENTS: i64 = 200;

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/tickets/counts", get(counts))
        .route("/api/projects/events", get(project_events))
}

/// The query of `GET /api/tickets`: `limit` alone lists the newest tickets;
/// `page` asks for one page of the tickets the other fields find.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct ListQuery {
    pub(super) limit: Option<i64>,
    pub(super) page: Option<i64>,
    per_page: Option<i64>,
    repo: Option<String>,
    /// State names, separated by commas.
    state: Option<String>,
    origin: Option<String>,
    goal: Option<String>,
    /// Leave out the tickets with this goal.
    not_goal: Option<String>,
    kind: Option<String>,
    agent: Option<String>,
    q: Option<String>,
    /// `id`, `updated`, `state` or `title`.
    sort: Option<String>,
    /// `asc` or `desc`.
    dir: Option<String>,
    /// Only the tickets whose move it is of `you` or `others`:
    /// `Ticket::waiting_on`.
    waiting_on: Option<String>,
    /// The older name of `waiting_on=you`, kept for saved links.
    waiting: bool,
    /// `waiting`, `approved` or `changes_requested`.
    decision: Option<String>,
}

/// The goals a ticket can have.
const GOALS: [&str; 4] = ["implement", "analyze", "review", "backport"];

const fn bad(message: String) -> ApiError {
    ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message)
}

fn given(value: Option<&String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// `value` when it is one of `allowed`.
fn one_of(
    name: &str,
    value: Option<&String>,
    allowed: &[&str],
) -> Result<Option<String>, ApiError> {
    match given(value) {
        Some(v) if !allowed.contains(&v.as_str()) => {
            Err(bad(format!("{name} must be one of {}", allowed.join(", "))))
        }
        other => Ok(other),
    }
}

fn states(text: Option<&String>) -> Result<Vec<TicketState>, ApiError> {
    given(text)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| TicketState::parse(s).ok_or_else(|| bad(format!("no ticket state {s}"))))
        .collect()
}

fn decision(text: Option<&String>) -> Result<Option<Decided>, ApiError> {
    let name = one_of("decision", text, &Decided::ALL.map(Decided::as_str))?;
    Ok(name.and_then(|n| Decided::ALL.into_iter().find(|d| d.as_str() == n)))
}

fn sort_by(q: &ListQuery) -> Result<(SortBy, bool), ApiError> {
    let sort = match one_of(
        "sort",
        q.sort.as_ref(),
        &["id", "updated", "state", "title"],
    )? {
        Some(s) if s == "updated" => SortBy::Updated,
        Some(s) if s == "state" => SortBy::State,
        Some(s) if s == "title" => SortBy::Title,
        _ => SortBy::Id,
    };
    let ascending = one_of("dir", q.dir.as_ref(), &["asc", "desc"])?.is_some_and(|d| d == "asc");
    Ok((sort, ascending))
}

/// The side `waiting_on` names, with `waiting=true` as `you`.
fn waiting_on(q: &ListQuery) -> Result<Option<WaitingOn>, ApiError> {
    let side = match one_of("waiting_on", q.waiting_on.as_ref(), &["you", "others"])? {
        Some(s) if s == "others" => Some(WaitingOn::Others),
        Some(_) => Some(WaitingOn::You),
        None => None,
    };
    match (q.waiting, side) {
        (true, Some(WaitingOn::Others)) => Err(bad(
            "waiting=true means waiting_on=you, not waiting_on=others".into(),
        )),
        (true, _) => Ok(Some(WaitingOn::You)),
        (false, side) => Ok(side),
    }
}

/// The projects whose pull requests the user reviews (`review.by: me`).
fn own_review(svc: &Services) -> Vec<String> {
    svc.settings
        .projects
        .iter()
        .filter(|p| p.review.by == ReviewBy::Me)
        .map(|p| p.repo.clone())
        .collect()
}

fn ticket_query(svc: &Services, q: &ListQuery) -> Result<TicketQuery, ApiError> {
    let (sort, ascending) = sort_by(q)?;
    let waiting_on = waiting_on(q)?;
    Ok(TicketQuery {
        repo: given(q.repo.as_ref()),
        states: states(q.state.as_ref())?,
        origin: one_of(
            "origin",
            q.origin.as_ref(),
            &["manual", "milestone", "autonomous"],
        )?,
        goal: one_of("goal", q.goal.as_ref(), &GOALS)?,
        not_goal: one_of("not_goal", q.not_goal.as_ref(), &GOALS)?,
        kind: one_of("kind", q.kind.as_ref(), &["discussion"])?,
        q: given(q.q.as_ref()),
        decision: decision(q.decision.as_ref())?,
        own_review: if waiting_on.is_some() {
            own_review(svc)
        } else {
            Vec::new()
        },
        waiting_on,
        sort,
        ascending,
    })
}

/// The agent that works on `ticket` now.
fn agent_of(svc: &Services, ticket: &Ticket) -> Option<String> {
    let project = svc.settings.project(&ticket.repo)?;
    svc.ticket_agent(project, ticket).ok()
}

/// A page of the tickets of one agent. The agent of a ticket is not a
/// column, so this reads every ticket the other filters find.
fn by_agent(
    svc: &Services,
    query: &TicketQuery,
    agent: &str,
    (limit, offset): (i64, i64),
) -> Result<(Vec<Listed>, i64), ApiError> {
    let matching: Vec<Listed> = svc
        .store
        .tickets_page(query, i64::MAX, 0)?
        .into_iter()
        .filter(|l| agent_of(svc, &l.ticket).as_deref() == Some(agent))
        .collect();
    let total = i64::try_from(matching.len()).unwrap_or(i64::MAX);
    let skip = usize::try_from(offset).unwrap_or(0);
    let take = usize::try_from(limit).unwrap_or(0);
    Ok((matching.into_iter().skip(skip).take(take).collect(), total))
}

/// One page of the tickets `q` finds, with the number found in all.
pub(super) fn page(web: &Web, q: &ListQuery, page: i64) -> Result<Value, ApiError> {
    let query = ticket_query(&web.svc, q)?;
    let per_page = q
        .per_page
        .unwrap_or(DEFAULT_PER_PAGE)
        .clamp(1, MAX_PER_PAGE);
    let page = page.max(1);
    let offset = (page - 1).saturating_mul(per_page);
    let store = &web.svc.store;
    let (tickets, total) = match given(q.agent.as_ref()) {
        Some(agent) => by_agent(&web.svc, &query, &agent, (per_page, offset))?,
        None => (
            store.tickets_page(&query, per_page, offset)?,
            store.count_tickets(&query)?,
        ),
    };
    let tickets: Vec<TicketView> = views(&web.svc, tickets)?;
    Ok(json!({ "tickets": tickets, "total": total, "page": page, "per_page": per_page }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CountQuery {
    repo: Option<String>,
    /// Count only the tickets of this kind as waiting, as the Discussions
    /// page lists them.
    kind: Option<String>,
    /// Count only the tickets with this goal, as the Reviews tab lists them.
    goal: Option<String>,
    /// Leave out the tickets with this goal.
    not_goal: Option<String>,
}

/// Whether a ticket of `goal` is counted: of the goal asked for, if any, and not
/// of the one left out.
fn counted(goal: &str, (only, not): (Option<&str>, Option<&str>)) -> bool {
    only.is_none_or(|g| g == goal) && not != Some(goal)
}

/// How many tickets of `base` (its project, kind and goals) wait on you, and
/// how many on others.
fn waiting_counts(svc: &Services, base: &TicketQuery) -> anyhow::Result<(i64, i64)> {
    let own_review = own_review(svc);
    let count = |side| {
        svc.store.count_tickets(&TicketQuery {
            waiting_on: Some(side),
            own_review: own_review.clone(),
            ..base.clone()
        })
    };
    Ok((count(WaitingOn::You)?, count(WaitingOn::Others)?))
}

/// How many unfinished tickets, of `repo` or of all and of `goals`, each agent
/// works on.
fn agent_counts(
    svc: &Services,
    repo: Option<&str>,
    goals: (Option<&str>, Option<&str>),
) -> anyhow::Result<BTreeMap<String, i64>> {
    let mut by_agent: BTreeMap<String, i64> = BTreeMap::new();
    for ticket in svc.store.unfinished()? {
        let other = repo.is_some_and(|r| !ticket.repo.eq_ignore_ascii_case(r))
            || !counted(ticket.goal().as_str(), goals);
        if let (false, Some(agent)) = (other, agent_of(svc, &ticket)) {
            *by_agent.entry(agent).or_default() += 1;
        }
    }
    Ok(by_agent)
}

/// Tickets by state, all of them, the unfinished ones by agent, and those
/// whose move it is (of `kind`, when it is given): `waiting` for you,
/// `waiting_others` for others.
async fn counts(State(web): State<Web>, Query(q): Query<CountQuery>) -> ApiResult<Value> {
    let repo = given(q.repo.as_ref());
    let kind = one_of("kind", q.kind.as_ref(), &["discussion"])?;
    let goal = one_of("goal", q.goal.as_ref(), &GOALS)?;
    let not_goal = one_of("not_goal", q.not_goal.as_ref(), &GOALS)?;
    let goals = (goal.as_deref(), not_goal.as_deref());
    let by_state = web.svc.store.state_counts(repo.as_deref(), goals)?;
    let total: i64 = by_state.values().sum();
    let base = TicketQuery {
        repo: repo.clone(),
        kind,
        goal: goal.clone(),
        not_goal: not_goal.clone(),
        ..TicketQuery::default()
    };
    let (waiting, waiting_others) = waiting_counts(&web.svc, &base)?;
    let by_agent = agent_counts(&web.svc, repo.as_deref(), goals)?;
    Ok(Json(json!({
        "by_state": by_state,
        "total": total,
        "by_agent": by_agent,
        "waiting": waiting,
        "waiting_others": waiting_others,
    })))
}

#[derive(Debug, Deserialize)]
struct ProjectEventsQuery {
    repo: String,
    before: Option<i64>,
    limit: Option<i64>,
}

/// The newest events of a project's tickets; `next_before` asks for older.
async fn project_events(
    State(web): State<Web>,
    Query(q): Query<ProjectEventsQuery>,
) -> ApiResult<Value> {
    let project = web.svc.settings.project(q.repo.trim()).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            format!("{} is not a configured project", q.repo),
        )
    })?;
    let limit = q.limit.unwrap_or(50).clamp(1, MAX_PROJECT_EVENTS);
    let events = web
        .svc
        .store
        .project_events(&project.repo, q.before, limit)?;
    let full = i64::try_from(events.len()).is_ok_and(|n| n == limit);
    let next_before = events.last().filter(|_| full).map(|e| e.event.id);
    Ok(Json(
        json!({ "events": events, "next_before": next_before }),
    ))
}
