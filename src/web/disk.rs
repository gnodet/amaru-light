//! The worktrees on disk under `/api/worktrees`: what takes the space, on
//! the daemon's machine and on each remote host, and the cleanup
//! `amaru clean` does, deletions or build output.

use super::{
    Web,
    api::{ApiError, ApiResult},
};
use crate::{
    cleanup::{self, Free, Idle, Sweep, Worktree},
    lifecycle::Services,
    site::HostGone,
};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::time::Instant;

/// The longest the list waits for one host: a host slower than that shows
/// as unavailable, and the rest of the page comes.
const HOST_LIST_WAIT: Duration = Duration::from_secs(10);

/// How long a host's free space is reused before `df` runs there again.
/// The page loads the list again on each notice about worktrees or
/// tickets, and the host logs each program it runs.
const HOST_DISK_TTL: Duration = Duration::from_secs(60);

/// A host's size and free bytes, and when they were read.
type ReadDisk = (Instant, (u64, u64));

/// Each host's free space, by name.
static HOST_DISKS: LazyLock<Mutex<HashMap<String, ReadDisk>>> = LazyLock::new(Mutex::default);

/// A host's free space: the one read within [`HOST_DISK_TTL`], else `df`
/// on the host. A `df` that fails is asked again on the next poll.
async fn host_disk(svc: &Services, host: &str) -> Option<(u64, u64)> {
    let cached = crate::scheduler::lock(&HOST_DISKS).get(host).copied();
    if let Some((at, disk)) = cached
        && at.elapsed() < HOST_DISK_TTL
    {
        return Some(disk);
    }
    let disk = cleanup::disk(svc).await?;
    crate::scheduler::lock(&HOST_DISKS).insert(host.to_owned(), (Instant::now(), disk));
    Some(disk)
}

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/worktrees", get(list))
        .route("/api/worktrees/size", get(size))
        .route("/api/worktrees/clean", post(clean))
}

#[derive(Clone, Copy, Debug, Serialize)]
struct Disk {
    size_bytes: u64,
    free_bytes: u64,
}

impl Disk {
    fn of(found: Option<(u64, u64)>) -> Option<Self> {
        found.map(|(size_bytes, free_bytes)| Self {
            size_bytes,
            free_bytes,
        })
    }
}

/// One remote host on the Disk page.
#[derive(Debug, Serialize)]
struct HostDisk {
    name: String,
    /// Whether its worktrees and disk could be read.
    available: bool,
    disk: Option<Disk>,
    /// Why it is unavailable.
    error: Option<String>,
}

/// Every worktree with its ticket, and the disk they are on, for the
/// daemon's machine (`disk`) and each host the hub knows (`hosts`). Quick:
/// the sizes come one by one from `/api/worktrees/size`. A host that is
/// offline or slow is unavailable, and never holds up the rest.
async fn list(State(web): State<Web>) -> ApiResult<Value> {
    let server = async {
        let (worktrees, disk) = tokio::join!(cleanup::survey(&web.svc), cleanup::disk(&web.svc));
        (worktrees, disk)
    };
    let ((worktrees, disk), hosts) = tokio::join!(server, survey_hosts(&web.svc));
    let mut worktrees = worktrees?;
    let mut views = Vec::new();
    for (view, found) in hosts {
        worktrees.extend(found);
        views.push(view);
    }
    Ok(Json(json!({
        "worktrees": worktrees,
        "disk": Disk::of(disk),
        "hosts": views,
    })))
}

/// Each host the hub knows, by name, surveyed at the same time. None
/// without hosts.
async fn survey_hosts(svc: &Arc<Services>) -> Vec<(HostDisk, Vec<Worktree>)> {
    let Some(hub) = &svc.hub else {
        return Vec::new();
    };
    let mut set = tokio::task::JoinSet::new();
    for host in hub.hosts() {
        let svc = Arc::clone(svc);
        set.spawn(async move { survey_host(&svc, host.name, host.online).await });
    }
    let mut all = Vec::new();
    while let Some(done) = set.join_next().await {
        match done {
            Ok(surveyed) => all.push(surveyed),
            // A survey that panicked leaves its host out; the page still comes.
            Err(e) => crate::scheduler::log(&format!("web: a host survey failed: {e}")),
        }
    }
    all.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    all
}

