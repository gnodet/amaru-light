//! Workflows under `/api/workflows`, what a project assigns them to under
//! `/api/projects/workflows`, their runs under `/api/runs`, and what runs
//! ask of people under `/api/interventions`.

use super::{
    Web,
    api::{ApiError, ApiResult},
    roles::{cleaned, not_found},
};
use crate::{
    actions::{self, Claimed},
    db::RunQuery,
    lifecycle::{self, Services},
    plugins, process,
    scheduler::Place,
    settings::ProjectSettings,
    workflow::{
        builtin::default_graph,
        model::{Graph, PluginStep},
        records::{
            Intervention, InterventionKind, Item, Mapping, Run, StepRun, Version, Workflow,
            WorkflowSpec,
        },
        validate::{Issue, Known, validate},
    },
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post, put},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Runs returned at most by one list request.
const MAX_RUNS: i64 = 200;

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/workflows", get(workflows).post(create))
        .route("/api/workflows/validate", post(check))
        .route(
            "/api/workflows/{id}",
            get(workflow).patch(update).delete(archive),
        )
        .route("/api/workflows/{id}/versions/{v}", get(version))
        .route("/api/workflows/{id}/versions/{v}/publish", post(publish))
        .route("/api/workflows/{id}/draft", put(save_draft))
        .route("/api/projects/workflows", get(mappings).put(set_mappings))
        .route(
            "/api/tickets/{id}/runs",
            get(ticket_runs).post(start_on_ticket),
        )
        .route("/api/runs", get(runs).post(start_on_issue))
        .route("/api/runs/{id}", get(run))
        .route("/api/runs/{id}/cancel", post(cancel))
        .route("/api/runs/{id}/steps/{step}", get(step))
        .route("/api/runs/{id}/steps/{step}/retry", post(retry))
        .route("/api/interventions", get(interventions))
        .route("/api/interventions/{id}/answer", post(answer))
}

fn unprocessable(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message.into())
}

fn conflict(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, message.into())
}

/// What keeps the plugin of a step from running it.
fn plugin_issues(svc: &Services, step: &PluginStep) -> anyhow::Result<Vec<String>> {
    let plugin = svc.store.plugin(&step.plugin)?;
    let is_set = |name: &str| process::env_var(name).is_some();
    Ok(match plugins::usable(plugin.as_ref(), step, &is_set) {
        Ok(version) => plugins::misused(version, step),
        Err(why) => vec![why],
    })
}

/// What keeps `graph` from running, with the agents and plugins the daemon knows.
fn issues(svc: &Services, graph: &Graph) -> anyhow::Result<Vec<Issue>> {
    let failed = std::cell::RefCell::new(None);
    let agent = |agent: &str| {
        svc.knows_agent(agent).unwrap_or_else(|e| {
            failed.borrow_mut().get_or_insert(e);
            true
        })
    };
    let plugin = |step: &PluginStep| {
        plugin_issues(svc, step).unwrap_or_else(|e| {
            failed.borrow_mut().get_or_insert(e);
            Vec::new()
        })
    };
    let known = Known {
        agent: &agent,
        plugin: &plugin,
    };
    let found = validate(graph, &known);
    failed.into_inner().map_or(Ok(found), Err)
}

/// Why a project's workflow cannot run a step with the agent it names: the agent's
/// account may not run on the project. A shared workflow (`repo` empty) is
/// checked when each turn starts instead.
fn account_issue(svc: &Services, repo: &str, graph: &Graph) -> anyhow::Result<Option<String>> {
    let Some(project) = svc.settings.project(repo).filter(|_| !repo.is_empty()) else {
        return Ok(None);
    };
    for node in &graph.nodes {
        if let Some(agent) = node.kind.named_agent()
            && let Err(e) = svc.check_agent_account(project, agent)
        {
            return Ok(Some(format!("step “{}”: {e:#}", node.name)));
        }
    }
    Ok(None)
}

fn found(web: &Web, id: &str) -> Result<Workflow, ApiError> {
    web.svc
        .store
        .workflow(id)?
        .ok_or_else(|| not_found("workflow", id))
}

