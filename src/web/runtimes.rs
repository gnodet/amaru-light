//! Runtimes under `/api/runtimes`: the agent CLIs of the daemon file, how
//! each is installed, its version, and installing, updating and
//! uninstalling it. Signing in is the accounts' concern.

use super::{
    Web,
    api::{ApiError, ApiResult},
};
use crate::{
    agents::provider,
    install,
    login::LoginView,
    settings::{AgentSettings, DriverKind},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use serde_json::{Value, json};

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/runtimes", get(runtimes))
        .route("/api/runtimes/{name}", get(runtime))
        .route(
            "/api/runtimes/{name}/install",
            get(install_progress).post(start_install),
        )
        .route("/api/runtimes/{name}/install/cancel", post(cancel_install))
        .route("/api/runtimes/{name}/uninstall", post(start_uninstall))
}

pub(super) fn settings<'a>(web: &'a Web, name: &str) -> Result<&'a AgentSettings, ApiError> {
    web.svc
        .settings
        .daemon
        .agents
        .get(name)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no runtime {name}")))
}

const KNOWN: [DriverKind; 4] = [
    DriverKind::Claude,
    DriverKind::Codex,
    DriverKind::Bob,
    DriverKind::OpenCode,
];

async fn runtimes(State(web): State<Web>) -> Json<Value> {
    let mut configured = Vec::new();
    for name in web.svc.settings.daemon.agents.keys() {
        if let Ok(view) = describe(&web, name).await {
            configured.push(view);
        }
    }
    let used: Vec<DriverKind> = web
        .svc
        .settings
        .daemon
        .agents
        .values()
        .map(|a| a.driver)
        .collect();
    let available: Vec<Value> = KNOWN
        .into_iter()
        .filter(|d| !used.contains(d))
        .map(discovered)
        .collect();
    Json(json!({ "configured": configured, "available": available }))
}

/// A known CLI the daemon file does not define yet, with what to add.
fn discovered(driver: DriverKind) -> Value {
    let name = match driver {
        DriverKind::Claude => "claude",
        DriverKind::Codex => "codex",
        DriverKind::Bob => "bob",
        DriverKind::OpenCode => "opencode",
    };
    let probe = AgentSettings::bare(driver, name);
    json!({
        "driver": driver,
        "provider": provider(driver),
        "command": name,
        "package": probe.package(),
        "path": install::path(&probe),
        "snippet": format!("agents:\n  {name}:\n    driver: {name}\n    command: {name}\n"),
    })
}

async fn runtime(State(web): State<Web>, Path(name): Path<String>) -> ApiResult<Value> {
    Ok(Json(describe(&web, &name).await?))
}

/// What the page shows of one runtime.
async fn describe(web: &Web, name: &str) -> Result<Value, ApiError> {
    let a = settings(web, name)?;
    let install = web.installs.get(name);
    let diagnosis = install.as_ref().and_then(|v| install::diagnose(a, v));
    let line = |cmd: Vec<String>| (!cmd.is_empty()).then(|| cmd.join(" "));
    Ok(json!({
        "name": name,
        "driver": a.driver,
        "provider": provider(a.driver),
        "command": a.command,
        "path": install::path(a),
        "installed": install::installed(a),
        "version": install::version(a).await,
        "install_command": line(a.install_command()),
        "uninstall_command": line(a.uninstall_command()),
        "install": install,
        "diagnosis": diagnosis,
        "install_notice": install::notice(a),
        "used_by": users(web, name),
        "config": {
            "args": a.args,
            "model": a.model,
            "env_names": a.env.keys().collect::<Vec<_>>(),
            "setup": a.setup,
            "instructions": a.instructions,
        },
    }))
}

/// The projects whose default agent runs on `name`, and the profiles that do.
fn users(web: &Web, name: &str) -> Value {
    let svc = &web.svc;
    let runs_here = |key: &str| svc.resolve(key).is_ok_and(|r| r.runtime == name);
    let projects: Vec<&str> = svc
        .settings
        .projects
        .iter()
        .filter(|p| svc.default_agent(p).is_ok_and(|k| runs_here(&k)))
        .map(|p| p.repo.as_str())
        .collect();
    let profiles: Vec<String> = svc
        .store
        .profiles()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.runtime == name)
        .map(|p| p.name)
        .collect();
    json!({ "projects": projects, "profiles": profiles })
}

/// Unfinished tickets whose agent runs on `name`.
fn busy_tickets(web: &Web, name: &str) -> Vec<i64> {
    let svc = &web.svc;
    svc.store
        .unfinished()
        .unwrap_or_default()
        .into_iter()
        .filter(|t| {
            svc.settings.project(&t.repo).is_some_and(|p| {
                svc.ticket_agent(p, t)
                    .and_then(|k| svc.resolve_pinned(&k, t.session_pin.as_deref()))
                    .is_ok_and(|r| r.runtime == name)
            })
        })
        .map(|t| t.id)
        .collect()
}

async fn install_progress(State(web): State<Web>, Path(name): Path<String>) -> ApiResult<Value> {
    let a = settings(&web, &name)?;
    let view = web
        .installs
        .get(&name)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no install for {name}")))?;
    Ok(Json(with_diagnosis(a, &view)))
}

fn with_diagnosis(a: &AgentSettings, view: &LoginView) -> Value {
    json!({ "view": view, "diagnosis": install::diagnose(a, view) })
}

async fn start_install(State(web): State<Web>, Path(name): Path<String>) -> ApiResult<Value> {
    let a = settings(&web, &name)?;
    let view = install::start(&web.installs, &web.svc.settings.base_dir, &name, a)
        .map_err(|e| start_failed(a, &e))?;
    Ok(Json(with_diagnosis(a, &view)))
}

/// An install command that could not start: npm missing, or turned off.
fn start_failed(a: &AgentSettings, error: &anyhow::Error) -> ApiError {
    if a.install_command().is_empty() {
        return ApiError::rejected(error);
    }
    let d = install::diagnose_start(a, error);
    ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        format!("{} {}", d.summary, d.hint),
    )
}

async fn start_uninstall(State(web): State<Web>, Path(name): Path<String>) -> ApiResult<Value> {
    let a = settings(&web, &name)?;
    let busy = busy_tickets(&web, &name);
    if !busy.is_empty() {
        let ids: Vec<String> = busy.iter().map(|id| format!("#{id}")).collect();
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "unfinished tickets run on {name}: {}; finish or cancel them first",
                ids.join(", ")
            ),
        ));
    }
    let view = install::uninstall(&web.installs, &name, a).map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(with_diagnosis(a, &view)))
}

async fn cancel_install(State(web): State<Web>, Path(name): Path<String>) -> ApiResult<Value> {
    settings(&web, &name)?;
    web.installs
        .cancel(&name)
        .map_err(|e| ApiError::rejected(&e))?;
    install_progress(State(web), Path(name)).await
}
