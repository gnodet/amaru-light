//! The JSON API under `/api`.

use super::{
    Web,
    browse::{self, ListQuery},
};
use crate::{
    actions::{self, Claimed},
    agents::InUse,
    db::{CheckSkip, Event, Guidance, Listed},
    lifecycle::Services,
    settings::{AgentSettings, DaemonSettings, Level, ProjectSettings, ReviewBy, span_text},
    ticket::{State as TicketState, WaitingOn},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Tickets returned at most by one list request.
const MAX_TICKETS: i64 = 500;
/// Events returned at most by one request; ask again with `after`.
const MAX_EVENTS: usize = 1_000;

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/info", get(info))
        .route("/api/tickets", get(tickets).post(claim))
        .route("/api/tickets/{id}", get(ticket))
        .route("/api/tickets/{id}/events", get(events))
        .route("/api/tickets/{id}/pending", get(pending))
        .route("/api/tickets/{id}/plan", get(plan))
        .route("/api/tickets/{id}/unblock", post(unblock))
        .route("/api/tickets/{id}/guide", post(guide))
        .route("/api/tickets/{id}/skip-checks", post(skip_checks))
        .route("/api/tickets/{id}/publish", post(publish))
        .route("/api/tickets/{id}/promote", post(promote))
        .route("/api/tickets/{id}/fork-first", post(fork_first))
        .route("/api/tickets/{id}/retry", post(retry))
        .route("/api/tickets/{id}/cancel", post(cancel))
        .route("/api/tickets/{id}/agent", post(choose_agent))
        .route("/api/tickets/{id}/effort", post(set_effort))
        .route("/api/projects/agent", post(default_agent))
        .route("/api/resolve", get(resolve))
        .route("/api/prs/{owner}/{name}/{number}/adopt", delete(drop_pr))
}

/// An error with the HTTP status it maps to.
#[derive(Debug)]
pub(super) struct ApiError(StatusCode, String);

impl ApiError {
    pub(super) const fn new(status: StatusCode, message: String) -> Self {
        Self(status, message)
    }

    /// Invalid input, or a conflict when something still uses the item or
    /// the ticket changed while the action ran.
    pub(super) fn rejected(error: &anyhow::Error) -> Self {
        let status = if is_conflict(error) {
            StatusCode::CONFLICT
        } else {
            StatusCode::UNPROCESSABLE_ENTITY
        };
        Self(status, format!("{error:#}"))
    }

    pub(super) fn message(&self) -> &str {
        &self.1
    }

    fn not_found(id: i64) -> Self {
        Self(StatusCode::NOT_FOUND, format!("no ticket {id}"))
    }

    fn bad(message: &str) -> Self {
        Self(StatusCode::BAD_REQUEST, message.to_owned())
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        if is_conflict(&error) {
            return Self::rejected(&error);
        }
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
    }
}

