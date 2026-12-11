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
    settings::{AgentSettings, DaemonSettings, ProjectSettings, span_text},
    ticket::State as TicketState,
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
        .route("/api/tickets/{id}/unblock", post(unblock))
        .route("/api/tickets/{id}/guide", post(guide))
        .route("/api/tickets/{id}/skip-checks", post(skip_checks))
        .route("/api/tickets/{id}/publish", post(publish))
        .route("/api/tickets/{id}/retry", post(retry))
        .route("/api/tickets/{id}/cancel", post(cancel))
        .route("/api/tickets/{id}/agent", post(choose_agent))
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

    /// Invalid input, or a conflict when something still uses the item.
    pub(super) fn rejected(error: &anyhow::Error) -> Self {
        let status = if error.downcast_ref::<InUse>().is_some() {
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
        if error.downcast_ref::<InUse>().is_some() {
            return Self::rejected(&error);
        }
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
    }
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
    listed: Listed,
    /// `owner/name#42` or the Jira key.
    reference: String,
    issue_url: String,
    pr_url: Option<String>,
    branch_url: Option<String>,
    /// The agent that works on the ticket now.
    agent: Option<String>,
}

pub(super) fn view(svc: &Services, listed: Listed) -> TicketView {
    let t = &listed.ticket;
    let issue_url = svc.settings.project(&t.repo).map_or_else(
        || format!("https://github.com/{}/issues/{}", t.repo, t.number),
        |p| p.issue_url(t.number),
    );
    let pr_url = t
        .pr_number
        .map(|n| format!("https://github.com/{}/pull/{n}", t.repo));
    let push_repo = svc
        .settings
        .project(&t.repo)
        .and_then(|p| p.fork.clone())
        .unwrap_or_else(|| t.repo.clone());
    let branch_url = t
        .branch
        .as_ref()
        .map(|b| format!("https://github.com/{push_repo}/tree/{b}"));
    let agent = svc
        .settings
        .project(&t.repo)
        .and_then(|p| svc.ticket_agent(p, t).ok());
    TicketView {
        reference: listed.ticket.reference(),
        agent,
        listed,
        issue_url,
        pr_url,
        branch_url,
    }
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }))
}

/// A project, with the agents it waits for: no work is claimed or started
/// for it while one of them is not signed in.
fn project(svc: &Services, p: &ProjectSettings) -> Value {
    let agent = svc.default_agent(p).unwrap_or_else(|_| p.agent.clone());
    let agents = svc.project_agents(p).unwrap_or_default();
    let waiting: Vec<&String> = agents.iter().filter(|a| !svc.sign_ins.ready(a)).collect();
    json!({
        "repo": p.repo,
        "fork": p.fork,
        "jira": p.jira.as_ref().map(|j| format!("{} ({})", j.project, j.url)),
        "tickets_from": p.tickets_from,
        "base_branch": p.base_branch,
        "agent_detail": super::profiles::detail(svc, &agent),
        "agent": agent,
        "configured_agent": p.agent,
        "labels": p.intake.labels,
        "analyze_label": p.intake.analyze_label,
        "assignee": p.intake.assignee,
        "checks": p.checks.iter().map(|c| &c.name).collect::<Vec<_>>(),
        "self_review": p.review.self_review,
        "reviewers": p.review.reviewers,
        "waiting_for_sign_in": waiting,
        "jira_token_set": p.jira.as_ref().is_some_and(|j| j.token().is_some()),
        "source": if svc.settings.sources.file_project(&p.repo) { "file" } else { "web" },
        "settings": p,
    })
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
        "gh": d.gh,
        "bot_login": d.bot_login,
        "web": d.web,
        "guard": d.guard,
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
    let projects: Vec<Value> = settings
        .projects
        .iter()
        .map(|p| project(&web.svc, p))
        .collect();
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
    }))
}

