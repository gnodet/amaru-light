//! Runtimes under `/api/runtimes`: the agent CLIs of the daemon file, how
//! each is installed, its version, and installing, updating and
//! uninstalling it. Signing in is the accounts' concern.

use super::{
    Web,
    api::{ApiError, ApiResult},
    config,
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
use std::borrow::Cow;

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/runtimes", get(runtimes).post(config::create_runtime))
        .route(
            "/api/runtimes/{name}",
            get(runtime)
                .put(config::update_runtime)
                .delete(config::delete_runtime),
        )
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

const KNOWN: [DriverKind; 5] = [
    DriverKind::Claude,
    DriverKind::Codex,
    DriverKind::Bob,
    DriverKind::OpenCode,
    DriverKind::Omp,
];

async fn runtimes(State(web): State<Web>) -> Json<Value> {
    let agents = &web.svc.settings.daemon.agents;
    let mut configured = Vec::new();
    for (name, a) in agents {
        configured.push(describe(&web, name, a).await);
    }
    let mut available = Vec::new();
    for (name, probe) in unconfigured(&web) {
        let mut view = describe(&web, name, &probe).await;
        view["package"] = json!(probe.package());
        view["snippet"] = json!(format!(
            "agents:\n  {name}:\n    driver: {name}\n    command: {name}\n"
        ));
        available.push(view);
    }
    Json(json!({ "configured": configured, "available": available }))
}

/// The known CLIs the daemon file does not define: no runtime uses their
/// driver and none has their name. They can still be installed, updated
/// and uninstalled from the page.
fn unconfigured(web: &Web) -> Vec<(&'static str, AgentSettings)> {
    let agents = &web.svc.settings.daemon.agents;
    KNOWN
        .into_iter()
        .filter(|d| !agents.values().any(|a| a.driver == *d))
        .map(|d| (driver_name(d), d))
        .filter(|(name, _)| !agents.contains_key(*name))
        .map(|(name, d)| (name, AgentSettings::bare(d, name)))
        .collect()
}

const fn driver_name(driver: DriverKind) -> &'static str {
    match driver {
        DriverKind::Claude => "claude",
        DriverKind::Codex => "codex",
        DriverKind::Bob => "bob",
        DriverKind::OpenCode => "opencode",
        DriverKind::Omp => "omp",
    }
}

/// The CLI `name` stands for: a runtime of the daemon file, or a known CLI
/// it does not define yet, which can only be installed or uninstalled.
fn cli<'a>(web: &'a Web, name: &str) -> Result<Cow<'a, AgentSettings>, ApiError> {
    if let Ok(a) = settings(web, name) {
        return Ok(Cow::Borrowed(a));
    }
    unconfigured(web)
        .into_iter()
        .find(|(n, _)| *n == name)
        .map(|(_, a)| Cow::Owned(a))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no runtime {name}")))
}

async fn runtime(State(web): State<Web>, Path(name): Path<String>) -> ApiResult<Value> {
    let a = settings(&web, &name)?;
    Ok(Json(describe(&web, &name, a).await))
}

/// What the page shows of one runtime.
async fn describe(web: &Web, name: &str, a: &AgentSettings) -> Value {
    let install = web.installs.get(name);
    let diagnosis = install.as_ref().and_then(|v| install::diagnose(a, v));
    let line = |cmd: Vec<String>| (!cmd.is_empty()).then(|| cmd.join(" "));
    json!({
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
        "source": source(web, name),
        "config": {
            "args": a.args,
            "env_names": a.env.keys().collect::<Vec<_>>(),
            "setup": a.setup,
            "instructions": a.instructions,
            "endpoint": a.endpoint,
        },
    })
}

/// Who owns a runtime: `file` (the daemon file), `web` (set on this page),
/// or `none` for a known CLI no runtime defines yet.
fn source(web: &Web, name: &str) -> &'static str {
    let settings = &web.svc.settings;
    if settings.sources.runtimes.contains(name) {
        "file"
    } else if settings.daemon.agents.contains_key(name) {
        "web"
    } else {
        "none"
    }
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
    // The page only misses the profile names; the runtime still shows.
    let profiles: Vec<String> = svc
        .store
        .profiles()
        .unwrap_or_else(|e| {
            crate::scheduler::log(&format!("cannot read the agent profiles: {e:#}"));
            Vec::new()
        })
        .into_iter()
        .filter(|p| p.runtime == name)
        .map(|p| p.name)
        .collect();
    json!({ "projects": projects, "profiles": profiles })
}

/// Unfinished tickets whose agent runs on `name`.
fn busy_tickets(web: &Web, name: &str) -> anyhow::Result<Vec<i64>> {
    let svc = &web.svc;
    let mut busy = Vec::new();
    for t in svc.store.unfinished()? {
        let Some(p) = svc.settings.project(&t.repo) else {
            continue;
        };
        let agent = svc.ticket_agent(p, &t)?;
        // An agent that no longer resolves runs on no runtime.
        if svc
            // The runtime is the same in every place: a host only
            // overrides how it is run, never which one it is.
            .resolve_pinned(&agent, t.session_pin.as_deref(), None)
            .is_ok_and(|r| r.runtime == name)
        {
            busy.push(t.id);
        }
    }
    Ok(busy)
}

async fn install_progress(State(web): State<Web>, Path(name): Path<String>) -> ApiResult<Value> {
    let a = cli(&web, &name)?;
    let view = web
        .installs
        .get(&name)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no install for {name}")))?;
    Ok(Json(with_diagnosis(&a, &view)))
}

fn with_diagnosis(a: &AgentSettings, view: &LoginView) -> Value {
    json!({ "view": view, "diagnosis": install::diagnose(a, view) })
}

async fn start_install(State(web): State<Web>, Path(name): Path<String>) -> ApiResult<Value> {
    let a = cli(&web, &name)?;
    let view = install::start(&web.installs, &web.svc.settings.base_dir, &name, &a)
        .map_err(|e| start_failed(&a, &e))?;
    Ok(Json(with_diagnosis(&a, &view)))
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
    let a = cli(&web, &name)?;
    let busy = busy_tickets(&web, &name)?;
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
    let view = install::uninstall(&web.installs, &name, &a).map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(with_diagnosis(&a, &view)))
}

async fn cancel_install(State(web): State<Web>, Path(name): Path<String>) -> ApiResult<Value> {
    cli(&web, &name)?;
    web.installs
        .cancel(&name)
        .map_err(|e| ApiError::rejected(&e))?;
    install_progress(State(web), Path(name)).await
}