fn is_conflict(error: &anyhow::Error) -> bool {
    error.is::<InUse>() || error.is::<crate::db::Conflict>()
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

pub(super) type ApiResult<T> = Result<Json<T>, ApiError>;

/// A ticket with links for the page.
#[derive(Debug, Serialize)]
pub(super) struct TicketView {
    #[serde(flatten)]
    listed: Box<Listed>,
    /// What the ticket does with its issue (`Ticket::goal`), which the
    /// ticket itself stores only as the tag of its payload.
    goal: crate::ticket::Goal,
    /// `owner/name#42` or the Jira key.
    reference: String,
    issue_url: String,
    pr_url: Option<String>,
    branch_url: Option<String>,
    /// The agent that works on the ticket now.
    agent: Option<String>,
    /// The ticket is blocked for a workflow request that only an answer on
    /// the web page settles (an approval, a required form): unblocking,
    /// publishing and guidance do not let it go on.
    answer_on_page: bool,
    /// The ticket works on the fork first and is promoted upstream
    /// (`Ticket::fork_first`, also true for every fork issue).
    fork_first: bool,
    /// Why the Promote button cannot send the ticket on now, for a fork-first
    /// ticket not promoted yet: `actions::promote_refusal`.
    promote_refusal: Option<String>,
    /// Why the ticket cannot switch between the fork and upstream now:
    /// `actions::fork_first_refusal`. Not said for a ticket that ended.
    fork_first_refusal: Option<String>,
    /// Whose move the ticket is: `Ticket::waiting_on`.
    waiting_on: Option<WaitingOn>,
}

/// The page of what the ticket works on; for a Jira issue without the
/// project's Jira settings, the forge page of its forge item.
fn issue_url(svc: &Services, t: &crate::ticket::Ticket, web: &str) -> String {
    let jira = svc.settings.project(&t.repo).and_then(|p| p.jira.as_ref());
    t.subject()
        .link(&t.repo, jira, web)
        .or_else(|| {
            let item = t.forge_item()?;
            Some(format!("{web}/{}/issues/{}", item.repo, item.number))
        })
        .unwrap_or_default()
}

/// The views of `tickets`, with one query for which have a request open.
pub(super) fn views(svc: &Services, tickets: Vec<Listed>) -> Result<Vec<TicketView>, ApiError> {
    let ids: Vec<i64> = tickets.iter().map(|l| l.ticket.id).collect();
    let open = svc.store.with_open_requests(&ids)?;
    Ok(tickets
        .into_iter()
        .map(|l| {
            let asked = open.contains(&l.ticket.id);
            view(svc, l, asked)
        })
        .collect())
}

/// Whose move `t` is: `Ticket::waiting_on` with its project's `review.by`;
/// a ticket whose project is gone is reviewed by others.
fn waiting_on(svc: &Services, t: &crate::ticket::Ticket, open_request: bool) -> Option<WaitingOn> {
    let review_by = svc
        .settings
        .project(&t.repo)
        .map_or(ReviewBy::Others, |p| p.review.by);
    t.waiting_on(review_by, open_request)
}

/// The view of a ticket; `open_request` says whether its workflow run has
/// a request open for a person.
fn view(svc: &Services, listed: Listed, open_request: bool) -> TicketView {
    let t = &listed.ticket;
    let waiting_on = waiting_on(svc, t, open_request);
    let web = svc.settings.daemon.github_url();
    let issue_url = issue_url(svc, t, &web);
    let pr_url = t
        .pr()
        .map(|pr| format!("{web}/{}/pull/{}", pr.repo, pr.number));
    let branch_url = branch_url(svc, t, &web);
    let (promote_refusal, fork_first_refusal) = fork_refusals(svc, t);
    let agent = svc
        .settings
        .project(&t.repo)
        .and_then(|p| svc.ticket_agent(p, t).ok());
    TicketView {
        goal: t.goal(),
        reference: listed.ticket.reference(),
        agent,
        answer_on_page: answer_on_page(svc, t),
        fork_first: t.fork_first(),
        promote_refusal,
        fork_first_refusal,
        waiting_on,
        listed: Box::new(listed),
        issue_url,
        pr_url,
        branch_url,
    }
}

/// Where the daemon pushes the ticket's branch: for a babysit, the adopted
/// pull request's own head branch, on its own repository; otherwise the
/// ticket's branch on the project's fork, or on the repository without one.
fn branch_url(svc: &Services, t: &crate::ticket::Ticket, web: &str) -> Option<String> {
    let push_repo = t
        .push_to
        .clone()
        .or_else(|| svc.settings.project(&t.repo).and_then(|p| p.fork.clone()))
        .unwrap_or_else(|| t.repo.clone());
    let branch = t.head_ref.as_ref().or(t.branch.as_ref())?;
    Some(format!("{web}/{push_repo}/tree/{branch}"))
}

/// What keeps the page's Promote button and fork-first switch from
/// acting now; nothing for a ticket that ended, where neither shows.
fn fork_refusals(svc: &Services, t: &crate::ticket::Ticket) -> (Option<String>, Option<String>) {
    if t.state.is_terminal() {
        return (None, None);
    }
    // A reason that cannot be read is logged and left out: the action
    // itself checks again and refuses with it.
    let said = |what: &str, reason: anyhow::Result<Option<String>>| {
        reason.unwrap_or_else(|e| {
            let reference = t.reference();
            crate::scheduler::log(&format!("{reference}: cannot tell whether {what}: {e:#}"));
            None
        })
    };
    let promote = t
        .fork_first_unpromoted()
        .then(|| said("it can be promoted", actions::promote_refusal(svc, t)))
        .flatten();
    let fork_first = said(
        "it can change where it works",
        actions::fork_first_refusal(svc, t),
    );
    (promote, fork_first)
}

/// Whether the blocked ticket waits for an answer on the web page. Only a
/// hint for the page's buttons: a store error is logged and the page shows
/// the usual ones, which the daemon refuses with a clear error if needed.
fn answer_on_page(svc: &Services, t: &crate::ticket::Ticket) -> bool {
    if t.state != crate::ticket::State::Blocked {
        return false;
    }
    match crate::lifecycle::waits_on_page(svc, t.id) {
        Ok(waiting) => waiting.is_some(),
        Err(e) => {
            crate::scheduler::log(&format!(
                "{}: cannot read its requests: {e:#}",
                t.reference()
            ));
            false
        }
    }
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }))
}