/// The newest tickets; with `page`, one page of the tickets the query finds.
async fn tickets(State(web): State<Web>, Query(q): Query<ListQuery>) -> Result<Response, ApiError> {
    if let Some(page) = q.page {
        return Ok(Json(browse::page(&web, &q, page)?).into_response());
    }
    let limit = q.limit.unwrap_or(200).clamp(1, MAX_TICKETS);
    let all = web.svc.store.listed(limit)?;
    let views: Vec<TicketView> = all.into_iter().map(|l| view(&web.svc, l)).collect();
    Ok(Json(views).into_response())
}

fn load(web: &Web, id: i64) -> Result<TicketView, ApiError> {
    let listed = web.svc.store.get_listed(id)?;
    Ok(view(
        &web.svc,
        listed.ok_or_else(|| ApiError::not_found(id))?,
    ))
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
}

async fn claim(State(web): State<Web>, Json(body): Json<ClaimBody>) -> Response {
    let opts = actions::ClaimOpts {
        analyze: body.analyze,
        agent: body.agent.as_deref().filter(|a| !a.is_empty()),
        adopt_mode: body.adopt_mode,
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

async fn retry(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<TicketView> {
    load(&web, id)?;
    actions::retry(&web.svc, id).map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(load(&web, id)?))
}

async fn cancel(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<TicketView> {
    load(&web, id)?;
    actions::cancel(&web.svc, id).map_err(|e| ApiError::rejected(&e))?;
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

async fn enrich(web: &Web, repo: &str, number: u64, r: &mut crate::forge::ResolvedRef) {
    use crate::forge::RefKind;
    if r.kind == RefKind::PullRequest && !r.author.is_empty() {
        enrich_pr(web, repo, number, r).await;
    }
    if r.kind == RefKind::Issue {
        enrich_issue(web, repo, number, r).await;
    }
    if let Ok(Some(t)) = web.svc.store.open_ticket(repo, number) {
        r.existing_ticket = Some(crate::forge::ExistingTicket {
            id: t.id,
            state: t.state.as_str().to_owned(),
        });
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
        r.external = !r.author.eq_ignore_ascii_case(&me);
    }
    if r.external
        && let Ok(pr) = web.svc.forge.pr(repo, number).await
    {
        r.maintainer_can_modify = pr.maintainer_can_modify;
    }
}

async fn enrich_issue(web: &Web, repo: &str, number: u64, r: &mut crate::forge::ResolvedRef) {
    let Ok(prs) = web.svc.forge.prs_for_issue(repo, number).await else {
        return;
    };
    let open: Vec<_> = prs.into_iter().filter(|pr| pr.open).collect();
    r.existing_prs = open.iter().map(|pr| pr.number).collect();
    let push_repo = web
        .svc
        .settings
        .project(repo)
        .and_then(|p| p.fork.as_deref())
        .unwrap_or(repo);
    for pr in &open {
        let same = pr.head_repo.is_empty() || pr.head_repo.eq_ignore_ascii_case(push_repo);
        let can = same
            || web.svc.forge.can_push(&pr.head_repo).await
            || (pr.maintainer_can_modify && web.svc.forge.can_push(repo).await);
        if can {
            r.can_adopt = true;
            return;
        }
    }
}

async fn resolve(State(web): State<Web>, Query(q): Query<ResolveQuery>) -> Response {
    let Some(parsed) = crate::app::parse_reference(&q.reference) else {
        return ApiError::bad("Invalid reference. Use owner/name#42 or a GitHub URL.")
            .into_response();
    };
    if web.svc.settings.project(&parsed.repo).is_none() {
        return ApiError::bad(&format!("{} is not a configured project", parsed.repo))
            .into_response();
    }
    match web.svc.source.resolve(&parsed.repo, parsed.number).await {
        Ok(mut r) => {
            enrich(&web, &parsed.repo, parsed.number, &mut r).await;
            Json(r).into_response()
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
        .map(|p| project(&web.svc, p));
    Ok(Json(json!({ "agent": now, "project": project })))
}