async fn survey_host(svc: &Arc<Services>, name: String, online: bool) -> (HostDisk, Vec<Worktree>) {
    let unavailable = |name: String, error: String| HostDisk {
        name,
        available: false,
        disk: None,
        error: Some(error),
    };
    if !online {
        return (unavailable(name, "offline".into()), Vec::new());
    }
    let read = async {
        let on = svc.on_host(&name, HOST_LIST_WAIT)?;
        let (worktrees, disk) = tokio::join!(cleanup::survey(&on), host_disk(&on, &name));
        anyhow::Ok((worktrees?, disk))
    };
    match tokio::time::timeout(HOST_LIST_WAIT, read).await {
        Ok(Ok((worktrees, disk))) => {
            let view = HostDisk {
                name,
                available: true,
                disk: Disk::of(disk),
                error: None,
            };
            (view, worktrees)
        }
        Ok(Err(e)) => (unavailable(name, format!("{e:#}")), Vec::new()),
        Err(_) => (unavailable(name, "no answer in time".into()), Vec::new()),
    }
}

#[derive(Debug, Deserialize)]
struct SizeQuery {
    path: PathBuf,
    /// The host the worktree is on; none for the daemon's machine.
    host: Option<String>,
}

/// The size of one worktree that `/api/worktrees` lists, on the machine
/// it is on: two machines can have the same path.
async fn size(State(web): State<Web>, Query(q): Query<SizeQuery>) -> ApiResult<Value> {
    let measured = match &q.host {
        None => cleanup::measure(&web.svc, &q.path).await?,
        Some(host) => measure_on(&web.svc, host, &q.path).await?,
    };
    let Some(bytes) = measured else {
        let message = format!("{} is not a worktree on disk", q.path.display());
        return Err(ApiError::new(StatusCode::NOT_FOUND, message));
    };
    Ok(Json(
        json!({ "path": q.path, "host": q.host, "bytes": bytes }),
    ))
}

/// Measure `path` on `host`: `None` when it is not one of that host's
/// worktrees, or hosts are off; 503 when the host is offline. A `du` that
/// takes too long once its turn came is an error of its own (500), not an
/// offline host.
async fn measure_on(
    svc: &Arc<Services>,
    host: &str,
    path: &std::path::Path,
) -> Result<Option<u64>, ApiError> {
    if svc.hub.is_none() {
        return Ok(None);
    }
    let offline = |why: &dyn std::fmt::Display| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("host offline: {why}"),
        )
    };
    let measured = async {
        let on = svc.on_host(host, cleanup::MEASURE_TIMEOUT)?;
        cleanup::measure(&on, path).await
    };
    match measured.await {
        Ok(bytes) => Ok(bytes),
        Err(e) if e.is::<HostGone>() => Err(offline(&format!("{e:#}"))),
        Err(e) => Err(e.into()),
    }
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

/// Delete the worktrees no unfinished ticket uses on the daemon's machine,
/// as `amaru clean` does, or with `build`, free the build output of those
/// kept there. The main loop deletes those of the hosts.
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
    let (freed, unknown) = cleanup::known_total(&deleted);
    if !options.dry_run {
        log_removed(&deleted);
    }
    Ok(Json(json!({
        "deleted": deleted,
        "failed": failed,
        "freed_bytes": freed,
        "dry_run": options.dry_run,
        "unknown_sizes": unknown,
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
        let size = cleanup::human_opt(r.bytes);
        let path = r.path.display();
        crate::scheduler::log(&format!("web: removed the worktree {path} ({size})"));
    }
}
