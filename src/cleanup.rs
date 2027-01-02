//! Freeing disk, in two passes. [`sweep`] deletes the worktrees no
//! unfinished ticket uses, with the build output in them. [`free_build`]
//! runs the project's `workspace.clean` command in the worktrees that stay
//! for a review, blocked, or whose ticket waits for a worker slot, so their
//! build output goes and their checkout, branch and uncommitted work remain.
//! The daemon does both on every poll, on its own machine and on each
//! connected host; `amaru clean` and the Disk page do them by hand. On a
//! remote host the sizes and the free space come from `du` and `df` run there
//! through `Op::Run`, and the marker, the clean command and the check that
//! the worktree is still there go through its [`Site`] too: the daemon cannot
//! walk another machine's files, and two machines can have the same path.

use crate::{
    changes::Notice,
    db::Conflict,
    lifecycle::Services,
    scheduler::{WAITING_FOR_SLOT, lock},
    settings::CleanSettings,
    site::{self, HostGone, Site},
    ticket::{Goal, State, Ticket},
    worktree::{disk_usage, measure_usage},
};
use amaru_support::disk;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

/// The longest `du` may take on a host for the Disk page.
pub const MEASURE_TIMEOUT: Duration = Duration::from_secs(120);
/// The same for `sweep`, which runs in the main loop: past it the size of a
/// worktree it deletes on a host is unknown.
const SWEEP_MEASURE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a host's file calls may take while its build output is freed.
/// Longer than the main loop's wait, so that the clean command itself runs
/// as a long call, bounded by `workspace.clean.timeout`.
pub const CLEAN_WAIT: Duration = Duration::from_secs(60);
/// The markers read at once on a host for [`survey`], which the Disk page
/// waits for.
const MARKER_READS: usize = 8;

/// What to delete besides the worktrees of finished tickets.
#[derive(Clone, Debug, Default)]
pub struct Sweep {
    /// Tickets with a job running; their worktrees stay whatever their state.
    pub running: Vec<i64>,
    /// Also delete the worktrees of blocked tickets. Their branches stay, and
    /// unblocking recreates the worktree from the branch.
    pub blocked: bool,
    /// Report what would be deleted, and delete nothing.
    pub dry_run: bool,
}

/// One worktree deleted, or that a dry run would delete, or that could not
/// be deleted.
#[derive(Clone, Debug, Serialize)]
pub struct Removed {
    pub repo: String,
    pub path: PathBuf,
    /// `None` when it could not be measured, as on a host that did not
    /// answer: never passed off as 0.
    pub bytes: Option<u64>,
    /// Why it could not be deleted.
    pub error: Option<String>,
}

/// Lowercase, because repository names on GitHub are not case-sensitive and
/// a ticket may spell its repository differently from the project.
fn key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// The worktree paths a ticket may be using: the one it recorded, and the
/// one its branch gets.
fn paths(svc: &Services, ticket: &Ticket) -> Vec<String> {
    let mut keys: Vec<String> = ticket.worktree.iter().map(|p| key(p)).collect();
    if let Some(branch) = &ticket.branch {
        let project = svc.settings.project(&ticket.repo);
        let repos = [Some(ticket.repo.as_str()), project.map(|p| p.repo.as_str())];
        for repo in repos.into_iter().flatten() {
            keys.push(key(&svc.workspace.path_of(repo, branch)));
        }
    }
    keys
}

/// Delete every worktree that no unfinished ticket uses: those of tickets
/// that are done or cancelled, and those whose ticket no longer exists. A
/// worktree that cannot be deleted is reported, and the others still go.
pub async fn sweep(svc: &Services, options: &Sweep) -> Result<Vec<Removed>> {
    // List the directories before reading the tickets: a ticket records its
    // branch before its worktree is created, so a worktree that exists now
    // belongs to a ticket the read below sees.
    let found = svc.workspace.worktrees().await?;
    let keep = in_use(svc, options)?;
    let mut removed = Vec::new();
    for (repo, path) in found {
        if keep.contains(&key(&path)) {
            continue;
        }
        let bytes = swept_bytes(svc, &path).await?;
        let error = if options.dry_run {
            None
        } else {
            let result = svc.workspace.remove(&repo, &path).await;
            result.err().map(|e| format!("{e:#}"))
        };
        removed.push(Removed {
            repo,
            path,
            bytes,
            error,
        });
    }
    if !options.dry_run && removed.iter().any(|r| r.error.is_none()) {
        svc.store.changes().publish(Notice::Worktrees);
    }
    Ok(removed)
}

/// Bytes a worktree that `sweep` deletes takes. On a remote site `du` runs
/// on the host; when it fails or the host does not answer the size is
/// `None`, and the worktree still goes.
async fn swept_bytes(svc: &Services, path: &Path) -> Result<Option<u64>> {
    let site = svc.workspace.site();
    if let Some(host) = site.host() {
        return Ok(match du(site, path, SWEEP_MEASURE_TIMEOUT).await {
            Ok(bytes) => Some(bytes),
            // The worktree still goes: its size only goes into the log.
            Err(e) => {
                let at = path.display();
                crate::scheduler::log(&format!("size of {at} on host {host} unknown: {e:#}"));
                None
            }
        });
    }
    let measured = path.to_path_buf();
    Ok(Some(
        tokio::task::spawn_blocking(move || disk_usage(&measured)).await?,
    ))
}

/// The bytes `du -sk` gives for one worktree on `site`, run in the worktree
/// itself so that a host refuses a path outside its root. `du` counts the
/// blocks the files take, so it can differ a little from the walk on the
/// daemon's machine, which adds up file lengths. Like the walk there, a
/// file deleted during the walk (a build running in the worktree) counts as
/// 0; any other failure, such as a directory it cannot read, gives no size.
async fn du(site: &dyn Site, path: &Path, timeout: Duration) -> Result<u64> {
    let spec = crate::process::Spec {
        program: "du".into(),
        args: vec!["-sk".into(), ".".into()],
        cwd: path.to_path_buf(),
        timeout,
        ..crate::process::Spec::default()
    };
    let mut out = String::new();
    let output = site
        .run_watched(&spec, None, &mut |line| {
            out.push_str(line);
            out.push('\n');
            crate::process::Line::Progress
        })
        .await?;
    du_size(output.success(), &out, &output.stderr)
        .with_context(|| format!("du gave no size for {}", path.display()))
}

/// The size a `du -sk` run gives: its total when it succeeded, or when it
/// failed only because entries vanished during its walk.
fn du_size(success: bool, stdout: &str, stderr: &str) -> Result<u64> {
    let vanished = |line: &str| line.trim_end().ends_with("No such file or directory");
    let mut errors = stderr.lines().filter(|l| !l.trim().is_empty()).peekable();
    let only_vanished = errors.peek().is_some() && errors.all(vanished);
    if !success && !only_vanished {
        anyhow::bail!("du failed: {}", stderr.trim());
    }
    parse_du(stdout).context("no total in its output")
}

/// The first field of `du -sk`, in KiB, as bytes.
fn parse_du(out: &str) -> Option<u64> {
    let kib: u64 = out
        .lines()
        .next()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    kib.checked_mul(1024)
}

/// The worktree paths to keep. With `options.blocked`, blocked tickets give
/// theirs up, and forget them.
/// Only the tickets of the machine being swept count, as in [`survey`]: a
/// worktree the Disk page lists as left over is one this deletes.
fn in_use(svc: &Services, options: &Sweep) -> Result<HashSet<String>> {
    let here = svc.workspace.site().host();
    let mut keep = HashSet::new();
    for ticket in svc.store.unfinished()? {
        if machine_of(svc, &ticket) != here {
            continue;
        }
        let running = options.running.contains(&ticket.id);
        let forget = options.blocked && ticket.state == State::Blocked && !running;
        if forget
            && (options.dry_run || ticket.worktree.is_none() || forget_worktree(svc, &ticket)?)
        {
            continue;
        }
        keep.extend(paths(svc, &ticket));
    }
    for id in &options.running {
        if let Some(ticket) = svc.store.get(*id)?
            && machine_of(svc, &ticket) == here
        {
            keep.extend(paths(svc, &ticket));
        }
    }
    Ok(keep)
}

