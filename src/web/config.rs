//! Settings changed on the web page: runtimes, projects, the daemon-wide
//! policy and secrets. Each change is checked and stored by
//! `crate::configure`, then the services are rebuilt so it applies at once.
//! `/api/config` is all of it but the secrets, as `amaru config export` gives
//! it.
//! The runtime routes are registered with the others in `runtimes.rs`.

use super::{
    Web,
    api::{ApiError, ApiResult},
};
use crate::{
    access::AccessReport,
    configure::{self, RuntimeSpec},
    settings::{AgentSettings, ProjectSettings, span_text},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{StatusCode, header},
    response::IntoResponse,
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/config", get(export))
        .route("/api/projects", post(create_project))
        .route(
            "/api/projects/{owner}/{name}",
            put(update_project).delete(delete_project),
        )
        .route("/api/projects/{owner}/{name}/access", post(check_access))
        .route("/api/settings/policy", get(policy).put(save_policy))
        .route("/api/secrets", get(secrets))
        .route("/api/secrets/{name}", put(set_secret).delete(delete_secret))
}

/// The settings as `amaru config export` prints them.
async fn export(State(web): State<Web>) -> Result<impl IntoResponse, ApiError> {
    let text = configure::export(&web.svc.store)?;
    Ok(([(header::CONTENT_TYPE, "application/yaml")], text))
}

/// Rebuild the services after a stored change.
fn applied(mut web: Web) -> Result<Web, ApiError> {
    web.reload().map_err(ApiError::from)?;
    Ok(web)
}

/// A new runtime: its name, and the fields of [`RuntimeSpec`].
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewRuntime {
    name: String,
    driver: crate::settings::DriverKind,
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    setup: Vec<Vec<String>>,
    #[serde(default)]
    endpoint: Option<Box<crate::settings::EndpointSettings>>,
    #[serde(default)]
    instructions: Option<String>,
}

pub(super) async fn create_runtime(
    State(web): State<Web>,
    Json(body): Json<NewRuntime>,
) -> ApiResult<Value> {
    let name = body.name.trim().to_owned();
    let runtime = RuntimeSpec {
        driver: body.driver,
        command: Some(body.command),
        args: Some(body.args),
        env: body.env.into_iter().map(|(k, v)| (k, Some(v))).collect(),
        setup: Some(body.setup),
        endpoint: Some(body.endpoint),
        instructions: Some(body.instructions),
    }
    .over(None);
    configure::save_runtime(&web.svc, &name, &runtime, true).map_err(|e| ApiError::rejected(&e))?;
    let web = applied(web)?;
    prepare(&web, &name);
    Ok(Json(saved_runtime(&name, runtime)))
}

/// What a save answers: the runtime, with the names of its variables only.
fn saved_runtime(name: &str, mut runtime: AgentSettings) -> Value {
    let env = std::mem::take(&mut runtime.env);
    let env_names: Vec<String> = env.into_keys().collect();
    json!({ "name": name, "runtime": runtime, "env_names": env_names })
}

