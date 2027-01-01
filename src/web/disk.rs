//! The worktrees on disk under `/api/worktrees`: what takes the space, and
//! the cleanup `amaru clean` does, deletions or build output.

use super::{
    Web,
    api::{ApiError, ApiResult},
};
use crate::cleanup::{self, Free, Idle, Sweep};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/worktrees", get(list))
        .route("/api/worktrees/size", get(size))
        .route("/api/worktrees/clean", post(clean))
}

/// Every worktree with its ticket, and the disk they are on. Quick: the
/// sizes come one by one from `/api/worktrees/size`.
async fn list(State(web): State<Web>) -> ApiResult<Value> {
    let worktrees = cleanup::survey(&web.svc).await?;
    let disk = cleanup::disk(&web.svc)
        .await
        .map(|(size, free)| json!({ "size_bytes": size, "free_bytes": free }));
    Ok(Json(json!({
        "worktrees": worktrees,
        "disk": disk,
    })))
}

#[derive(Debug, Deserialize)]
struct SizeQuery {
    path: PathBuf,
}

/// The size of one worktree that `/api/worktrees` lists.
async fn size(State(web): State<Web>, Query(q): Query<SizeQuery>) -> ApiResult<Value> {
    let Some(bytes) = cleanup::measure(&web.svc, &q.path).await? else {
        let message = format!("{} is not a worktree on disk", q.path.display());
        return Err(ApiError::new(StatusCode::NOT_FOUND, message));
    };
    Ok(Json(json!({ "path": q.path, "bytes": bytes })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CleanBody {
    /// Also delete the worktrees of blocked tickets.
    blocked: bool,
    #[serde(flatten)]
    build: BuildBody,
}

/// The part of a clean request that picks the pass and whether it only
/// reports.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct BuildBody {
    /// Instead of deleting worktrees, free the build output of those kept.
    build: bool,
    /// Report what would be deleted or freed, and change nothing.
    dry_run: bool,
}

/// Delete the worktrees no unfinished ticket uses, as `amaru clean` does,
/// or with `build`, free the build output of those kept.
async fn clean(State(web): State<Web>, body: Option<Json<CleanBody>>) -> ApiResult<Value> {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    if body.build.build {
        return free_build(&web, body.build.dry_run).await;
    }
    let options = Sweep {
        blocked: body.blocked,
        dry_run: body.build.dry_run,
        ..Sweep::default()
    };
    let all = cleanup::sweep(&web.svc, &options)
        .await
        .map_err(|e| ApiError::rejected(&e))?;
    let (failed, deleted): (Vec<_>, Vec<_>) = all.into_iter().partition(|r| r.error.is_some());
    let freed: u64 = deleted.iter().map(|r| r.bytes).sum();
    if !options.dry_run {
        log_removed(&deleted);
    }
    Ok(Json(json!({
        "deleted": deleted,
        "failed": failed,
        "freed_bytes": freed,
        "dry_run": options.dry_run,
    })))
}

/// Free the build output of the worktrees kept for a review or blocked, as
/// `amaru clean --build` does, and of the tickets whose job waits for a
/// worker slot, which this request reads from the daemon's own queue
/// (`Services::slots`). The daemon's jobs are kept out through
/// `Services::cleaning`, which the scheduler shares.
async fn free_build(web: &Web, dry_run: bool) -> ApiResult<Value> {
    // In a task of its own: closing the page drops this request, and with it
    // the pass, which would let go of its claim on a ticket while the clean
    // command's processes go on, and leave the other worktrees as they are.
    let svc = std::sync::Arc::clone(&web.svc);
    let pass = tokio::spawn(async move { free_and_log(&svc, dry_run).await });
    let (freed, failed) = pass
        .await
        .map_err(|e| ApiError::rejected(&anyhow::Error::from(e)))?
        .map_err(|e| ApiError::rejected(&e))?;
    let bytes: u64 = freed.iter().map(|r| r.bytes).sum();
    Ok(Json(json!({
        "freed": freed,
        "failed": failed,
        "freed_bytes": bytes,
        "dry_run": dry_run,
    })))
}

/// Free what a request asks for, and log it: the freed and the failed.
async fn free_and_log(
    svc: &crate::lifecycle::Services,
    dry_run: bool,
) -> anyhow::Result<(Vec<cleanup::Freed>, Vec<cleanup::Freed>)> {
    let options = Free {
        dry_run,
        idle: Idle::Ignore,
        ..Free::default()
    };
    let all = cleanup::free_build(svc, &options).await?;
    let (failed, freed): (Vec<_>, Vec<_>) = all.into_iter().partition(|r| r.error.is_some());
    log_freed(&freed, &failed, dry_run);
    Ok((freed, failed))
}

fn log_freed(freed: &[cleanup::Freed], failed: &[cleanup::Freed], dry_run: bool) {
    if !dry_run {
        for r in freed {
            let size = amaru_support::disk::human(r.bytes);
            let path = r.path.display();
            crate::scheduler::log(&format!("web: freed the build output of {path} ({size})"));
        }
    }
    for r in failed {
        let error = r.error.as_deref().unwrap_or_default();
        let path = r.path.display();
        crate::scheduler::log(&format!(
            "web: cannot free the build output of {path}: {error}"
        ));
    }
}

fn log_removed(deleted: &[cleanup::Removed]) {
    for r in deleted {
        let size = amaru_support::disk::human(r.bytes);
        let path = r.path.display();
        crate::scheduler::log(&format!("web: removed the worktree {path} ({size})"));
    }
}