/// Forget a blocked ticket's worktree; false when the ticket changed since
/// it was read, as when a job just started on it: it keeps its worktree.
fn forget_worktree(svc: &Services, ticket: &Ticket) -> Result<bool> {
    let mut forgotten = ticket.clone();
    forgotten.worktree = None;
    match svc.store.save(&mut forgotten) {
        Ok(()) => Ok(true),
        Err(e) if e.is::<Conflict>() => Ok(false),
        Err(e) => Err(e),
    }
}

/// The ticket event of a worktree whose build output was freed.
pub const BUILD_CLEANED: &str = "BUILD_CLEANED";
/// The ticket event of a `workspace.clean` command that failed.
pub const BUILD_CLEAN_FAILED: &str = "BUILD_CLEAN_FAILED";
/// The ticket events that are no activity on it: the clean's own, and a job
/// waiting for a worker slot, which builds nothing. None of them restarts
/// `workspace.clean.after`, or makes a freed worktree look built again.
const NOT_ACTIVITY: [&str; 3] = [BUILD_CLEANED, BUILD_CLEAN_FAILED, WAITING_FOR_SLOT];

/// How long the daemon waits at least before it runs a clean command that
/// failed again, when nothing happened on the ticket since: a typo in the
/// command, or a tool missing on the host, would otherwise cost a run (up to
/// `clean.timeout`) and a timeline line at every poll.
const RETRY_FAILED: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

/// Written in a worktree once its build output is freed, with the time. It
/// lives under `.amaru/`, which no commit takes, so it is not uncommitted
/// work either.
const MARKER: &str = ".amaru/build-cleaned";

/// Whether [`free_build`] waits for `workspace.clean.after`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Idle {
    /// Only worktrees untouched for that long: the daemon on its own.
    #[default]
    Respect,
    /// Any worktree, now: a person asked.
    Ignore,
}

/// Which worktrees to free the build output of.
#[derive(Clone, Debug, Default)]
pub struct Free {
    /// Tickets with a job running; their worktrees are left alone, unless
    /// the job only waits for a worker slot (see [`Services::slots`]).
    pub running: Vec<i64>,
    /// Report what would be freed, and run nothing.
    pub dry_run: bool,
    pub idle: Idle,
    /// Only these worktrees of the machine, when a person listed them;
    /// `None` for every one that is due.
    pub only: Option<HashSet<PathBuf>>,
}

/// One worktree whose build output was freed, or that a dry run would
/// free, or whose clean command failed.
#[derive(Clone, Debug, Serialize)]
pub struct Freed {
    pub repo: String,
    pub path: PathBuf,
    pub ticket: i64,
    pub reference: String,
    /// What the command freed. In a dry run, the whole worktree: only the
    /// project's command knows what it removes, so it is an upper bound.
    /// `None` when it could not be measured: never passed off as 0.
    pub bytes: Option<u64>,
    /// Why it could not be freed.
    pub error: Option<String>,
    /// The host the worktree is on; `None` for the daemon's machine.
    pub host: Option<String>,
}

/// Whether the ticket's worktree is kept with build output to free: no job
/// runs in these states, and a ticket waiting for a review comes back to its
/// worktree, a blocked one may. Tickets queued for a worker slot are the
/// other case, which the state does not tell: see [`waits_for_slot`]. Never
/// a review of someone else's pull request: its worktree is their commit,
/// which nobody vouched for, and a clean command does what the checkout
/// tells it (a `pom.xml`, a `.cargo/config.toml`, a script of its own).
const fn kept(ticket: &Ticket) -> bool {
    !matches!(ticket.goal(), Goal::Review)
        && matches!(ticket.state, State::AwaitingReview | State::Blocked)
}

/// Whether the ticket's job waits for a worker slot and runs nothing yet,
/// whatever its state: `CHECKING` is also the state of checks that run. Only
/// the daemon's queue knows it, which the web server shares; elsewhere, as
/// in `amaru clean --build`, no ticket waits. Never a review of someone
/// else's pull request, as in [`kept`].
fn waits_for_slot(svc: &Services, ticket: &Ticket) -> bool {
    !matches!(ticket.goal(), Goal::Review) && svc.slots.only_waits(ticket.id)
}

/// What is known about a worktree's build output.
struct BuildState {
    clean: CleanSettings,
    /// When its build output was last freed.
    cleaned_at: Option<DateTime<Utc>>,
    /// The ticket's latest event, leaving out the clean's own.
    active_at: Option<DateTime<Utc>>,
    /// When its clean command last failed.
    failed_at: Option<DateTime<Utc>>,
    /// When the ticket last recorded its build output freed.
    freed_at: Option<DateTime<Utc>>,
}

impl BuildState {
    /// Nothing happened on the ticket since its build output was freed.
    fn is_clean(&self) -> bool {
        match (self.cleaned_at, self.active_at) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(cleaned), Some(active)) => active <= cleaned,
        }
    }

    /// The clean command failed, and the ticket was untouched since, for
    /// less than [`RETRY_FAILED`] or `clean.after` if longer: the daemon does
    /// not run a failing command again on every poll.
    fn waits_after_failure(&self, now: DateTime<Utc>) -> bool {
        let Some(failed) = self.failed_at else {
            return false;
        };
        if self.active_at.is_some_and(|active| active > failed) {
            return false;
        }
        let wait = self.clean.after.0.max(RETRY_FAILED);
        // A failure in the future (a clock set back) still waits.
        now.signed_duration_since(failed)
            .to_std()
            .is_ok_and(|since| since < wait)
            || failed > now
    }

    /// Whether the daemon's own pass may find the worktree due, from what the
    /// store says: idle for long enough, not waiting after a failure, and not
    /// recorded freed since the ticket last changed. The marker decides.
    fn may_be_due(&self, now: DateTime<Utc>) -> bool {
        let freed = match (self.freed_at, self.active_at) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(freed), Some(active)) => active <= freed,
        };
        !freed && self.is_idle(now) && !self.waits_after_failure(now)
    }

    /// The ticket was untouched for `workspace.clean.after`.
    fn is_idle(&self, now: DateTime<Utc>) -> bool {
        self.active_at.is_none_or(|active| {
            now.signed_duration_since(active)
                .to_std()
                .is_ok_and(|idle| idle >= self.clean.after.0)
        })
    }
}

fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text.trim())
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// The build output of `owner`'s worktree at `path`; `None` when its project
/// does not say how to free it. A small read on the worktree's machine and
/// three store queries.
async fn build_state(svc: &Services, owner: &Ticket, path: &Path) -> Result<Option<BuildState>> {
    let Some(mut state) = recorded(svc, owner)? else {
        return Ok(None);
    };
    state.cleaned_at = marker(svc, path).await?;
    Ok(Some(state))
}

/// What the store knows of `owner`'s build output, without the marker:
/// `cleaned_at` is not read yet. `None` when its project does not say how
/// to free it.
fn recorded(svc: &Services, owner: &Ticket) -> Result<Option<BuildState>> {
    let Some(project) = svc.settings.project(&owner.repo) else {
        return Ok(None);
    };
    let Some(clean) = project.workspace.clean.clone() else {
        return Ok(None);
    };
    let at = |event: Option<crate::db::Event>| event.and_then(|e| parse_time(&e.at));
    let active_at = svc
        .store
        .last_event_at(owner.id, &NOT_ACTIVITY)?
        .as_deref()
        .and_then(parse_time);
    Ok(Some(BuildState {
        clean,
        cleaned_at: None,
        active_at,
        failed_at: at(svc.store.last_event(owner.id, BUILD_CLEAN_FAILED)?),
        freed_at: at(svc.store.last_event(owner.id, BUILD_CLEANED)?),
    }))
}

/// When the worktree at `path` was last freed, from its marker on its
/// machine.
async fn marker(svc: &Services, path: &Path) -> Result<Option<DateTime<Utc>>> {
    let marker = svc.workspace.site().read(&path.join(MARKER)).await;
    Ok(marker
        .with_context(|| format!("reading {MARKER} in {}", path.display()))?
        // A marker that does not parse counts as none: the clean runs again.
        .and_then(|text| parse_time(&String::from_utf8_lossy(&text))))
}