/// A project, with the agents it waits for: no work is claimed or started
/// for it while one of them is not signed in.
pub(super) fn project(web: &Web, p: &ProjectSettings) -> Value {
    let svc = &web.svc;
    let agent = svc.default_agent(p).unwrap_or_else(|_| p.agent.clone());
    let agents = svc.project_agents(p).unwrap_or_default();
    let places: serde_json::Map<String, Value> = agents
        .iter()
        .map(|a| (a.clone(), json!(agent_places(svc, a))))
        .collect();
    let waiting: Vec<&String> = agents.iter().filter(|a| !agent_ready(svc, a)).collect();
    let mut view = project_settings(web, p, &agent);
    view["waiting_for_sign_in"] = json!(waiting);
    view["agent_places"] = Value::Object(places);
    view
}

/// The project's settings as the page reads them, without the sign-in view.
fn project_settings(web: &Web, p: &ProjectSettings, agent: &str) -> Value {
    let svc = &web.svc;
    json!({
        "repo": p.repo,
        "fork": p.fork,
        "promote": p.promote,
        "jira": p.jira.as_ref().map(|j| format!("{} ({})", j.project, j.url)),
        "tickets_from": p.tickets_from,
        "base_branch": p.base_branch,
        "agent_detail": super::profiles::detail(svc, agent),
        "agent": agent,
        "configured_agent": p.agent,
        "own_accounts_only": p.own_accounts_only,
        "labels": p.intake.labels,
        "analyze_label": p.intake.analyze_label,
        "assignee": p.intake.assignee,
        "checks": p.checks.iter().map(|c| &c.name).collect::<Vec<_>>(),
        "self_review": p.review.self_review,
        "reviewers": p.review.reviewers,
        "plan": p.plan,
        "effort": p.effort,
        "jira_token_set": p.jira.as_ref().is_some_and(|j| j.token().is_some()),
        "source": if svc.settings.sources.file_project(&p.repo) { "file" } else { "web" },
        "access": web.live.access(svc, p),
        "settings": p,
    })
}

/// Whether `agent` can take work anywhere: on the daemon's machine, or on
/// an online host. Hosts are capacity on top of the daemon's machine, so a
/// host that is asleep or has no CLI does not make the agent unavailable.
fn agent_ready(svc: &Services, agent: &str) -> bool {
    agent_places(svc, agent).iter().any(|p| p.ready)
}

/// Where `agent` stands in each place: the daemon's machine first, then
/// every online host. The page names the place a sign-in is missing in,
/// which a single flag cannot say.
fn agent_places(svc: &Services, agent: &str) -> Vec<Place> {
    let read = |name: &str, key: &str| {
        let found = svc.sign_ins.found(key);
        Place {
            name: name.to_owned(),
            ready: found.as_ref().is_none_or(|r| r.ready),
            detail: found.map(|r| r.detail).unwrap_or_default(),
        }
    };
    let mut places = vec![read(LOCAL_PLACE, agent)];
    if let Some(hub) = &svc.hub {
        for host in hub.hosts().iter().filter(|h| h.online) {
            let key = crate::scheduler::sign_in_key(Some(&host.name), agent);
            places.push(read(&host.name, &key));
        }
    }
    places
}

