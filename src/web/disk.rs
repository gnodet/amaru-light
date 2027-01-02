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
    collections::{BTreeMap, HashMap, HashSet},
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
    /// With `build`, only these worktrees: the ones the page listed. None
    /// for every one that is due, on the daemon's machine and each online
    /// host.
    worktrees: Option<Vec<Target>>,
}

/// One worktree a request names, on the machine it is on: two machines can
/// have the same path.
#[derive(Debug, Deserialize)]
struct Target {
    /// The host; none for the daemon's machine.
    host: Option<String>,
    path: PathBuf,
}

/// Delete the worktrees no unfinished ticket uses on the daemon's machine,
/// as `amaru clean` does; the main loop deletes those of the hosts. With
/// `build`, free the build output of the worktrees kept, there and on the
/// hosts.
async fn clean(State(web): State<Web>, body: Option<Json<CleanBody>>) -> ApiResult<Value> {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    if body.build.build {
        return free_build(&web, body.build.dry_run, body.build.worktrees).await;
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

/// A host whose build output a request could not free: offline, lost
/// during the pass, or failing to list its worktrees.
#[derive(Debug, Serialize)]
struct Unreached {
    host: String,
    error: String,
    /// The worktrees the request named there.
    worktrees: Vec<PathBuf>,
}

/// What a request freed, everywhere.
#[derive(Debug, Default)]
struct Report {
    freed: Vec<cleanup::Freed>,
    failed: Vec<cleanup::Freed>,
    offline: Vec<Unreached>,
}

/// Free the build output of the worktrees kept for a review or blocked, as
/// `amaru clean --build` does on the daemon's machine, and on the hosts, and
/// of the tickets whose job waits for a worker slot, which this request reads
/// from the daemon's own queue (`Services::slots`). The daemon's jobs are kept
/// out through `Services::cleaning`, which the scheduler and every host's
/// services share.
async fn free_build(web: &Web, dry_run: bool, targets: Option<Vec<Target>>) -> ApiResult<Value> {
    // In a task of its own: closing the page drops this request, and with it
    // the pass, which would let go of its claim on a ticket while the clean
    // command's processes go on, and leave the other worktrees as they are.
    let svc = Arc::clone(&web.svc);
    let pass = tokio::spawn(async move { free_everywhere(&svc, dry_run, targets).await });
    let report = pass
        .await
        .map_err(|e| ApiError::rejected(&anyhow::Error::from(e)))?
        .map_err(|e| ApiError::rejected(&e))?;
    let (bytes, unknown) = cleanup::known_freed(&report.freed);
    Ok(Json(json!({
        "freed": report.freed,
        "failed": report.failed,
        "offline": report.offline,
        "freed_bytes": bytes,
        "unknown_sizes": unknown,
        "dry_run": dry_run,
    })))
}

/// The worktrees to free on each machine (`None` for the daemon's): those
/// listed, or without a list every one that is due, on the daemon's machine
/// and each online host.
fn machines(
    svc: &Services,
    targets: Option<Vec<Target>>,
) -> BTreeMap<Option<String>, Option<HashSet<PathBuf>>> {
    let mut plan = BTreeMap::new();
    let Some(targets) = targets else {
        plan.insert(None, None);
        let hosts = svc.hub.iter().flat_map(|hub| hub.hosts());
        for host in hosts.filter(|h| h.online) {
            plan.insert(Some(host.name), None);
        }
        return plan;
    };
    for target in targets {
        let only = plan
            .entry(target.host)
            .or_insert_with(|| Some(HashSet::new()));
        only.get_or_insert_with(HashSet::new).insert(target.path);
    }
    plan
}

/// Free on every machine at once, and log it. A host that cannot be reached
/// is reported in `offline`, and the others go on; a failure on the
/// daemon's machine fails the request.
async fn free_everywhere(
    svc: &Arc<Services>,
    dry_run: bool,
    targets: Option<Vec<Target>>,
) -> anyhow::Result<Report> {
    let mut set = passes(svc, dry_run, targets);
    // Every machine finishes before the request answers, an error included:
    // dropping the set would abort the passes still running, and a pass
    // aborted in its clean lets go of its claim on the ticket while the
    // command goes on.
    let mut report = Report::default();
    let mut first_error = None;
    while let Some(joined) = set.join_next().await {
        let (host, only, done) = match joined {
            Ok(done) => done,
            Err(e) => {
                first_error.get_or_insert(anyhow::Error::from(e));
                continue;
            }
        };
        match (host, done) {
            (_, Ok(all)) => report.add(all, dry_run),
            (None, Err(e)) => _ = first_error.get_or_insert(e),
            (Some(host), Err(e)) => report.offline.push(unreached(host, &e, only)),
        }
    }
    if let Some(e) = first_error {
        return Err(e);
    }
    report.offline.sort_by(|a, b| a.host.cmp(&b.host));
    Ok(report)
}

impl Report {
    /// One machine's pass, logged.
    fn add(&mut self, all: Vec<cleanup::Freed>, dry_run: bool) {
        let (failed, freed): (Vec<_>, Vec<_>) = all.into_iter().partition(|r| r.error.is_some());
        log_freed(&freed, &failed, dry_run);
        self.freed.extend(freed);
        self.failed.extend(failed);
    }
}

/// What each machine's pass gives: its host, the worktrees the request
/// named there, and what was freed.
type Pass = (
    Option<String>,
    Option<HashSet<PathBuf>>,
    anyhow::Result<Vec<cleanup::Freed>>,
);

/// The passes of a request, one for each machine, started at once.
fn passes(
    svc: &Arc<Services>,
    dry_run: bool,
    targets: Option<Vec<Target>>,
) -> tokio::task::JoinSet<Pass> {
    let mut set = tokio::task::JoinSet::new();
    for (host, only) in machines(svc, targets) {
        let svc = Arc::clone(svc);
        set.spawn(async move {
            let done = free_on(&svc, host.as_deref(), only.clone(), dry_run).await;
            (host, only, done)
        });
    }
    set
}

/// Free what a request names on one machine: `host`, or the daemon's for
/// `None`; every worktree that is due there without `only`.
async fn free_on(
    svc: &Arc<Services>,
    host: Option<&str>,
    only: Option<HashSet<PathBuf>>,
    dry_run: bool,
) -> anyhow::Result<Vec<cleanup::Freed>> {
    let options = Free {
        dry_run,
        idle: Idle::Ignore,
        only,
        ..Free::default()
    };
    let on = match host {
        Some(host) => svc.on_host(host, cleanup::CLEAN_WAIT)?,
        None => Arc::clone(svc),
    };
    cleanup::free_build(&on, &options).await
}

/// A host the request could not free on, logged.
fn unreached(host: String, e: &anyhow::Error, only: Option<HashSet<PathBuf>>) -> Unreached {
    let error = format!("{e:#}");
    crate::scheduler::log(&format!(
        "web: cannot free the build output on host {host}: {error}"
    ));
    let mut worktrees: Vec<PathBuf> = only.into_iter().flatten().collect();
    worktrees.sort();
    Unreached {
        host,
        error,
        worktrees,
    }
}

/// "path" or "path on host mac", for the log.
fn place(r: &cleanup::Freed) -> String {
    let path = r.path.display();
    match &r.host {
        Some(host) => format!("{path} on host {host}"),
        None => path.to_string(),
    }
}

fn log_freed(freed: &[cleanup::Freed], failed: &[cleanup::Freed], dry_run: bool) {
    if !dry_run {
        for r in freed {
            let size = cleanup::human_opt(r.bytes);
            let at = place(r);
            crate::scheduler::log(&format!("web: freed the build output of {at} ({size})"));
        }
    }
    for r in failed {
        let error = r.error.as_deref().unwrap_or_default();
        let at = place(r);
        crate::scheduler::log(&format!(
            "web: cannot free the build output of {at}: {error}"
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