/// A ticket id held in `Services::cleaning` while its build output is freed;
/// dropping it lets the scheduler start the ticket again, and wakes it in
/// case a review came in meanwhile.
struct Cleaning<'a> {
    svc: &'a Services,
    id: i64,
}

impl<'a> Cleaning<'a> {
    /// `None` when the ticket is being cleaned already.
    fn claim(svc: &'a Services, id: i64) -> Option<Self> {
        // Not `then_some`: it would build, and drop, a guard for a ticket
        // someone else holds, and free it from under them.
        let claimed = lock(&svc.cleaning).insert(id);
        if claimed {
            Some(Self { svc, id })
        } else {
            None
        }
    }
}

impl Drop for Cleaning<'_> {
    fn drop(&mut self) {
        lock(&self.svc.cleaning).remove(&self.id);
        self.svc.queue_wake(self.id);
    }
}

/// Free the build output of the worktrees the cleanup keeps: those of
/// tickets waiting for a review, of blocked ones still kept, and of those
/// whose job waits for a worker slot, in projects with `workspace.clean`.
/// Their checkout, branch and uncommitted work stay; a worktree with a job
/// at work in it, or already freed since its ticket last changed, is left
/// alone. A queued ticket that gets its slot during the clean starts after
/// it. A command that fails is reported for its
/// worktree, and the others still go; the daemon runs it there again once
/// the ticket moved, or after [`RETRY_FAILED`], while a person's request
/// tries at once.
///
/// Only the worktrees of `svc.workspace` are freed: on the daemon's own
/// services those on its machine, on `Services::on_host` those of that host,
/// where the marker, the sizes and the command all run. A host that goes
/// away during the pass ends it with [`HostGone`]: the worktree being freed
/// gets no marker and no event, so a later pass runs its command again.
pub async fn free_build(svc: &Services, options: &Free) -> Result<Vec<Freed>> {
    let found = svc.workspace.worktrees().await?;
    // Only unfinished tickets are ever freed: the others need not be read.
    let owners = unfinished_owners(svc)?;
    let now = Utc::now();
    let mut freed = Vec::new();
    for (repo, path) in found {
        let Some(owner) = owners.get(&key(&path)) else {
            continue;
        };
        let listed = (options.only.as_ref()).is_none_or(|only| only.contains(&path));
        if listed && let Some(done) = free_due(svc, owner, (repo, path), options, now).await? {
            freed.push(done);
        }
    }
    // The Disk page shows the worktrees' sizes, and an event does not reload them.
    if !options.dry_run && freed.iter().any(|f| f.error.is_none()) {
        svc.store.changes().publish(Notice::Worktrees);
    }
    Ok(freed)
}

/// Free `owner`'s worktree at `path` if it is due: what was freed, or why
/// not; `None` when it is not due or was left alone. Only [`HostGone`] is
/// an error, which ends the machine's pass.
async fn free_due(
    svc: &Services,
    owner: &Ticket,
    (repo, path): (String, PathBuf),
    options: &Free,
    now: DateTime<Utc>,
) -> Result<Option<Freed>> {
    let done = match due(svc, owner, &path, options, now).await {
        Ok(Some(clean)) => free_one(svc, owner, &path, &clean, options.dry_run).await,
        Ok(None) => return Ok(None),
        Err(e) => Err(e),
    };
    let (bytes, error) = match done {
        Ok(Some(bytes)) => (bytes, None),
        Ok(None) => return Ok(None),
        Err(e) if e.is::<HostGone>() => return Err(e),
        Err(e) => (None, Some(format!("{e:#}"))),
    };
    Ok(Some(Freed {
        repo,
        path,
        ticket: owner.id,
        reference: owner.reference(),
        bytes,
        error,
        host: svc.workspace.site().host().map(str::to_owned),
    }))
}

/// The clean command to run in `owner`'s worktree at `path` now, if any.
/// The daemon's own pass asks the store first, and reads the marker on the
/// worktree's machine (a call to a host) only for a worktree that is idle,
/// not waiting after a failure, and not recorded freed since its ticket
/// last changed: not for every kept worktree at every poll.
async fn due(
    svc: &Services,
    owner: &Ticket,
    path: &Path,
    options: &Free,
    now: DateTime<Utc>,
) -> Result<Option<CleanSettings>> {
    // A job that waits for a slot is in `options.running` too.
    let idle_kept = kept(owner) && !options.running.contains(&owner.id);
    if !idle_kept && !waits_for_slot(svc, owner) {
        return Ok(None);
    }
    let Some(mut state) = recorded(svc, owner)? else {
        return Ok(None);
    };
    if options.idle == Idle::Respect && !state.may_be_due(now) {
        return Ok(None);
    }
    state.cleaned_at = marker(svc, path).await?;
    Ok((!state.is_clean()).then_some(state.clean))
}

/// Free one worktree's build output: the bytes freed (all of them for a dry
/// run; `None` inside when they could not be measured), or `None` when the
/// ticket started moving, is being freed by someone else, or lost its
/// worktree while the command ran.
async fn free_one(
    svc: &Services,
    owner: &Ticket,
    path: &Path,
    clean: &CleanSettings,
    dry_run: bool,
) -> Result<Option<Option<u64>>> {
    if dry_run {
        return Ok(Some(bytes_of(svc, path).await?));
    }
    let Some(_cleaning) = Cleaning::claim(svc, owner.id) else {
        return Ok(None);
    };
    // Read again once claimed: from here the scheduler starts no job on the
    // ticket, a waiting job that gets its slot waits for the clean, and one
    // that started before shows in its state or holds a slot.
    let Some(hold) = held(svc, owner, path).await? else {
        return Ok(None);
    };
    let before = bytes_of(svc, path).await?;
    let ran = run_clean(svc.workspace.site(), path, clean).await;
    // The host went away: the command may or may not have finished. Nothing
    // is written or recorded, so that a later pass runs it again; a failure
    // recorded here would hold that pass back for `RETRY_FAILED`.
    if ran.as_ref().is_err_and(anyhow::Error::is::<HostGone>) {
        return ran.map(|()| None);
    }
    // The pull request may have merged, the blocked retention run out or a
    // sweep run meanwhile, removing the worktree: then nothing is written
    // into it and nothing is recorded on the ticket.
    if !still_held(svc, owner, path, hold).await? {
        return Ok(None);
    }
    finish(svc, owner, path, before, ran).await
}

/// Why a claimed ticket's build output may be freed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hold {
    /// It is in a kept state: [`kept`].
    Kept,
    /// Its job waits for a worker slot: [`waits_for_slot`].
    Queued,
}

/// Why the claimed ticket's build output may be freed, if it still may: its
/// worktree is on its machine's disk, and it is in a kept state or its job
/// still waits for a slot. One that got its slot before the claim is at work.
async fn held(svc: &Services, owner: &Ticket, path: &Path) -> Result<Option<Hold>> {
    let Some(ticket) = svc.store.get(owner.id)? else {
        return Ok(None);
    };
    let hold = if kept(&ticket) {
        Hold::Kept
    } else if waits_for_slot(svc, &ticket) {
        Hold::Queued
    } else {
        return Ok(None);
    };
    let there = svc.workspace.site().exists(path).await?;
    Ok(there.then_some(hold))
}

/// After the command: the ticket is still as [`held`] found it and its
/// worktree still on its machine's disk. A queued one may have got its slot
/// meanwhile: its job waits for the clean and built nothing, so it still
/// needs a slot only.
async fn still_held(svc: &Services, owner: &Ticket, path: &Path, hold: Hold) -> Result<bool> {
    let still = svc.store.get(owner.id)?.is_some_and(|t| match hold {
        Hold::Kept => kept(&t),
        Hold::Queued => !matches!(t.goal(), Goal::Review) && t.state.needs_slot(),
    });
    Ok(still && svc.workspace.site().exists(path).await?)
}