/// The name the page gives the daemon's own machine among the places.
const LOCAL_PLACE: &str = "local";

/// One place an agent may be signed in: the daemon's machine, or a host.
#[derive(Debug, Serialize)]
struct Place {
    name: String,
    ready: bool,
    /// What the last check said; empty when it has not run yet.
    #[serde(skip_serializing_if = "String::is_empty")]
    detail: String,
}

/// An agent's settings, with the names of its environment variables but
/// never their values: they may hold keys.
fn agent_settings(a: &AgentSettings) -> Value {
    json!({
        "driver": a.driver,
        "command": a.command,
        "args": a.args,
        "env_names": a.env.keys().collect::<Vec<_>>(),
        "setup": a.setup,
        "instructions": a.instructions,
        "install": a.install,
    })
}

/// The daemon file, as far as the page shows it.
fn daemon(d: &DaemonSettings) -> Value {
    let agents: serde_json::Map<String, Value> = d
        .agents
        .iter()
        .map(|(name, a)| (name.clone(), agent_settings(a)))
        .collect();
    json!({
        "state_dir": d.state_dir,
        "poll_interval": span_text(d.poll_interval.0),
        "max_parallel": d.max_parallel,
        "hosts_enabled": d.hosts.enabled,
        "gh": d.gh,
        "github_host": d.github_host,
        "bot_login": d.bot_login,
        "web": d.web,
        "guard": d.guard,
        "wanaku": d.wanaku,
        "agents": agents,
    })
}

/// The ticket states, and which hold a slot or end a ticket.
fn states() -> Vec<Value> {
    TicketState::ALL
        .iter()
        .map(|s| json!({ "name": s, "active": s.needs_slot(), "terminal": s.is_terminal() }))
        .collect()
}

async fn info(State(web): State<Web>) -> Json<Value> {
    let settings = &web.svc.settings;
    let projects: Vec<Value> = settings.projects.iter().map(|p| project(&web, p)).collect();
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "poll_interval_seconds": settings.daemon.poll_interval.0.as_secs(),
        "max_parallel": settings.daemon.max_parallel,
        "bot_login": settings.daemon.bot_login,
        "projects": projects,
        "agents": web.svc.sign_ins.all(),
        "agent_names": settings.daemon.agents.keys().collect::<Vec<_>>(),
        "agent_options": super::profiles::options(&web.svc),
        "states": states(),
        "daemon": daemon(&settings.daemon),
        "sources": settings.sources,
        "setup_needed": super::setup::needed(&web),
        // The link to the Admin UI, shown only while Wanaku is on.
        "wanaku": settings.daemon.wanaku.on().map(|w| json!({ "ui_port": w.ui_port, "ui_url": w.ui_url })),
    }))
}

/// The newest tickets; with `page`, one page of the tickets the query finds.
async fn tickets(State(web): State<Web>, Query(q): Query<ListQuery>) -> Result<Response, ApiError> {
    if let Some(page) = q.page {
        return Ok(Json(browse::page(&web, &q, page)?).into_response());
    }
    let limit = q.limit.unwrap_or(200).clamp(1, MAX_TICKETS);
    let all = web.svc.store.listed(limit)?;
    Ok(Json(views(&web.svc, all)?).into_response())
}

fn load(web: &Web, id: i64) -> Result<TicketView, ApiError> {
    let listed = web.svc.store.get_listed(id)?;
    let mut one = views(
        &web.svc,
        vec![listed.ok_or_else(|| ApiError::not_found(id))?],
    )?;
    one.pop().ok_or_else(|| ApiError::not_found(id))
}