fn found_version(web: &Web, id: &str, v: i64) -> Result<Version, ApiError> {
    web.svc
        .store
        .version(id, v)?
        .ok_or_else(|| not_found("version", &format!("{v} of {id}")))
}

/// A project the daemon runs, by its name in any case.
fn project<'a>(web: &'a Web, repo: &str) -> Result<&'a ProjectSettings, ApiError> {
    web.svc
        .settings
        .project(repo.trim())
        .ok_or_else(|| unprocessable(format!("{repo} is not a configured project")))
}

#[derive(Debug, Default, Deserialize)]
struct RepoQuery {
    repo: Option<String>,
}

async fn workflows(State(web): State<Web>, Query(q): Query<RepoQuery>) -> ApiResult<Vec<Workflow>> {
    let repo = q.repo.as_deref().filter(|r| !r.is_empty());
    Ok(Json(web.svc.store.workflows(repo)?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateBody {
    name: String,
    #[serde(default)]
    description: String,
    /// The project it belongs to; empty or missing: every project.
    #[serde(default)]
    repo: String,
    /// The first draft; missing: a copy of `from`, or of the Default.
    #[serde(default)]
    graph: Option<Graph>,
    /// A workflow whose newest version the draft starts from.
    #[serde(default)]
    from: Option<String>,
}

/// The graph a new workflow starts with.
fn first_graph(web: &Web, body: &CreateBody) -> Result<Graph, ApiError> {
    if let Some(graph) = &body.graph {
        return Ok(graph.clone());
    }
    let Some(from) = body.from.as_deref() else {
        return Ok(default_graph());
    };
    let source = found(web, from)?;
    let newest = source.draft.or(source.published).unwrap_or(1);
    Ok(found_version(web, from, newest)?.graph)
}

async fn create(State(web): State<Web>, Json(body): Json<CreateBody>) -> ApiResult<Value> {
    let spec = cleaned(
        WorkflowSpec {
            name: body.name.clone(),
            description: body.description.clone(),
        }
        .clean(),
    )?;
    let repo = match body.repo.trim() {
        "" => String::new(),
        repo => project(&web, repo)?.repo.clone(),
    };
    let graph = first_graph(&web, &body)?;
    let store = &web.svc.store;
    let flow = store.create_workflow(&repo, &spec, &graph)?;
    let draft = store.save_draft(&flow.id, &graph, &issues(&web.svc, &graph)?, "")?;
    Ok(Json(
        json!({ "workflow": found(&web, &flow.id)?, "version": draft }),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphBody {
    graph: Graph,
    #[serde(default)]
    note: String,
}

async fn check(State(web): State<Web>, Json(body): Json<GraphBody>) -> ApiResult<Value> {
    let found = issues(&web.svc, &body.graph)?;
    Ok(Json(json!({ "valid": found.is_empty(), "issues": found })))
}

async fn workflow(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<Value> {
    let flow = found(&web, &id)?;
    let versions = web.svc.store.versions(&id)?;
    let mappings = mapped_by(&web, &id)?;
    Ok(Json(
        json!({ "workflow": flow, "versions": versions, "mappings": mappings }),
    ))
}

/// The projects, items and labels that run `id`.
fn mapped_by(web: &Web, id: &str) -> Result<Vec<Value>, ApiError> {
    let mut out = Vec::new();
    for p in &web.svc.settings.projects {
        for m in web.svc.store.mappings(p)? {
            if m.workflow_id == id {
                out.push(json!({ "repo": p.repo, "item": m.item, "label": m.label }));
            }
        }
    }
    Ok(out)
}

async fn update(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(spec): Json<WorkflowSpec>,
) -> ApiResult<Workflow> {
    found(&web, &id)?;
    let spec = cleaned(spec.clean())?;
    web.svc
        .store
        .update_workflow(&id, &spec)
        .map(Json)
        .map_err(|e| ApiError::rejected(&e))
}

async fn archive(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<Value> {
    found(&web, &id)?;
    web.svc
        .store
        .archive_workflow(&id)
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(json!({ "archived": id })))
}

async fn version(State(web): State<Web>, Path((id, v)): Path<(String, i64)>) -> ApiResult<Version> {
    found(&web, &id)?;
    Ok(Json(found_version(&web, &id, v)?))
}

/// Save the draft of a workflow, with what keeps it from being published.
/// The built-in workflow is copied, never edited.
async fn save_draft(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(body): Json<GraphBody>,
) -> ApiResult<Version> {
    let flow = found(&web, &id)?;
    if flow.builtin {
        return Err(conflict("the built-in workflow cannot change: copy it"));
    }
    let found_issues = issues(&web.svc, &body.graph)?;
    let note = body.note.trim();
    let draft = web
        .svc
        .store
        .save_draft(&id, &body.graph, &found_issues, note)
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(draft))
}

/// Freeze a version for new runs, after checking it again: an agent it
/// names may be gone since the draft was saved.
async fn publish(State(web): State<Web>, Path((id, v)): Path<(String, i64)>) -> ApiResult<Version> {
    let flow = found(&web, &id)?;
    let draft = found_version(&web, &id, v)?;
    let found_issues = issues(&web.svc, &draft.graph)?;
    if let Some(first) = found_issues.first() {
        let more = found_issues.len() - 1;
        return Err(unprocessable(format!(
            "fix the workflow before publishing it: {}{}",
            first.message,
            if more > 0 {
                format!(" (and {more} more)")
            } else {
                String::new()
            }
        )));
    }
    if let Some(why) = account_issue(&web.svc, &flow.repo, &draft.graph)? {
        return Err(unprocessable(format!(
            "fix the workflow before publishing it: {why}"
        )));
    }
    web.svc
        .store
        .publish(&id, v)
        .map(Json)
        .map_err(|e| ApiError::rejected(&e))
}

#[derive(Debug, Deserialize)]
struct ProjectQuery {
    repo: String,
}

async fn mappings(
    State(web): State<Web>,
    Query(q): Query<ProjectQuery>,
) -> ApiResult<Vec<Mapping>> {
    let project = project(&web, &q.repo)?;
    Ok(Json(web.svc.store.mappings(project)?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MappingsBody {
    repo: String,
    mappings: Vec<Mapping>,
}

async fn set_mappings(
    State(web): State<Web>,
    Json(body): Json<MappingsBody>,
) -> ApiResult<Vec<Mapping>> {
    let project = project(&web, &body.repo)?;
    let store = &web.svc.store;
    store
        .assign(project, &body.mappings)
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(store.mappings(project)?))
}

#[derive(Debug, Default, Deserialize)]
struct RunsQuery {
    repo: Option<String>,
    workflow: Option<String>,
    active: Option<bool>,
    #[serde(default)]
    waiting: bool,
    limit: Option<i64>,
    offset: Option<i64>,
}

/// A run as the page shows it.
#[derive(Debug, Serialize)]
struct RunView {
    #[serde(flatten)]
    run: Run,
    /// The place of its ticket in the queue for a worker slot, while the run
    /// goes on.
    waits_for_slot: Option<Place>,
}

fn view(svc: &Services, run: Run) -> RunView {
    let going = run.status == crate::workflow::plan::RunStatus::Running;
    RunView {
        waits_for_slot: going.then(|| svc.slots.place(run.ticket_id)).flatten(),
        run,
    }
}

fn views(svc: &Services, runs: Vec<Run>) -> Vec<RunView> {
    runs.into_iter().map(|run| view(svc, run)).collect()
}

async fn runs(State(web): State<Web>, Query(q): Query<RunsQuery>) -> ApiResult<Value> {
    let query = RunQuery {
        repo: q.repo.filter(|r| !r.is_empty()),
        workflow: q.workflow.filter(|w| !w.is_empty()),
        ticket: None,
        active: q.active,
        waiting: q.waiting,
        limit: q.limit.unwrap_or(50).clamp(1, MAX_RUNS),
        offset: q.offset.unwrap_or(0).max(0),
    };
    let (list, total) = web.svc.store.runs(&query)?;
    Ok(Json(
        json!({ "runs": views(&web.svc, list), "total": total }),
    ))
}

async fn ticket_runs(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<Vec<RunView>> {
    found_ticket(&web, id)?;
    let query = RunQuery {
        ticket: Some(id),
        limit: MAX_RUNS,
        ..RunQuery::default()
    };
    Ok(Json(views(&web.svc, web.svc.store.runs(&query)?.0)))
}

fn found_ticket(web: &Web, id: i64) -> Result<crate::ticket::Ticket, ApiError> {
    web.svc
        .store
        .get(id)?
        .ok_or_else(|| not_found("ticket", &id.to_string()))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartBody {
    workflow: String,
}

/// Start a run of a workflow's newest published version on a ticket that
/// has none going. A blocked ticket goes on with it.
async fn start_on_ticket(
    State(web): State<Web>,
    Path(id): Path<i64>,
    Json(body): Json<StartBody>,
) -> ApiResult<Run> {
    let ticket = found_ticket(&web, id)?;
    if ticket.state.is_terminal() {
        return Err(conflict(format!("ticket {id} is already {}", ticket.state)));
    }
    let run = start(&web, id, &body.workflow)?;
    if ticket.state == crate::ticket::State::Blocked {
        actions::resume(&web.svc, id, "web")
            .await
            .map_err(|e| ApiError::rejected(&e))?;
    }
    Ok(Json(run))
}

fn start(web: &Web, ticket: i64, workflow: &str) -> Result<Run, ApiError> {
    let version = startable(&found(web, workflow)?)?;
    lifecycle::start_run(&web.svc, ticket, workflow, version).map_err(|e| ApiError::rejected(&e))
}

/// The version a new run of `flow` starts with: the published one, unless the
/// workflow is archived.
fn startable(flow: &Workflow) -> Result<i64, ApiError> {
    flow.published
        .filter(|_| !flow.archived)
        .ok_or_else(|| unprocessable(format!("{} has no published version", flow.name)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueBody {
    /// `owner/name#42`, an issue URL, or a Jira key.
    issue: String,
    workflow: String,
    #[serde(default)]
    agent: Option<String>,
}

/// Claim an issue and run a workflow on it. PR references are rejected;
/// use the claim endpoint to adopt a PR instead. The run starts in the
/// transaction that adds the ticket, so the scheduler never starts the ticket
/// with another workflow, and no ticket is left when the run cannot start.
async fn start_on_issue(
    State(web): State<Web>,
    Json(body): Json<IssueBody>,
) -> Result<(StatusCode, Json<Run>), ApiError> {
    let flow = found(&web, &body.workflow)?;
    if let Some(r) = crate::app::parse_reference(&body.issue, &web.svc.settings.daemon.github_url())
        && r.hint == crate::app::RefHint::PullRequest
    {
        return Err(ApiError::rejected(&anyhow::anyhow!(
            "use the claim endpoint to adopt a pull request"
        )));
    }
    let version = startable(&flow)?;
    let graph = found_version(&web, &flow.id, version)?.graph;
    lifecycle::refuse_other_item(&graph, Item::Issue).map_err(|e| ApiError::rejected(&e))?;
    let opts = actions::ClaimOpts {
        agent: body.agent.as_deref().filter(|a| !a.is_empty()),
        workflow: Some((&flow.id, version)),
        ..Default::default()
    };
    let ticket = match actions::claim(&web.svc, &body.issue, opts).await {
        Ok(Claimed::Queued(t)) => t,
        Ok(Claimed::Exists(t)) => {
            return Err(conflict(format!("{} is already claimed", t.reference())));
        }
        Err(e) => return Err(ApiError::rejected(&e)),
    };
    Ok((StatusCode::CREATED, Json(first_run(&web, ticket.id)?)))
}

/// The run that the claim of a new ticket started. The ticket's job may have
/// moved it on, or ended it, already.
fn first_run(web: &Web, ticket: i64) -> Result<Run, ApiError> {
    let query = crate::db::RunQuery {
        ticket: Some(ticket),
        limit: 1,
        ..crate::db::RunQuery::default()
    };
    let run = web.svc.store.runs(&query)?.0.pop();
    run.ok_or_else(|| ApiError::rejected(&anyhow::anyhow!("the run was not saved")))
}

fn found_run(web: &Web, id: i64) -> Result<Run, ApiError> {
    web.svc
        .store
        .run(id)?
        .ok_or_else(|| not_found("run", &id.to_string()))
}

/// A run with the graph of its version, its steps and its requests.
async fn run(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<Value> {
    let run = found_run(&web, id)?;
    let graph = lifecycle::run_graph(&web.svc, &run)?;
    let steps = web.svc.store.steps(id)?;
    let requests = web.svc.store.interventions(None, Some(id), false)?;
    Ok(Json(json!({
        "run": view(&web.svc, run), "graph": graph, "steps": steps, "interventions": requests,
    })))
}

fn found_step(web: &Web, run: i64, id: i64) -> Result<StepRun, ApiError> {
    web.svc
        .store
        .step(id)?
        .filter(|s| s.run_id == run)
        .ok_or_else(|| not_found("step", &id.to_string()))
}

/// A step with its attempts, its events and what it asked of people.
async fn step(State(web): State<Web>, Path((id, sid)): Path<(i64, i64)>) -> ApiResult<Value> {
    let run = found_run(&web, id)?;
    let step = found_step(&web, id, sid)?;
    let store = &web.svc.store;
    let attempts: Vec<StepRun> = store
        .steps(id)?
        .into_iter()
        .filter(|s| s.node == step.node && s.visit == step.visit)
        .collect();
    let events: Vec<_> = store
        .events_where(run.ticket_id, 0, Some(id))?
        .into_iter()
        .filter(|e| e.step_id == Some(sid))
        .collect();
    let requests: Vec<Intervention> = store
        .interventions(None, Some(id), false)?
        .into_iter()
        .filter(|i| i.step_id == sid)
        .collect();
    Ok(Json(json!({
        "step": step, "attempts": attempts, "events": events, "interventions": requests,
    })))
}

/// Stop a run: the ticket it works on is cancelled with it.
async fn cancel(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<Run> {
    let run = found_run(&web, id)?;
    if !run.status.is_active() {
        return Err(conflict(format!("run {id} already ended")));
    }
    actions::cancel(&web.svc, run.ticket_id)
        .await
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(found_run(&web, id)?))
}

/// Run a step that stopped again: it answers the step's open request to
/// unblock it or its questions, and the ticket goes on.
async fn retry(State(web): State<Web>, Path((id, sid)): Path<(i64, i64)>) -> ApiResult<Value> {
    found_run(&web, id)?;
    found_step(&web, id, sid)?;
    let open = web.svc.store.interventions(None, Some(id), true)?;
    let request = open
        .iter()
        .find(|i| {
            i.step_id == sid
                && matches!(
                    i.kind,
                    InterventionKind::Unblock | InterventionKind::Question
                )
        })
        .ok_or_else(|| conflict("this step is not waiting to be run again"))?;
    let response = json!({ "retry": true });
    lifecycle::answer(&web.svc, request.id, &response, "web")
        .await
        .map_err(|e| ApiError::rejected(&e))?;
    let run = found_run(&web, id)?;
    Ok(Json(
        json!({ "run": run, "steps": web.svc.store.steps(id)? }),
    ))
}

#[derive(Debug, Default, Deserialize)]
struct InterventionQuery {
    repo: Option<String>,
    run: Option<i64>,
    open: Option<bool>,
}

async fn interventions(
    State(web): State<Web>,
    Query(q): Query<InterventionQuery>,
) -> ApiResult<Vec<Intervention>> {
    let repo = q.repo.as_deref().filter(|r| !r.is_empty());
    let open = q.open.unwrap_or(true);
    Ok(Json(web.svc.store.interventions(repo, q.run, open)?))
}

/// Answer a request: `approved` and `comment` for an approval, `values`
/// for a form, `answer` for questions.
async fn answer(
    State(web): State<Web>,
    Path(id): Path<i64>,
    Json(response): Json<Value>,
) -> ApiResult<Intervention> {
    if !response.is_object() {
        return Err(unprocessable("an answer is a JSON object"));
    }
    web.svc
        .store
        .intervention(id)?
        .ok_or_else(|| not_found("request", &id.to_string()))?;
    lifecycle::answer(&web.svc, id, &response, "web")
        .await
        .map_err(|e| ApiError::rejected(&e))?;
    let answered = web.svc.store.intervention(id)?;
    answered
        .map(Json)
        .ok_or_else(|| not_found("request", &id.to_string()))
}