/// Record how the command went; once it succeeded, mark the worktree freed.
async fn finish(
    svc: &Services,
    owner: &Ticket,
    path: &Path,
    before: Option<u64>,
    ran: Result<()>,
) -> Result<Option<Option<u64>>> {
    let host = svc.workspace.site().host();
    if let Err(e) = ran {
        let payload = json!({ "path": path, "host": host, "error": format!("{e:#}") });
        record(svc, owner, BUILD_CLEAN_FAILED, &payload);
        return Err(e);
    }
    let after = bytes_of(svc, path).await?;
    let bytes = before.zip(after).map(|(b, a)| b.saturating_sub(a));
    if !mark(svc.workspace.site(), path).await? {
        return Ok(None);
    }
    let payload = json!({ "path": path, "host": host, "bytes": bytes });
    record(svc, owner, BUILD_CLEANED, &payload);
    Ok(Some(bytes))
}

/// Write the marker on the worktree's machine; false when the worktree is
/// gone. Only `.amaru/` is created, never the worktree itself: a directory
/// left where a worktree was would make `git worktree add` refuse to
/// recreate it. So the shell runs in the worktree, which a missing one
/// refuses, rather than `Site::write`, which creates the parents.
async fn mark(site: &dyn Site, path: &Path) -> Result<bool> {
    let spec = crate::process::Spec {
        program: "sh".into(),
        args: vec![
            "-c".into(),
            format!("mkdir -p .amaru && printf %s \"$1\" > {MARKER}"),
            "sh".into(),
            crate::db::now(),
        ],
        cwd: path.to_path_buf(),
        timeout: Duration::from_secs(30),
        ..crate::process::Spec::default()
    };
    match site::capture_spec(site, &spec).await {
        Ok(_) => Ok(true),
        Err(e) if e.is::<HostGone>() => Err(e),
        Err(e) if site.exists(path).await? => {
            Err(e.context(format!("writing {MARKER} in {}", path.display())))
        }
        // The worktree is gone: nothing is written.
        Err(_) => Ok(false),
    }
}

/// The bytes under the worktree at `path`, on its machine: a walk off the
/// async threads on the daemon's, `du` on a host. `None` when it cannot be
/// measured, which is logged; a host that went away is [`HostGone`].
async fn bytes_of(svc: &Services, path: &Path) -> Result<Option<u64>> {
    let site = svc.workspace.site();
    let measured = match site.host() {
        Some(_) => du(site, path, MEASURE_TIMEOUT).await,
        None => {
            let walked = path.to_path_buf();
            tokio::task::spawn_blocking(move || measure_usage(&walked))
                .await?
                .map_err(anyhow::Error::from)
        }
    };
    match measured {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.is::<HostGone>() => Err(e),
        Err(e) => {
            let at = site.host().unwrap_or("this machine");
            let path = path.display();
            crate::scheduler::log(&format!("size of {path} on {at} unknown: {e:#}"));
            Ok(None)
        }
    }
}

/// Run the project's clean command in the worktree, on its machine; a
/// failure comes back with the end of the command's output.
async fn run_clean(site: &dyn Site, path: &Path, clean: &CleanSettings) -> Result<()> {
    let (exit, output) =
        site::shell(site, &clean.run, path.to_path_buf(), clean.timeout.0, None).await?;
    if exit == crate::process::Exit::Code(0) {
        return Ok(());
    }
    let lines: Vec<&str> = output.lines().collect();
    let tail = lines[lines.len().saturating_sub(5)..].join("\n");
    anyhow::bail!("`{}` ended with {exit:?}: {tail}", clean.run)
}

/// Note the clean on the ticket's timeline. The clean itself is done or
/// reported either way, so a store that cannot take the event only costs
/// the timeline its line: log it and go on.
fn record(svc: &Services, owner: &Ticket, kind: &str, payload: &serde_json::Value) {
    if let Err(e) = svc.store.event(owner.id, kind, payload) {
        crate::scheduler::log(&format!(
            "{}: cannot record {kind}: {e:#}",
            owner.reference()
        ));
    }
}

/// Whether a worktree on disk is still needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Usage {
    /// An unfinished ticket works in it.
    Active,
    /// Its ticket is blocked: kept for `workspace.keep_blocked`.
    Blocked,
    /// No unfinished ticket uses it; the next cleanup deletes it.
    Leftover,
}

/// A worktree on disk and the ticket it belongs to. Its size is measured
/// apart, with [`measure`].
#[derive(Clone, Debug, Serialize)]
pub struct Worktree {
    pub repo: String,
    pub path: PathBuf,
    /// The ticket of its branch: an unfinished one first, else the newest.
    pub ticket: Option<i64>,
    pub reference: Option<String>,
    pub state: Option<State>,
    pub usage: Usage,
    /// Its build output, when its project says how to free it.
    pub build: Option<Build>,
    /// The host it is on; `None` for the daemon's machine.
    pub host: Option<String>,
}

/// Whether a kept worktree's build output can be freed.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Build {
    /// Its ticket waits for a review, is blocked, or its job waits for a
    /// worker slot, and it is no review of someone else's pull request; it
    /// was not freed since the ticket last changed, and it is not being freed
    /// now. It does not wait for `workspace.clean.after`: a request does not
    /// either.
    pub cleanable: bool,
    /// Its build output was freed, and nothing happened on the ticket since
    /// (waiting for a slot does not count): the worktree is still clean.
    pub freed: bool,
    /// When its build output was last freed, whether or not the ticket built
    /// again since.
    pub cleaned_at: Option<String>,
}

/// The machine a ticket works on: its host when hosts are on, else the
/// daemon's machine.
fn machine_of<'a>(svc: &Services, ticket: &'a Ticket) -> Option<&'a str> {
    ticket.host().filter(|_| svc.hub.is_some())
}

/// The unfinished ticket of each worktree path. Cheap enough for every
/// poll: it reads only unfinished tickets. Only the tickets of the machine
/// `svc` works on count, so that two machines with the same root never take
/// each other's tickets.
fn unfinished_owners(svc: &Services) -> Result<HashMap<String, Ticket>> {
    let here = svc.workspace.site().host();
    let mut owners = HashMap::new();
    for ticket in svc.store.unfinished()? {
        if machine_of(svc, &ticket) != here {
            continue;
        }
        for path in paths(svc, &ticket) {
            owners.insert(path, ticket.clone());
        }
    }
    Ok(owners)
}

/// The ticket of each worktree path: an unfinished one when there is one,
/// else the newest, so a reused branch names its latest ticket. It reads
/// every ticket: for the Disk page, not for every poll.
fn owners(svc: &Services) -> Result<HashMap<String, Ticket>> {
    let here = svc.workspace.site().host();
    let mut owners = unfinished_owners(svc)?;
    for ticket in svc.store.recent(i64::MAX)? {
        if machine_of(svc, &ticket) != here {
            continue;
        }
        for path in paths(svc, &ticket) {
            owners.entry(path).or_insert_with(|| ticket.clone());
        }
    }
    Ok(owners)
}

/// [`build_of`] for the Disk page. A worktree whose marker or events cannot
/// be read shows no build state rather than failing the whole page; the
/// error goes to the log, and `free_build` reports it for that worktree.
async fn build_or_log(svc: &Services, owner: &Ticket, path: &Path) -> Option<Build> {
    build_of(svc, owner, path).await.unwrap_or_else(|e| {
        crate::scheduler::log(&format!("{}: {e:#}", path.display()));
        None
    })
}

/// What the Disk page shows of a kept worktree's build output.
async fn build_of(svc: &Services, owner: &Ticket, path: &Path) -> Result<Option<Build>> {
    Ok(build_state(svc, owner, path).await?.map(|b| Build {
        cleanable: (kept(owner) || waits_for_slot(svc, owner))
            && !b.is_clean()
            && !lock(&svc.cleaning).contains(&owner.id),
        freed: b.is_clean(),
        cleaned_at: b.cleaned_at.map(|t| t.to_rfc3339()),
    }))
}

/// Every worktree on disk with its ticket, whether a cleanup would delete
/// it, and whether its build output can be freed. Quick: it reads
/// directories, the store and a marker file in each kept worktree (a few at
/// once, on a host), not the files in the worktrees; [`measure`] sizes them
/// one by one. It lists the machine of `svc`'s workspace.
pub async fn survey(svc: &Services) -> Result<Vec<Worktree>> {
    use futures_util::stream::{self, StreamExt};
    let found = svc.workspace.worktrees().await?;
    let owners = owners(svc)?;
    let all = stream::iter(found)
        .map(|(repo, path)| surveyed(svc, owners.get(&key(&path)), repo, path))
        .buffered(MARKER_READS)
        .collect()
        .await;
    Ok(all)
}