async fn ticket(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<TicketView> {
    Ok(Json(load(&web, id)?))
}

#[derive(Debug, Deserialize)]
struct EventQuery {
    after: Option<i64>,
    before: Option<i64>,
    limit: Option<i64>,
    /// Only the events of this workflow run.
    run: Option<i64>,
}

#[derive(Debug, Serialize)]
struct EventPage {
    events: Vec<Event>,
    has_more: bool,
}

async fn events(
    State(web): State<Web>,
    Path(id): Path<i64>,
    Query(q): Query<EventQuery>,
) -> ApiResult<EventPage> {
    load(&web, id)?;
    if q.before.is_some() || (q.limit.is_some() && q.after.is_none()) {
        let limit = q.limit.unwrap_or(50).clamp(1, 1_000);
        let (events, has_more) = web.svc.store.events_before(id, q.before, limit, q.run)?;
        return Ok(Json(EventPage { events, has_more }));
    }
    let mut events = web
        .svc
        .store
        .events_where(id, q.after.unwrap_or(0), q.run)?;
    events.truncate(MAX_EVENTS);
    Ok(Json(EventPage {
        events,
        has_more: false,
    }))
}

/// What the operator asked for that the ticket's agent has not had yet.
#[derive(Debug, Serialize)]
struct Pending {
    guidance: Vec<Guidance>,
    check_skips: Vec<CheckSkip>,
}

async fn pending(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<Pending> {
    load(&web, id)?;
    Ok(Json(Pending {
        guidance: web.svc.store.pending_guidance(id)?,
        check_skips: web.svc.store.pending_check_skips(id)?,
    }))
}

/// The plan the plan phase wrote for the ticket, read through the Site so
/// that a plan on a remote host is fetched from the host.
async fn plan(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<Value> {
    let ticket = web
        .svc
        .store
        .get(id)?
        .ok_or_else(|| ApiError::not_found(id))?;
    let worktree = match ticket.worktree.as_ref() {
        Some(w) => w.clone(),
        None => return Ok(Json(json!({ "plan": null }))),
    };
    let svc = web.svc.for_ticket_maintain(&ticket);
    let text = match svc
        .workspace
        .site()
        .read(&worktree.join(crate::lifecycle::PLAN_FILE))
        .await
    {
        Ok(Some(data)) => String::from_utf8(data)
            .ok()
            .filter(|p| !p.trim().is_empty()),
        Ok(None) => None,
        Err(e) if e.is::<crate::site::HostGone>() => {
            return Ok(Json(
                json!({ "plan": null, "unavailable": "the host is away" }),
            ));
        }
        Err(e) => return Err(e.into()),
    };
    Ok(Json(json!({ "plan": text })))
}

#[derive(Debug, Deserialize)]
struct ClaimBody {
    issue: String,
    /// Analyze the issue and comment on it instead of implementing it.
    #[serde(default)]
    analyze: bool,
    /// The agent to work on it instead of the project's default.
    #[serde(default)]
    agent: Option<String>,
    /// How to handle an adopted PR: babysit or takeover.
    #[serde(default)]
    adopt_mode: Option<crate::ticket::AdoptMode>,
    /// The effort level to set on the ticket.
    #[serde(default)]
    effort: Option<Level>,
    /// Whether the ticket plans before implementing (used from #29).
    #[serde(default)]
    plan: Option<bool>,
    /// Work on the fork first and be promoted upstream, or not; the
    /// project's `promote` when absent.
    #[serde(default)]
    promote: Option<bool>,
}

async fn claim(State(web): State<Web>, Json(body): Json<ClaimBody>) -> Response {
    let opts = actions::ClaimOpts {
        analyze: body.analyze,
        agent: body.agent.as_deref().filter(|a| !a.is_empty()),
        adopt_mode: body.adopt_mode,
        effort: body.effort,
        plan: body.plan,
        promote: body.promote,
    };
    let (status, outcome, ticket) = match actions::claim(&web.svc, &body.issue, opts).await {
        Ok(Claimed::Queued(t)) => (StatusCode::CREATED, "queued", t),
        Ok(Claimed::Exists(t)) => (StatusCode::OK, "exists", t),
        Err(e) => return ApiError::rejected(&e).into_response(),
    };
    match load(&web, ticket.id) {
        Ok(view) => (status, Json(json!({ "outcome": outcome, "ticket": view }))).into_response(),
        Err(e) => e.into_response(),
    }
}

#[allow(clippy::large_stack_frames)]
async fn unblock(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<TicketView> {
    load(&web, id)?;
    actions::resume(&web.svc, id)
        .await
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(load(&web, id)?))
}

#[allow(clippy::large_stack_frames)]
async fn skip_checks(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<TicketView> {
    load(&web, id)?;
    actions::skip_checks(&web.svc, id, "web")
        .await
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(load(&web, id)?))
}

#[allow(clippy::large_stack_frames)]
async fn publish(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<TicketView> {
    load(&web, id)?;
    actions::publish(&web.svc, id, "web")
        .await
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(load(&web, id)?))
}

async fn promote(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<TicketView> {
    load(&web, id)?;
    actions::promote(&web.svc, id, "web").map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(load(&web, id)?))
}

#[derive(Deserialize)]
struct ForkFirstBody {
    fork_first: bool,
}

async fn fork_first(
    State(web): State<Web>,
    Path(id): Path<i64>,
    Json(body): Json<ForkFirstBody>,
) -> ApiResult<TicketView> {
    load(&web, id)?;
    actions::set_fork_first(&web.svc, id, body.fork_first, "web")
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(load(&web, id)?))
}

async fn retry(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<TicketView> {
    load(&web, id)?;
    actions::retry(&web.svc, id)
        .await
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(load(&web, id)?))
}

async fn cancel(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<TicketView> {
    load(&web, id)?;
    actions::cancel(&web.svc, id)
        .await
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(load(&web, id)?))
}

#[derive(Debug, Deserialize)]
struct GuideBody {
    text: String,
}

#[allow(clippy::large_stack_frames)]
async fn guide(
    State(web): State<Web>,
    Path(id): Path<i64>,
    Json(body): Json<GuideBody>,
) -> ApiResult<TicketView> {
    load(&web, id)?;
    actions::guide(&web.svc, id, &body.text, "web")
        .await
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(load(&web, id)?))
}

#[derive(Debug, Deserialize)]
struct AgentBody {
    agent: String,
}

async fn choose_agent(
    State(web): State<Web>,
    Path(id): Path<i64>,
    Json(body): Json<AgentBody>,
) -> ApiResult<TicketView> {
    load(&web, id)?;
    actions::choose_agent(&web.svc, id, &body.agent, "web").map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(load(&web, id)?))
}

