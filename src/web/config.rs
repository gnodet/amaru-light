//! Settings changed on the web page: runtimes, projects, the daemon-wide
//! policy and secrets. Each change is checked and stored by
//! `crate::configure`, then the services are rebuilt so it applies at once.
//! What the daemon file declares answers 409: it is changed in the file.
//! The runtime routes are registered with the others in `runtimes.rs`.

use super::{
    Web,
    api::{ApiError, ApiResult},
};
use crate::{
    access::AccessReport,
    configure::{self, RuntimeSpec},
    settings::{Policy, ProjectSettings, span_text},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn routes() -> Router<Web> {
    Router::new()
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
}

pub(super) async fn create_runtime(
    State(web): State<Web>,
    Json(body): Json<NewRuntime>,
) -> ApiResult<Value> {
    let name = body.name.trim().to_owned();
    let runtime = RuntimeSpec {
        driver: body.driver,
        command: body.command,
        args: body.args,
        env: Some(body.env),
        setup: Some(body.setup),
        endpoint: Some(body.endpoint),
    }
    .clean();
    configure::save_runtime(&web.svc, &name, &runtime, true).map_err(|e| ApiError::rejected(&e))?;
    let web = applied(web)?;
    prepare(&web, &name);
    Ok(Json(json!({ "name": name, "runtime": runtime })))
}

pub(super) async fn update_runtime(
    State(web): State<Web>,
    Path(name): Path<String>,
    Json(spec): Json<RuntimeSpec>,
) -> ApiResult<Value> {
    let stored = web.svc.store.runtimes()?.remove(&name);
    let runtime = match stored {
        Some(stored) => spec.over(&stored).clean(),
        None => spec.clean(),
    };
    configure::save_runtime(&web.svc, &name, &runtime, false)
        .map_err(|e| ApiError::rejected(&e))?;
    let web = applied(web)?;
    prepare(&web, &name);
    Ok(Json(json!({ "name": name, "runtime": runtime })))
}

/// Run a runtime's setup steps in the background, as at a start.
fn prepare(web: &Web, name: &str) {
    let settings = std::sync::Arc::clone(&web.svc.settings);
    let name = name.to_owned();
    tokio::spawn(async move {
        if let Ok(agent) = settings.agent(&name) {
            let report = &mut |line: String| crate::scheduler::log(&line);
            crate::setup::prepare_agent(&settings.base_dir, &name, agent, report).await;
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

async fn create_project(
    State(web): State<Web>,
    Json(project): Json<ProjectSettings>,
) -> ApiResult<ProjectSettings> {
    check_accounts(&web, &project)?;
    configure::save_project(&web.svc, &project, true).map_err(|e| ApiError::rejected(&e))?;
    let web = applied(web)?;
    web.live.forget_access(&project.repo);
    Ok(Json(project))
}

async fn update_project(
    State(web): State<Web>,
    Path((owner, name)): Path<(String, String)>,
    Json(project): Json<ProjectSettings>,
) -> ApiResult<ProjectSettings> {
    let repo = format!("{owner}/{name}");
    if !project.repo.eq_ignore_ascii_case(&repo) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("the settings are for {}, not {repo}", project.repo),
        ));
    }
    check_accounts(&web, &project)?;
    configure::save_project(&web.svc, &project, false).map_err(|e| ApiError::rejected(&e))?;
    let web = applied(web)?;
    web.live.forget_access(&project.repo);
    Ok(Json(project))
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

/// Refuse a fallback or reviewer agent whose account may not run on the
/// project once it is saved: the agents its tickets get (the one chosen for
/// the project wins over `project.agent`), and `project.agent` too, which
/// older sessions use. A save that changes `project.agent` drops the chosen
/// agent (`configure::save_project`), so that one is not checked then.
fn check_accounts(web: &Web, project: &ProjectSettings) -> Result<(), ApiError> {
    let keys = if configure::replaces_chosen_agent(&web.svc, project)? {
        crate::lifecycle::with_reviewer(project, project.agent.clone())
    } else {
        web.svc.account_agents(project)?
    };
    for key in &keys {
        // An agent that is not known is the settings check's to refuse.
        if web.svc.knows_agent(key)? {
            web.svc
                .check_agent_account(project, key)
                .map_err(|e| ApiError::rejected(&e))?;
        }
    }
    Ok(())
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

/// The policy in effect, what is stored, and the keys the file owns.
fn policy_view(web: &Web) -> Result<Value, ApiError> {
    let settings = &web.svc.settings;
    let d = &settings.daemon;
    Ok(json!({
        "effective": {
            "poll_interval": span_text(d.poll_interval.0),
            "max_parallel": d.max_parallel,
            "bot_login": d.bot_login,
            "guard_enabled": d.guard.enabled,
            "guard_inputs": d.guard.inputs,
            "guard_on_error": d.guard.on_error,
            "guard_timeout": span_text(d.guard.timeout.0),
        },
        "stored": web.svc.store.policy()?,
        "file_keys": settings.sources.policy,
        // The page offers 0 tickets at once only when a host could take
        // them: a daemon with neither would never run anything.
        "hosts_enabled": d.hosts.enabled,
    }))
}

async fn policy(State(web): State<Web>) -> ApiResult<Value> {
    Ok(Json(policy_view(&web)?))
}

async fn save_policy(State(web): State<Web>, Json(policy): Json<Policy>) -> ApiResult<Value> {
    configure::save_policy(&web.svc, &policy).map_err(|e| ApiError::rejected(&e))?;
    let web = applied(web)?;
    Ok(Json(policy_view(&web)?))
}

/// Secrets the projects and runtimes commonly need, offered on the page.
fn suggested(web: &Web) -> Vec<String> {
    let mut names = vec!["GH_TOKEN".to_owned()];
    for project in &web.svc.settings.projects {
        if let Some(account) = project.provider().account() {
            names.push(account.token_env.to_owned());
        }
    }
    names.extend(["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "BOB_API_KEY"].map(String::from));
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