/// One worktree of [`survey`], whose ticket is `owner`.
async fn surveyed(svc: &Services, owner: Option<&Ticket>, repo: String, path: PathBuf) -> Worktree {
    let usage = match owner.map(|t| t.state) {
        Some(State::Blocked) => Usage::Blocked,
        Some(s) if !s.is_terminal() => Usage::Active,
        _ => Usage::Leftover,
    };
    let build = match owner {
        Some(owner) if usage != Usage::Leftover => build_or_log(svc, owner, &path).await,
        _ => None,
    };
    Worktree {
        repo,
        path,
        ticket: owner.map(|t| t.id),
        reference: owner.map(Ticket::reference),
        state: owner.map(|t| t.state),
        usage,
        build,
        host: svc.workspace.site().host().map(str::to_owned),
    }
}

/// Walks over worktree files at once for [`measure`]: more only make the
/// disk seek. `sweep` measures what it deletes outside this limit, so that
/// a cleanup never waits behind the Disk page.
static MEASURING: Semaphore = Semaphore::const_new(4);

/// `du` runs at once on each host for [`measure`].
const HOST_MEASURES: usize = 2;

/// The limit of `du` runs on each host, by host name.
static HOST_MEASURING: LazyLock<Mutex<HashMap<String, Arc<Semaphore>>>> =
    LazyLock::new(Mutex::default);

/// The size in bytes of one worktree on disk; `None` when `path` is not one
/// of the worktrees [`survey`] lists, or is gone by the time its walk starts
/// (a cleanup deleted it). A file that cannot be read fails the measure
/// rather than giving a partial size. It walks over every file, so it is
/// slow on large build trees: call it when asked, not on every poll. On a
/// remote host's site it runs `du` there, a few at a time per host.
pub async fn measure(svc: &Services, path: &Path) -> Result<Option<u64>> {
    let known = svc
        .workspace
        .worktrees()
        .await?
        .into_iter()
        .any(|(_, p)| p == path);
    if !known {
        return Ok(None);
    }
    let site = svc.workspace.site();
    if let Some(host) = site.host() {
        return measure_on_host(site, host, path).await.map(Some);
    }
    let measured = path.to_path_buf();
    match walk(&MEASURING, move || measure_usage(&measured)).await? {
        Ok(bytes) => Ok(Some(bytes)),
        // Only the root reports `NotFound`: the worktree is gone.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::Error::new(e).context(format!("measuring {}", path.display()))),
    }
}

/// [`measure`] on a host: `du` once one of the host's permits is free. The
/// wait starts then, not in the queue.
async fn measure_on_host(site: &dyn Site, host: &str, path: &Path) -> Result<u64> {
    let limit = {
        let mut limits = crate::scheduler::lock(&HOST_MEASURING);
        let limit = limits.entry(host.to_owned());
        Arc::clone(limit.or_insert_with(|| Arc::new(Semaphore::new(HOST_MEASURES))))
    };
    let _permit = limit.acquire().await?;
    let wait = MEASURE_TIMEOUT + Duration::from_secs(15);
    match tokio::time::timeout(wait, du(site, path, MEASURE_TIMEOUT)).await {
        Ok(bytes) => bytes,
        Err(_) => anyhow::bail!(
            "measuring {} on host {host} timed out after {} s",
            path.display(),
            wait.as_secs()
        ),
    }
}

/// Runs a blocking walk once `limit` has a permit for it. The permit goes
/// into the walk, not the caller's future: a walk cannot be cancelled, so a
/// request dropped mid-walk (a closed tab) keeps its permit until the walk
/// ends, and `limit` still bounds the walks running on the disk.
async fn walk<T: Send + 'static>(
    limit: &'static tokio::sync::Semaphore,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T> {
    let permit = limit.acquire().await?;
    Ok(tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await?)
}

/// The size and free space, in bytes, of the file system that holds the
/// worktrees; `None` when `df` cannot tell. On a remote host `df` runs
/// there, in the host's root.
pub async fn disk(svc: &Services) -> Option<(u64, u64)> {
    let site = svc.workspace.site();
    if site.host().is_none() {
        return disk::space(svc.workspace.root()).await;
    }
    // An empty directory is the host's root.
    let timeout = Duration::from_secs(10);
    let out = site::capture(site, "df", &["-Pk", "."], Path::new(""), timeout)
        .await
        .ok()?;
    disk::read(&out)
}

/// A size that may be unknown, for the log and the command line.
pub fn human_opt(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "size unknown".to_owned(), disk::human)
}

/// The bytes of the worktrees in `removed` whose size is known, and how
/// many have none.
pub fn known_total(removed: &[Removed]) -> (u64, usize) {
    let bytes = removed.iter().filter_map(|r| r.bytes).sum();
    let unknown = removed.iter().filter(|r| r.bytes.is_none()).count();
    (bytes, unknown)
}

/// The bytes freed in `freed` whose size is known, and how many have none.
pub fn known_freed(freed: &[Freed]) -> (u64, usize) {
    let bytes = freed.iter().filter_map(|f| f.bytes).sum();
    let unknown = freed.iter().filter(|f| f.bytes.is_none()).count();
    (bytes, unknown)
}

/// [`known_freed`] in words: "1.5 KB", or "1.5 KB, 2 of unknown size".
pub fn human_freed(freed: &[Freed]) -> String {
    match known_freed(freed) {
        (bytes, 0) => disk::human(bytes),
        (bytes, unknown) => format!("{}, {unknown} of unknown size", disk::human(bytes)),
    }
}

/// [`known_total`] in words: "1.5 KB", or "1.5 KB, 2 of unknown size".
pub fn human_total(removed: &[Removed]) -> String {
    match known_total(removed) {
        (bytes, 0) => disk::human(bytes),
        (bytes, unknown) => format!("{}, {unknown} of unknown size", disk::human(bytes)),
    }
}