/// An optional field that can also be set to `null`: an absent field
/// deserializes to `None`, an explicit `null` to `Some(None)`.
fn double_option<'de, D, T>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Deserialize::deserialize(de).map(Some)
}

#[derive(Debug, Deserialize)]
struct EffortBody {
    #[serde(default)]
    level: Option<Level>,
    /// Absent: keep the plan choice. `null`: clear it back to automatic.
    /// `true`/`false`: plan, or skip the plan.
    #[serde(default, deserialize_with = "double_option")]
    plan: Option<Option<bool>>,
}

/// Set a ticket's effort while it is still queued, waiting, preparing or
/// planning; refused with 409 once it has started implementing.
async fn set_effort(
    State(web): State<Web>,
    Path(id): Path<i64>,
    Json(body): Json<EffortBody>,
) -> ApiResult<TicketView> {
    load(&web, id)?;
    actions::set_effort(&web.svc, id, body.level, body.plan)
        .map_err(|e| ApiError::new(StatusCode::CONFLICT, format!("{e:#}")))?;
    Ok(Json(load(&web, id)?))
}

#[derive(Debug, Deserialize)]
struct DefaultAgentBody {
    repo: String,
    /// Empty or missing: back to the agent in the project file.
    #[serde(default)]
    agent: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResolveQuery {
    #[serde(rename = "ref")]
    reference: String,
}

async fn gh_login(web: &Web) -> Option<String> {
    static LOGIN: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    LOGIN
        .get_or_try_init(|| async {
            let gh = &web.svc.settings.daemon.gh;
            let cwd = std::env::temp_dir();
            crate::process::capture(
                gh,
                &["api", "user", "--jq", ".login"],
                &cwd,
                std::time::Duration::from_secs(10),
            )
            .await
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .ok_or(())
        })
        .await
        .ok()
        .cloned()
}

async fn enrich(web: &Web, reference: &actions::Ref<'_>, r: &mut crate::forge::ResolvedRef) {
    use crate::forge::RefKind;
    let (project, number) = (reference.project, reference.number);
    let repo = &project.repo;
    if r.kind == RefKind::PullRequest && !r.author.is_empty() {
        enrich_pr(web, repo, number, r).await;
    }
    // A fork issue's ticket never adopts a pull request: nothing to offer.
    let fork = matches!(reference.issues, crate::ticket::Kind::Fork(_));
    if r.kind == RefKind::Issue && !fork {
        enrich_issue(web, project, number, r).await;
    }
    let kind = match r.kind {
        RefKind::PullRequest => crate::ticket::Kind::PullRequest,
        RefKind::Issue => reference.issues.clone(),
    };
    match web.svc.store.open_ticket(repo, &kind, number) {
        Ok(Some(t)) => {
            r.existing_ticket = Some(crate::forge::ExistingTicket {
                id: t.id,
                state: t.state.as_str().to_owned(),
                awaiting_mode: t.awaiting_mode(),
            });
        }
        Ok(None) => {}
        // The dialog only loses its warning; claiming still finds the ticket.
        Err(e) => crate::scheduler::log(&format!(
            "{repo}#{number}: cannot look up its ticket: {e:#}"
        )),
    }
}

async fn enrich_pr(web: &Web, repo: &str, number: u64, r: &mut crate::forge::ResolvedRef) {
    let me = web
        .svc
        .settings
        .daemon
        .bot_login
        .clone()
        .or(gh_login(web).await);
    if let Some(me) = me {
        // Only positive evidence either way: when the login is unknown both
        // stay false, so the dialog keeps the selector and its takeover escape.
        let same = r.author.eq_ignore_ascii_case(&me);
        r.external = !same;
        r.own = same;
    }
    // The details only fill in the preview; it shows without them.
    if r.external {
        match web.svc.forge.pr(repo, number).await {
            Ok(pr) => r.maintainer_can_modify = pr.maintainer_can_modify,
            Err(e) => crate::scheduler::log(&format!(
                "{repo}#{number}: cannot read the pull request: {e:#}"
            )),
        }
    }
}

async fn enrich_issue(
    web: &Web,
    project: &ProjectSettings,
    number: u64,
    r: &mut crate::forge::ResolvedRef,
) {
    let repo = &project.repo;
    // The details only fill in the preview; it shows without them.
    let issue = project.issue_ref(number);
    let prs = match web.svc.forge.prs_for_issue(repo, &issue).await {
        Ok(prs) => prs,
        Err(e) => {
            crate::scheduler::log(&format!(
                "{repo}#{number}: cannot list its pull requests: {e:#}"
            ));
            return;
        }
    };
    let open: Vec<_> = prs.into_iter().filter(|pr| pr.open).collect();
    r.existing_prs = open.iter().map(|pr| pr.number).collect();
    let push_repo = project.fork.as_deref().unwrap_or(repo);
    (r.own, r.external) = classify_existing_prs(&open, push_repo);
    for pr in &open {
        if crate::actions::on_push_repo(&pr.head_repo, push_repo)
            || can_push_to(web, pr, repo).await
        {
            r.can_adopt = true;
            break;
        }
    }
}

/// Classify an issue's existing open pull requests for the claim dialog, as
/// `(own, external)`. `own` is true when there is at least one and all live on
/// the daemon's own repository, so babysit is implicit and the selector is
/// hidden. `external` is true when at least one lives on a fork, so adopting it
/// is a real babysit-or-takeover choice and the selector is shown.
fn classify_existing_prs(open: &[crate::forge::PullRequest], push_repo: &str) -> (bool, bool) {
    let external = open
        .iter()
        .any(|pr| !crate::actions::on_push_repo(&pr.head_repo, push_repo));
    let own = !open.is_empty() && !external;
    (own, external)
}

/// Whether the daemon can push to `pr`. The answer only decides whether the
/// preview offers to adopt it: a failed check is logged and counts as no.
async fn can_push_to(web: &Web, pr: &crate::forge::PullRequest, repo: &str) -> bool {
    let check = |target: &str, result: anyhow::Result<bool>| {
        result.unwrap_or_else(|e| {
            crate::scheduler::log(&format!("{target}: cannot check push access: {e:#}"));
            false
        })
    };
    let forge = &web.svc.forge;
    check(&pr.head_repo, forge.can_push(&pr.head_repo).await)
        || (pr.maintainer_can_modify && check(repo, forge.can_push(repo).await))
}

async fn resolve(State(web): State<Web>, Query(q): Query<ResolveQuery>) -> Response {
    // The same resolution as the claim, so the preview and the claim agree on
    // a reference's project, number and kind (Jira, `tickets_from`, GitHub).
    let r = match actions::resolve_ref(&web.svc, &q.reference) {
        Ok(r) => r,
        Err(e) => return ApiError::bad(&format!("{e:#}")).into_response(),
    };
    let (project, number) = (r.project, r.number);
    match web.svc.source.resolve(r.read_from(), number).await {
        Ok(mut resolved) => {
            // A reference to a `tickets_from` project's source repository is an
            // issue-kind (`External`) claim even when the source number is a
            // pull request, so preview it as an issue to match what the claim
            // does (`resolve_ref`). A pull request inside a fork that gives its
            // issues is refused, as the claim refuses it. A plain GitHub
            // `/issues/N` URL that turns out to be a pull request keeps its
            // pull-request kind.
            if r.prs_are_issues() {
                resolved.kind = crate::forge::RefKind::Issue;
            } else if r.elsewhere() && resolved.kind == crate::forge::RefKind::PullRequest {
                let refused = actions::fork_pr_refused(r.read_from(), number);
                return ApiError::bad(&format!("{refused:#}")).into_response();
            }
            resolved.repo = project.repo.clone();
            resolved.name = match resolved.kind {
                crate::forge::RefKind::PullRequest => format!("{}#{number}", project.repo),
                crate::forge::RefKind::Issue => r.issues.issue_name(project, number),
            };
            enrich(&web, &r, &mut resolved).await;
            Json(resolved).into_response()
        }
        Err(e) => ApiError::rejected(&e).into_response(),
    }
}

async fn drop_pr(
    State(web): State<Web>,
    Path((owner, name, number)): Path<(String, String, u64)>,
) -> ApiResult<TicketView> {
    let repo = format!("{owner}/{name}");
    let ticket = actions::drop_pr(&web.svc, &repo, number)
        .await
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(load(&web, ticket.id)?))
}

