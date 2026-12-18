//! The first setup under `/api/setup`: whether it is needed, the checks of
//! what the daemon still lacks, finishing or skipping it, and looking up a
//! repository for a new project.

use super::{
    Web,
    api::{ApiError, ApiResult},
};
use crate::{diagnostics, process};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/setup", get(state))
        .route("/api/setup/checks", get(checks))
        .route("/api/setup/complete", post(complete))
        .route("/api/setup/repo", get(repo))
}

/// Whether the page should lead to the setup: it was never finished or
/// skipped, and there is no project yet.
pub(super) fn needed(web: &Web) -> bool {
    let done = web
        .svc
        .store
        .setup_state()
        .is_ok_and(|s| s.completed_at.is_some());
    !done && web.svc.settings.projects.is_empty()
}

async fn state(State(web): State<Web>) -> ApiResult<Value> {
    let settings = &web.svc.settings;
    let setup = web.svc.store.setup_state()?;
    Ok(Json(json!({
        "needed": needed(&web),
        "completed_at": setup.completed_at,
        "how": setup.how,
        "file": settings.sources.file,
        "state_dir": settings.state_dir(),
        "overridden": settings.sources.overridden,
        "problems": settings.sources.problems,
    })))
}

/// Run every check; this takes a few seconds.
async fn checks(State(web): State<Web>) -> Json<Value> {
    let checks = diagnostics::run(&web.svc.settings, web.svc.forge.as_ref()).await;
    Json(json!({ "ready": diagnostics::ready(&checks), "checks": checks }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Complete {
    /// `finished` or `skipped`.
    how: String,
}

async fn complete(State(web): State<Web>, Json(body): Json<Complete>) -> ApiResult<Value> {
    if !["finished", "skipped"].contains(&body.how.as_str()) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "how is finished or skipped".into(),
        ));
    }
    let done = web.svc.store.complete_setup(&body.how)?;
    Ok(Json(
        json!({ "completed_at": done.completed_at, "how": done.how }),
    ))
}

#[derive(Deserialize)]
struct RepoQuery {
    name: String,
}

/// A repository as GitHub shows it to the daemon's account: its default
/// branch and the account's permission, or why it cannot be read.
async fn repo(State(web): State<Web>, Query(q): Query<RepoQuery>) -> ApiResult<Value> {
    let name = q.name.trim();
    if name.split('/').filter(|p| !p.is_empty()).count() != 2 || name.starts_with('-') {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "a repository is owner/name".into(),
        ));
    }
    let fields = "nameWithOwner,defaultBranchRef,viewerPermission,isPrivate,url";
    let args = ["repo", "view", name, "--json", fields];
    let cwd = std::env::temp_dir();
    let gh = &web.svc.settings.daemon.gh;
    let out = process::capture(gh, &args, &cwd, Duration::from_secs(30))
        .await
        .map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}")))?;
    let found: Value = serde_json::from_str(&out).map_err(anyhow::Error::from)?;
    Ok(Json(json!({
        "repo": found["nameWithOwner"],
        "default_branch": found["defaultBranchRef"]["name"],
        "permission": found["viewerPermission"],
        "private": found["isPrivate"],
        "url": found["url"],
    })))
}