#[cfg(test)]
mod host_test;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lifecycle::BLOCKED_LABEL, testing::Fake};
    use std::sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    async fn worked(fake: &Fake, number: u64) -> Ticket {
        fake.drive(fake.claim(number).await).await
    }

    fn has_branch(fake: &Fake, pattern: &str) -> bool {
        let out = std::process::Command::new("git")
            .args(["branch", "--list", pattern])
            .current_dir(fake.svc.workspace.mirror("me/app"))
            .output()
            .unwrap();
        !String::from_utf8_lossy(&out.stdout).trim().is_empty()
    }

    #[tokio::test]
    async fn deletes_only_what_no_unfinished_ticket_uses() {
        let fake = Fake::new("").await;
        let kept = worked(&fake, 1).await.worktree.unwrap();
        let mut cancelled = worked(&fake, 2).await;
        let gone = cancelled.worktree.clone().unwrap();
        std::fs::create_dir_all(gone.join("target/debug")).unwrap();
        std::fs::write(gone.join("target/debug/big"), vec![0u8; 4096]).unwrap();
        cancelled.state = State::Cancelled;
        fake.svc.store.save(&mut cancelled).unwrap();
        // A worktree whose ticket was deleted from the database.
        let stray = fake.svc.workspace.path_of("me/app", "amaru/9-stray");
        std::fs::create_dir_all(&stray).unwrap();

        let dry = Sweep {
            dry_run: true,
            ..Sweep::default()
        };
        let listed = sweep(&fake.svc, &dry).await.unwrap();
        assert_eq!(listed.len(), 2);
        assert!(gone.exists() && stray.exists());
        assert!((listed.iter()).any(|r| r.path == gone && r.bytes.is_some_and(|b| b >= 4096)));

        let removed = sweep(&fake.svc, &Sweep::default()).await.unwrap();
        assert!(removed.iter().all(|r| r.error.is_none()));
        assert_eq!(removed.len(), 2);
        assert!(kept.exists() && !gone.exists() && !stray.exists());
        let again = sweep(&fake.svc, &Sweep::default()).await.unwrap();
        assert!(again.is_empty());
        assert!(has_branch(&fake, "amaru/2-*"));
    }

    #[tokio::test]
    async fn keeps_running_tickets_and_blocked_ones_unless_asked() {
        let fake = Fake::new("").await;
        let mut blocked = worked(&fake, 1).await;
        let mut stopping = worked(&fake, 2).await;
        blocked.state = State::Blocked;
        blocked.labels.push(BLOCKED_LABEL.into());
        fake.svc.store.save(&mut blocked).unwrap();
        // Cancelled while its job still runs.
        stopping.state = State::Cancelled;
        fake.svc.store.save(&mut stopping).unwrap();
        let running = Sweep {
            running: vec![stopping.id],
            ..Sweep::default()
        };
        assert!(sweep(&fake.svc, &running).await.unwrap().is_empty());

        let all = Sweep {
            running: vec![stopping.id],
            blocked: true,
            ..Sweep::default()
        };
        let removed = sweep(&fake.svc, &all).await.unwrap();
        assert_eq!(removed.len(), 1);
        assert!(!blocked.worktree.clone().unwrap().exists());
        let stored = fake.svc.store.get(blocked.id).unwrap().unwrap();
        assert_eq!(stored.worktree, None);
        assert_eq!(stored.state, State::Blocked);
    }

    /// A project that frees its build output with `run`, and `after` idle.
    async fn cleaning(run: &str, after: &str) -> Fake {
        let extra = format!("workspace:\n  clean: {{run: \"{run}\", after: {after}}}\n");
        Fake::with_project("", &extra).await
    }

    /// A ticket waiting for review, whose worktree has 8 KB of build output.
    async fn reviewed(fake: &Fake, number: u64) -> (Ticket, PathBuf) {
        let ticket = worked(fake, number).await;
        assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
        let path = ticket.worktree.clone().unwrap();
        std::fs::create_dir_all(path.join("target/debug")).unwrap();
        std::fs::write(path.join("target/debug/big"), vec![0u8; 8192]).unwrap();
        (ticket, path)
    }

    fn head(path: &Path) -> String {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(path)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    const NOW: Free = Free {
        running: Vec::new(),
        dry_run: false,
        idle: Idle::Ignore,
        only: None,
    };

    /// How many worktrees a pass frees.
    async fn count(fake: &Fake, options: &Free) -> usize {
        free_build(&fake.svc, options).await.unwrap().len()
    }

    fn events_of(fake: &Fake, ticket: i64, kind: &str) -> usize {
        let events = fake.svc.store.events(ticket, 0).unwrap();
        events.iter().filter(|e| e.kind == kind).count()
    }

    #[tokio::test]
    async fn frees_build_output_of_reviewed_worktrees_only() {
        let fake = cleaning("rm -rf target", "0s").await;
        let (reviewed, path) = reviewed(&fake, 1).await;
        std::fs::write(path.join("notes.txt"), "not committed").unwrap();
        let before = head(&path);
        let (mut busy, busy_path) = self::reviewed(&fake, 2).await;
        busy.state = State::Implementing;
        fake.svc.store.save(&mut busy).unwrap();

        let freed = free_build(&fake.svc, &NOW).await.unwrap();
        assert_eq!(freed.len(), 1, "{freed:?}");
        assert_eq!(
            (freed[0].ticket, freed[0].error.as_deref()),
            (reviewed.id, None)
        );
        assert!(freed[0].bytes.is_some_and(|b| b >= 8192), "{freed:?}");
        assert!(!path.join("target").exists());
        let notes = std::fs::read_to_string(path.join("notes.txt")).unwrap();
        assert_eq!(notes, "not committed");
        assert_eq!(head(&path), before);
        assert!(busy_path.join("target/debug/big").exists());
        assert_eq!(events_of(&fake, reviewed.id, BUILD_CLEANED), 1);
        assert!(lock(&fake.svc.cleaning).is_empty());
        // The deletions leave both worktrees: their tickets are unfinished.
        assert!(
            sweep(&fake.svc, &Sweep::default())
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn survey_reports_what_can_be_freed() {
        let fake = cleaning("rm -rf target", "0s").await;
        let (_, path) = reviewed(&fake, 1).await;
        let (mut busy, busy_path) = reviewed(&fake, 2).await;
        busy.state = State::Implementing;
        fake.svc.store.save(&mut busy).unwrap();
        let build = |all: &[Worktree], p: &Path| {
            let found = all.iter().find(|w| w.path == p).unwrap();
            found.build.clone().unwrap()
        };
        let all = survey(&fake.svc).await.unwrap();
        assert!(build(&all, &path).cleanable && build(&all, &path).cleaned_at.is_none());
        assert!(!build(&all, &busy_path).cleanable);

        free_build(&fake.svc, &NOW).await.unwrap();
        let all = survey(&fake.svc).await.unwrap();
        assert!(!build(&all, &path).cleanable && build(&all, &path).cleaned_at.is_some());
        assert!(build(&all, &path).freed && !build(&all, &busy_path).freed);
        assert!(build(&all, &busy_path).cleaned_at.is_none());
    }

    #[tokio::test]
    async fn skips_running_and_cleaning_tickets() {
        let fake = cleaning("rm -rf target", "0s").await;
        let (first, first_path) = reviewed(&fake, 1).await;
        let (second, second_path) = reviewed(&fake, 2).await;
        lock(&fake.svc.cleaning).insert(second.id);
        let options = Free {
            running: vec![first.id],
            ..NOW
        };
        assert!(free_build(&fake.svc, &options).await.unwrap().is_empty());
        assert!(first_path.join("target").exists() && second_path.join("target").exists());
        let all = survey(&fake.svc).await.unwrap();
        let second_build = all.iter().find(|w| w.path == second_path).unwrap();
        assert!(!second_build.build.clone().unwrap().cleanable);
        // The other side's claim still holds once this pass is done.
        assert!(lock(&fake.svc.cleaning).contains(&second.id));
    }

    #[tokio::test]
    async fn failed_clean_is_reported_and_the_rest_go_on() {
        let fake = cleaning(
            "test -e fail && echo cannot clean && exit 3; rm -rf target",
            "0s",
        )
        .await;
        let (failing, failing_path) = reviewed(&fake, 1).await;
        let (_, ok_path) = reviewed(&fake, 2).await;
        std::fs::write(failing_path.join("fail"), "").unwrap();

        let freed = free_build(&fake.svc, &NOW).await.unwrap();
        assert_eq!(freed.len(), 2, "{freed:?}");
        let failed = freed.iter().find(|f| f.ticket == failing.id).unwrap();
        let error = failed.error.clone().unwrap();
        assert!(
            error.contains("Code(3)") && error.contains("cannot clean"),
            "{error}"
        );
        assert!(!ok_path.join("target").exists());
        assert!(failing_path.join("target").exists());
        assert!(!failing_path.join(MARKER).exists());
        assert_eq!(events_of(&fake, failing.id, BUILD_CLEAN_FAILED), 1);

        // Only the failed one is tried again.
        let again = free_build(&fake.svc, &NOW).await.unwrap();
        assert_eq!(again.len(), 1, "{again:?}");
        assert_eq!(again[0].ticket, failing.id);
        assert!(again[0].error.is_some());
    }

    #[tokio::test]
    async fn second_run_is_a_no_op_until_new_activity() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("runs");
        let run = format!("echo run >> {}; rm -rf target", log.display());
        let fake = cleaning(&run, "0s").await;
        let (ticket, path) = reviewed(&fake, 1).await;
        let runs = || std::fs::read_to_string(&log).unwrap().lines().count();
        let daemon = Free::default();
        assert_eq!(count(&fake, &daemon).await, 1);
        assert_eq!(count(&fake, &daemon).await + count(&fake, &NOW).await, 0);
        assert_eq!(runs(), 1);

        // A review round builds again.
        fake.svc
            .store
            .event(ticket.id, "REVIEW_RECEIVED", &serde_json::json!({}))
            .unwrap();
        std::fs::create_dir_all(path.join("target")).unwrap();
        let all = survey(&fake.svc).await.unwrap();
        let build = all[0].build.clone().unwrap();
        // Freed once, but built since: no longer shown as freed.
        assert!(build.cleanable && !build.freed && build.cleaned_at.is_some());
        assert_eq!(count(&fake, &daemon).await, 1);
        assert_eq!(runs(), 2);
    }

    #[tokio::test]
    async fn respects_idle_delay() {
        let fake = cleaning("rm -rf target", "1h").await;
        let (_, path) = reviewed(&fake, 1).await;
        // The ticket was just worked on: the daemon waits an hour.
        assert!(
            free_build(&fake.svc, &Free::default())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(path.join("target").exists());
        // A person asking does not.
        assert_eq!(free_build(&fake.svc, &NOW).await.unwrap().len(), 1);
        assert!(!path.join("target").exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_worktree_removed_during_the_clean_is_not_recreated() {
        let fake = cleaning("sleep 1; rm -rf target", "0s").await;
        let (mut ticket, path) = reviewed(&fake, 1).await;
        let svc = Arc::clone(&fake.svc);
        let pass = tokio::spawn(async move { free_build(&svc, &NOW).await.unwrap() });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        // The pull request merges while the command runs: the ticket is done
        // and its worktree removed, as `review::release` does.
        ticket.state = State::Done;
        fake.svc.store.save(&mut ticket).unwrap();
        fake.svc.workspace.remove("me/app", &path).await.unwrap();

        let freed = pass.await.unwrap();
        assert!(freed.is_empty(), "{freed:?}");
        assert!(!path.exists(), "the worktree directory came back");
        assert_eq!(events_of(&fake, ticket.id, BUILD_CLEANED), 0);
        assert!(lock(&fake.svc.cleaning).is_empty());
    }

    #[tokio::test]
    async fn a_worktree_the_command_removes_gets_no_marker() {
        let fake = cleaning("rm -rf \\\"$(pwd)\\\"", "0s").await;
        let (ticket, path) = reviewed(&fake, 1).await;
        assert!(free_build(&fake.svc, &NOW).await.unwrap().is_empty());
        assert!(!path.exists(), "the worktree directory came back");
        assert_eq!(events_of(&fake, ticket.id, BUILD_CLEANED), 0);
    }

    #[tokio::test]
    async fn backs_off_when_the_ticket_moved_before_the_claim() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("runs");
        let fake = cleaning(&format!("echo run >> {}", log.display()), "0s").await;
        let (seen, path) = reviewed(&fake, 1).await;
        // A review came in after the pass chose the worktree.
        let mut moved = fake.svc.store.get(seen.id).unwrap().unwrap();
        moved.state = State::AddressingReview;
        fake.svc.store.save(&mut moved).unwrap();
        let clean = fake.svc.settings.project("me/app").unwrap();
        let clean = clean.workspace.clean.clone().unwrap();
        let done = free_one(&fake.svc, &seen, &path, &clean, false).await;
        assert_eq!(done.unwrap(), None);
        assert!(!log.exists(), "the command ran");
        assert!(path.join("target/debug/big").exists() && !path.join(MARKER).exists());
    }

    /// A ticket of earlier rounds whose worktree has 8 KB of build output, in
    /// `state`, and whose job asks for a worker slot. The fake's queue has no
    /// slot until it is resized: the job waits. Dropping the request takes
    /// the job out of the queue.
    async fn queued(
        fake: &Fake,
        number: u64,
        state: State,
    ) -> (Ticket, PathBuf, Box<dyn std::any::Any>) {
        let (mut ticket, path) = reviewed(fake, number).await;
        ticket.state = state;
        fake.svc.store.save(&mut ticket).unwrap();
        let request = fake.svc.slots.request(ticket.id, state);
        (ticket, path, request)
    }

    fn build_at(all: &[Worktree], path: &Path) -> Build {
        let found = all.iter().find(|w| w.path == path).unwrap();
        found.build.clone().unwrap()
    }

    #[tokio::test]
    async fn frees_tickets_waiting_for_a_slot() {
        let fake = cleaning("rm -rf target", "0s").await;
        let (checking, checking_path, _one) = queued(&fake, 1, State::Checking).await;
        let (addressing, addressing_path, _two) = queued(&fake, 2, State::AddressingReview).await;
        let all = survey(&fake.svc).await.unwrap();
        assert!(build_at(&all, &checking_path).cleanable);
        // Their jobs are dispatched: the daemon counts them as running.
        let daemon = Free {
            running: vec![checking.id, addressing.id],
            ..Free::default()
        };
        let freed = free_build(&fake.svc, &daemon).await.unwrap();
        assert_eq!(freed.len(), 2, "{freed:?}");
        assert!(freed.iter().all(|f| f.error.is_none()), "{freed:?}");
        assert!(!checking_path.join("target").exists());
        assert!(!addressing_path.join("target").exists());
        assert_eq!(events_of(&fake, checking.id, BUILD_CLEANED), 1);
        assert_eq!(events_of(&fake, addressing.id, BUILD_CLEANED), 1);
        let all = survey(&fake.svc).await.unwrap();
        let build = build_at(&all, &checking_path);
        assert!(build.freed && !build.cleanable, "{build:?}");
    }

    #[tokio::test]
    async fn the_daemon_frees_a_ticket_waiting_for_a_slot_only_once_idle() {
        let fake = cleaning("rm -rf target", "1h").await;
        let (ticket, path, _request) = queued(&fake, 1, State::Checking).await;
        let daemon = Free {
            running: vec![ticket.id],
            ..Free::default()
        };
        assert_eq!(count(&fake, &daemon).await, 0);
        assert!(path.join("target").exists());
        // A person asking does not wait.
        assert_eq!(count(&fake, &NOW).await, 1);
        assert!(!path.join("target").exists());
    }

    #[tokio::test]
    async fn leaves_a_ticket_alone_whose_job_runs_in_the_same_state() {
        let fake = cleaning("rm -rf target", "0s").await;
        fake.svc.slots.set(1, false);
        let (ticket, path, _slot) = queued(&fake, 1, State::Checking).await;
        assert!(fake.svc.slots.holds(ticket.id));
        // A request, as the web page sends it, knows no running jobs.
        assert_eq!(count(&fake, &NOW).await, 0);
        let daemon = Free {
            running: vec![ticket.id],
            ..Free::default()
        };
        assert_eq!(count(&fake, &daemon).await, 0);
        assert!(path.join("target/debug/big").exists());
        let all = survey(&fake.svc).await.unwrap();
        assert!(!build_at(&all, &path).cleanable);
    }

    #[tokio::test]
    async fn leaves_tickets_in_a_slot_state_alone_without_the_daemons_queue() {
        // As `amaru clean --build`, whose queue is its own and empty.
        let fake = cleaning("rm -rf target", "0s").await;
        let (mut ticket, path) = reviewed(&fake, 1).await;
        ticket.state = State::Checking;
        fake.svc.store.save(&mut ticket).unwrap();
        assert_eq!(count(&fake, &NOW).await, 0);
        assert!(path.join("target/debug/big").exists());
        let all = survey(&fake.svc).await.unwrap();
        assert!(!build_at(&all, &path).cleanable);
    }

    #[tokio::test]
    async fn a_wait_for_a_slot_after_a_clean_is_no_activity() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("runs");
        let run = format!("echo run >> {}; rm -rf target", log.display());
        let fake = cleaning(&run, "0s").await;
        let (ticket, path, _request) = queued(&fake, 1, State::Checking).await;
        let daemon = Free {
            running: vec![ticket.id],
            ..Free::default()
        };
        assert_eq!(count(&fake, &daemon).await, 1);
        let payload = serde_json::json!({ "state": State::Checking, "position": 1 });
        fake.svc
            .store
            .event(ticket.id, WAITING_FOR_SLOT, &payload)
            .unwrap();
        assert_eq!(count(&fake, &daemon).await, 0);
        let runs = std::fs::read_to_string(&log).unwrap().lines().count();
        assert_eq!(runs, 1);
        let all = survey(&fake.svc).await.unwrap();
        let build = build_at(&all, &path);
        assert!(build.freed && !build.cleanable, "{build:?}");
    }

    #[tokio::test]
    async fn a_wait_for_a_slot_does_not_restart_the_idle_delay() {
        let fake = cleaning("rm -rf target", "1s").await;
        let (ticket, path, _request) = queued(&fake, 1, State::Checking).await;
        tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
        let payload = serde_json::json!({ "state": State::Checking, "position": 1 });
        fake.svc
            .store
            .event(ticket.id, WAITING_FOR_SLOT, &payload)
            .unwrap();
        assert_eq!(count(&fake, &Free::default()).await, 1);
        assert!(!path.join("target").exists());
    }

    #[tokio::test]
    async fn refuses_a_queued_ticket_that_got_its_slot_before_the_claim() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("runs");
        let fake = cleaning(&format!("echo run >> {}", log.display()), "0s").await;
        let (seen, path, _request) = queued(&fake, 1, State::Checking).await;
        // The pass chose the worktree; then a slot frees and the job gets it.
        fake.svc.slots.set(1, false);
        assert!(fake.svc.slots.holds(seen.id));
        let clean = fake.svc.settings.project("me/app").unwrap();
        let clean = clean.workspace.clean.clone().unwrap();
        let done = free_one(&fake.svc, &seen, &path, &clean, false).await;
        assert_eq!(done.unwrap(), None);
        assert!(!log.exists(), "the command ran");
        assert!(path.join("target/debug/big").exists() && !path.join(MARKER).exists());
    }

    #[tokio::test]
    async fn becomes_due_once_idle_for_long_enough() {
        let fake = cleaning("rm -rf target", "1s").await;
        let (_, path) = reviewed(&fake, 1).await;
        let daemon = Free::default();
        assert_eq!(count(&fake, &daemon).await, 0);
        tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
        assert_eq!(count(&fake, &daemon).await, 1);
        assert!(!path.join("target").exists());
    }

    #[tokio::test]
    async fn blocked_within_retention_is_cleaned() {
        let fake = cleaning("rm -rf target", "0s").await;
        let (mut blocked, path) = reviewed(&fake, 1).await;
        blocked.state = State::Blocked;
        blocked.labels.push(BLOCKED_LABEL.into());
        fake.svc.store.save(&mut blocked).unwrap();
        let freed = free_build(&fake.svc, &Free::default()).await.unwrap();
        assert_eq!(freed.len(), 1);
        assert!(path.exists() && !path.join("target").exists());
    }

    #[tokio::test]
    async fn dry_run_runs_nothing() {
        let fake = cleaning("rm -rf target", "0s").await;
        let (_, path) = reviewed(&fake, 1).await;
        let dry = Free {
            dry_run: true,
            ..NOW
        };
        let listed = free_build(&fake.svc, &dry).await.unwrap();
        assert_eq!(listed.len(), 1);
        // The whole worktree: an upper bound.
        assert!(listed[0].bytes.is_some_and(|b| b >= 8192) && listed[0].error.is_none());
        assert!(path.join("target/debug/big").exists() && !path.join(MARKER).exists());
        assert!(lock(&fake.svc.cleaning).is_empty());
    }

    /// Freeing build output reloads the Disk page's sizes; a dry run, which
    /// frees nothing, does not.
    #[tokio::test]
    async fn freeing_build_output_publishes_a_worktrees_notice() {
        let fake = cleaning("rm -rf target", "0s").await;
        let (_, path) = reviewed(&fake, 1).await;
        let mut reader = fake.svc.store.changes().read(None);
        let dry = Free {
            dry_run: true,
            ..NOW
        };
        assert_eq!(count(&fake, &dry).await, 1);
        let notices = crate::testing::told(&mut reader).await;
        assert!(!notices.contains(&Notice::Worktrees), "{notices:?}");

        assert_eq!(count(&fake, &NOW).await, 1);
        assert!(!path.join("target").exists());
        let notices = crate::testing::told(&mut reader).await;
        assert!(notices.contains(&Notice::Worktrees), "{notices:?}");
    }

    #[tokio::test]
    async fn without_a_clean_command_nothing_is_freed() {
        let fake = Fake::new("").await;
        let (_, path) = reviewed(&fake, 1).await;
        assert!(free_build(&fake.svc, &NOW).await.unwrap().is_empty());
        assert!(path.join("target").exists());
        let all = survey(&fake.svc).await.unwrap();
        assert_eq!(all[0].build, None);
    }

    #[test]
    fn prints_sizes_that_may_be_unknown() {
        assert_eq!(human_opt(None), "size unknown");
        assert_eq!(human_opt(Some(512)), "512 B");
    }

    #[test]
    fn reads_du() {
        assert_eq!(parse_du("12\t.\n"), Some(12 * 1024));
        assert_eq!(parse_du(""), None);
        assert_eq!(parse_du("du: cannot read\n"), None);
    }
    #[test]
    fn du_tolerates_entries_that_vanish_during_its_walk() {
        assert_eq!(du_size(true, "8\t.\n", "").unwrap(), 8192);
        // GNU and BSD wording for a file a build deleted under du.
        let gnu = "du: cannot access './target/x.o': No such file or directory\n";
        let bsd = "du: ./target/x.o: No such file or directory\n";
        assert_eq!(du_size(false, "8\t.\n", gnu).unwrap(), 8192);
        assert_eq!(du_size(false, "8\t.\n", bsd).unwrap(), 8192);
        // A directory it cannot read gives no size, even beside a vanished file.
        let denied = format!("{gnu}du: cannot read directory './locked': Permission denied\n");
        assert!(du_size(false, "8\t.\n", &denied).is_err());
        assert!(du_size(false, "8\t.\n", "").is_err());
        assert!(du_size(true, "", "").is_err());
    }

    #[test]
    fn totals_count_only_known_sizes() {
        let removed = |bytes| Removed {
            repo: "me/app".into(),
            path: PathBuf::from("/w"),
            bytes,
            error: None,
        };
        let all = [removed(Some(1024)), removed(None), removed(Some(512))];
        assert_eq!(known_total(&all), (1536, 1));
        assert_eq!(human_total(&all), "1.5 KB, 1 of unknown size");
        assert_eq!(human_total(&all[..1]), "1.0 KB");
    }

    /// Walks that block until the gate opens, counting how many run at once.
    struct Walks {
        gate: Arc<(Mutex<bool>, Condvar)>,
        running: Arc<AtomicUsize>,
        most: Arc<AtomicUsize>,
    }

    impl Walks {
        fn start(&self, limit: &'static tokio::sync::Semaphore) -> tokio::task::JoinHandle<()> {
            let (gate, running, most) = (
                Arc::clone(&self.gate),
                Arc::clone(&self.running),
                Arc::clone(&self.most),
            );
            tokio::spawn(async move {
                walk(limit, move || {
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    let (open, opened) = &*gate;
                    let mut open = open.lock().unwrap();
                    while !*open {
                        open = opened.wait(open).unwrap();
                    }
                    running.fetch_sub(1, Ordering::SeqCst);
                })
                .await
                .unwrap();
            })
        }

        async fn until_running(&self, n: usize) {
            for _ in 0..500 {
                if self.running.load(Ordering::SeqCst) == n {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert_eq!(self.running.load(Ordering::SeqCst), n, "walks running");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn walks_stay_bounded_after_their_requests_are_dropped() {
        static LIMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let walks = Walks {
            gate: Arc::new((Mutex::new(false), Condvar::new())),
            running: Arc::new(AtomicUsize::new(0)),
            most: Arc::new(AtomicUsize::new(0)),
        };
        // Two requests start walking, then their clients go away.
        let first: Vec<_> = (0..2).map(|_| walks.start(&LIMIT)).collect();
        walks.until_running(2).await;
        for request in &first {
            request.abort();
        }
        // The next page load asks again: its walks wait for the first ones.
        let second: Vec<_> = (0..3).map(|_| walks.start(&LIMIT)).collect();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let most = walks.most.load(Ordering::SeqCst);
        // Open the gate before asserting, so a failure does not leave the
        // walks blocked and the runtime waiting for them on shutdown.
        let (open, opened) = &*walks.gate;
        *open.lock().unwrap() = true;
        opened.notify_all();
        assert_eq!(most, 2, "walks ran at once beyond the limit");
        for request in second {
            request.await.unwrap();
        }
        walks.until_running(0).await;
        assert_eq!(walks.most.load(Ordering::SeqCst), 2);
    }
}