pub(super) async fn update_runtime(
    State(web): State<Web>,
    Path(name): Path<String>,
    Json(spec): Json<RuntimeSpec>,
) -> ApiResult<Value> {
    let store = &web.svc.store;
    // Together, so that another change made meanwhile is not lost.
    let saved = store.together(|| {
        let stored = store.runtimes()?.remove(&name);
        let runtime = spec.over(stored.as_ref());
        configure::save_runtime(&web.svc, &name, &runtime, false)?;
        Ok(runtime)
    });
    let runtime = saved.map_err(|e| ApiError::rejected(&e))?;
    let web = applied(web)?;
    prepare(&web, &name);
    Ok(Json(saved_runtime(&name, runtime)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rename {
    name: String,
}

/// Rename a runtime: what refers to it follows.
pub(super) async fn rename_runtime(
    State(web): State<Web>,
    Path(name): Path<String>,
    Json(body): Json<Rename>,
) -> ApiResult<Value> {
    let to = body.name.trim();
    configure::rename_runtime(&web.svc, &name, to).map_err(|e| ApiError::rejected(&e))?;
    applied(web)?;
    Ok(Json(json!({ "name": to })))
}

/// Run a runtime's setup steps in the background, as at a start.
fn prepare(web: &Web, name: &str) {
    let svc = std::sync::Arc::clone(&web.svc);
    let name = name.to_owned();
    tokio::spawn(async move {
        if let Ok(agent) = svc.settings.agent(&name) {
            let report = &mut |line: String| crate::scheduler::log(&line);
            let text = svc.store.instructions(agent);
            crate::setup::prepare_agent(&name, agent, text, report).await;
        }
    });
}

pub(super) async fn delete_runtime(
    State(web): State<Web>,
    Path(name): Path<String>,
) -> ApiResult<Value> {
    configure::delete_runtime(&web.svc, &name).map_err(|e| ApiError::rejected(&e))?;
    applied(web)?;
    Ok(Json(json!({ "deleted": name })))
}

/// A project's settings and, next to them, `accounts`: the ids of accounts to
/// limit to it in the same transaction.
fn project_body(mut body: Value) -> Result<(ProjectSettings, Vec<String>), ApiError> {
    let refused = |e: serde_json::Error| ApiError::rejected(&e.into());
    let accounts = match body.as_object_mut().and_then(|b| b.remove("accounts")) {
        Some(list) => serde_json::from_value(list).map_err(refused)?,
        None => Vec::new(),
    };
    Ok((serde_json::from_value(body).map_err(refused)?, accounts))
}

async fn create_project(
    State(web): State<Web>,
    Json(body): Json<Value>,
) -> ApiResult<ProjectSettings> {
    let (project, accounts) = project_body(body)?;
    save_project(web, &project, &accounts, true)
}

fn save_project(
    web: Web,
    project: &ProjectSettings,
    accounts: &[String],
    create: bool,
) -> ApiResult<ProjectSettings> {
    let saved = configure::save_project(&web.svc, project, accounts, create)
        .map_err(|e| ApiError::rejected(&e))?;
    let web = applied(web)?;
    web.live.forget_access(&saved.repo);
    Ok(Json(saved))
}

async fn update_project(
    State(web): State<Web>,
    Path((owner, name)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult<ProjectSettings> {
    let (project, accounts) = project_body(body)?;
    let repo = format!("{owner}/{name}");
    if !project.repo.eq_ignore_ascii_case(&repo) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("the settings are for {}, not {repo}", project.repo),
        ));
    }
    save_project(web, &project, &accounts, false)
}

/// Check a project's access to GitHub and Jira now, and keep the report for
/// the project card. Run after a save and on demand, never per turn. A
/// failed check is a report, not an error: the answer is 200 either way.
async fn check_access(
    State(web): State<Web>,
    Path((owner, name)): Path<(String, String)>,
) -> ApiResult<AccessReport> {
    let repo = format!("{owner}/{name}");
    let Some(project) = web.svc.settings.project(&repo) else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("{repo} is not a project"),
        ));
    };
    let started = web.live.start_access(&web.svc, project);
    let report = crate::access::check(&web.svc, project).await;
    // A check that started before a newer one, or before the project
    // changed, still answers, but its report is not kept.
    web.live
        .finish_access(&project.repo, started, report.clone());
    Ok(Json(report))
}

async fn delete_project(
    State(web): State<Web>,
    Path((owner, name)): Path<(String, String)>,
) -> ApiResult<Value> {
    let repo = format!("{owner}/{name}");
    configure::delete_project(&web.svc, &repo).map_err(|e| ApiError::rejected(&e))?;
    let web = applied(web)?;
    web.live.forget_access(&repo);
    Ok(Json(json!({ "deleted": repo })))
}