async fn default_agent(
    State(web): State<Web>,
    Json(body): Json<DefaultAgentBody>,
) -> ApiResult<Value> {
    let agent = body.agent.as_deref().filter(|a| !a.is_empty());
    let now = actions::choose_default_agent(&web.svc, &body.repo, agent)
        .map_err(|e| ApiError::rejected(&e))?;
    let project = web
        .svc
        .settings
        .project(&body.repo)
        .map(|p| project(&web, p));
    Ok(Json(json!({ "agent": now, "project": project })))
}

#[cfg(test)]
mod tests {
    use super::classify_existing_prs;
    use crate::forge::PullRequest;

    fn pr(head_repo: &str) -> PullRequest {
        PullRequest {
            number: 1,
            url: String::new(),
            open: true,
            merged: false,
            author: String::new(),
            head_sha: String::new(),
            head_ref: String::new(),
            head_repo: head_repo.to_owned(),
            maintainer_can_modify: false,
            mergeable: None,
            updated_at: String::new(),
            review_comments: 0,
        }
    }

    #[test]
    fn classifies_an_issues_existing_pull_requests() {
        let push = "me/app";
        // All on the daemon's own repository (an empty head repo included):
        // own work, so babysit is implicit and the selector hides.
        assert_eq!(
            classify_existing_prs(&[pr("me/app"), pr("")], push),
            (true, false)
        );
        assert_eq!(classify_existing_prs(&[pr("ME/App")], push), (true, false));
        // A fork among them: external, a real babysit-or-takeover choice.
        assert_eq!(
            classify_existing_prs(&[pr("me/app"), pr("contributor/app")], push),
            (false, true)
        );
        // No existing pull requests: neither own nor external.
        assert_eq!(classify_existing_prs(&[], push), (false, false));
    }
}