/// The policy in effect, and what is stored of it.
fn policy_view(web: &Web) -> Result<Value, ApiError> {
    let settings = &web.svc.settings;
    let d = &settings.daemon;
    Ok(json!({
        "effective": {
            "poll_interval": span_text(d.poll_interval.0),
            "max_parallel": d.max_parallel,
            "paused": d.paused,
            "bot_login": d.bot_login,
            "timezone": d.timezone,
            "guard_enabled": d.guard.enabled,
            "guard_inputs": d.guard.inputs,
            "guard_on_error": d.guard.on_error,
            "guard_timeout": span_text(d.guard.timeout.0),
        },
        "stored": web.svc.store.policy()?,
        // The page offers 0 tickets at once only when a host could take
        // them: a daemon with neither would never run anything.
        "hosts_enabled": d.hosts.enabled,
        // The unfinished tickets whose worktree is on the daemon's machine,
        // which it still finishes at 0 tickets at once.
        "finishing": super::host::Finishing::read(&web.svc)?.here,
    }))
}

async fn policy(State(web): State<Web>) -> ApiResult<Value> {
    Ok(Json(policy_view(&web)?))
}

async fn save_policy(
    State(web): State<Web>,
    Json(changes): Json<Map<String, Value>>,
) -> ApiResult<Value> {
    configure::save_policy(&web.svc, changes).map_err(|e| ApiError::rejected(&e))?;
    let web = applied(web)?;
    // A resume, or a higher number, starts the waiting tickets now, not at
    // the next poll.
    web.svc.wake.notify_one();
    Ok(Json(policy_view(&web)?))
}

/// Secrets the projects and runtimes commonly need, offered on the page.
fn suggested(web: &Web) -> Vec<String> {
    let mut names = vec!["GH_TOKEN".to_owned()];
    names.extend(web.svc.settings.daemon.review_token_env.clone());
    for project in &web.svc.settings.projects {
        if let Some(account) = project.provider().account() {
            names.push(account.token_env.to_owned());
        }
    }
    names.extend(
        [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "BOB_API_KEY",
            "XAI_API_KEY",
        ]
        .map(String::from),
    );
    names.dedup();
    names
}

/// The secrets' names, never their values; `from_env` tells that the
/// daemon's own environment sets the variable, so the stored one is unused.
async fn secrets(State(web): State<Web>) -> ApiResult<Value> {
    let in_env = |name: &str| std::env::var_os(name).is_some();
    let list: Vec<Value> = web
        .svc
        .store
        .secrets()?
        .into_iter()
        .map(|s| json!({ "name": s.name, "set_at": s.set_at, "from_env": in_env(&s.name) }))
        .collect();
    let suggested: Vec<Value> = suggested(&web)
        .into_iter()
        .map(|name| json!({ "name": name, "in_env": in_env(&name) }))
        .collect();
    Ok(Json(json!({ "secrets": list, "suggested": suggested })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretValue {
    value: String,
}

async fn set_secret(
    State(web): State<Web>,
    Path(name): Path<String>,
    Json(body): Json<SecretValue>,
) -> ApiResult<Value> {
    configure::set_secret(&web.svc, &name, &body.value).map_err(|e| ApiError::rejected(&e))?;
    // After the reload: a check that took the old services (and the old
    // token) before it started below the floor this sets, and is dropped.
    let web = applied(web)?;
    web.live.forget_all_access();
    Ok(Json(json!({ "name": name, "set": true })))
}

async fn delete_secret(State(web): State<Web>, Path(name): Path<String>) -> ApiResult<Value> {
    configure::delete_secret(&web.svc, &name)
        .map_err(|e| ApiError::new(StatusCode::NOT_FOUND, format!("{e:#}")))?;
    // After the reload, as in `set_secret`.
    let web = applied(web)?;
    web.live.forget_all_access();
    Ok(Json(json!({ "deleted": name })))
}
