//! Freeing disk: deleting the worktrees no unfinished ticket uses, with the
//! build output in them. The daemon does it on every poll; `amaru clean`
//! does it by hand. On a remote host the sizes and the free space come
//! from `du` and `df` run there through `Op::Run`: the daemon cannot walk
//! another machine's files.

use crate::{
    db::Conflict,
    lifecycle::Services,
    site::{self, Site},
    ticket::{State, Ticket},
    worktree::{disk_usage, measure_usage},
};
use anyhow::{Context, Result};
use serde::Serialize;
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
fn key(path: &std::path::Path) -> String {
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
            true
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
    /// The host it is on; `None` for the daemon's machine.
    pub host: Option<String>,
}

/// The machine a ticket works on: its host when hosts are on, else the
/// daemon's machine.
fn machine_of<'a>(svc: &Services, ticket: &'a Ticket) -> Option<&'a str> {
    ticket.host().filter(|_| svc.hub.is_some())
}

/// The ticket of each worktree path: an unfinished one when there is one,
/// else the newest, so a reused branch names its latest ticket. Only the
/// tickets of the machine `svc` works on count, so that two machines with
/// the same root never take each other's tickets.
fn owners(svc: &Services) -> Result<HashMap<String, Ticket>> {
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

/// Every worktree on disk with its ticket, and whether a cleanup would
/// delete it, on the machine of `svc`'s workspace. Quick: it reads
/// directories and the store, not the files in the worktrees; [`measure`]
/// sizes them one by one.
pub async fn survey(svc: &Services) -> Result<Vec<Worktree>> {
    let found = svc.workspace.worktrees().await?;
    let owners = owners(svc)?;
    let host = svc.workspace.site().host().map(str::to_owned);
    let mut all = Vec::new();
    for (repo, path) in found {
        let owner = owners.get(&key(&path));
        let usage = match owner.map(|t| t.state) {
            Some(State::Blocked) => Usage::Blocked,
            Some(s) if !s.is_terminal() => Usage::Active,
            _ => Usage::Leftover,
        };
        all.push(Worktree {
            repo,
            path,
            ticket: owner.map(|t| t.id),
            reference: owner.map(Ticket::reference),
            state: owner.map(|t| t.state),
            usage,
            host: host.clone(),
        });
    }
    Ok(all)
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
/// worktrees, as `df` reports them; `None` when `df` cannot tell. On a
/// remote host `df` runs there, in the host's root.
pub async fn disk(svc: &Services) -> Option<(u64, u64)> {
    let site = svc.workspace.site();
    let dir = if site.host().is_some() {
        // An empty directory is the host's root.
        PathBuf::new()
    } else {
        let mut dir = svc.workspace.root().to_path_buf();
        while !dir.is_dir() {
            dir = dir.parent()?.to_path_buf();
        }
        dir
    };
    let timeout = Duration::from_secs(10);
    // Run in the directory itself: a relative state_dir is relative to the
    // daemon, not to `dir`.
    let out = site::capture(site, "df", &["-Pk", "."], &dir, timeout)
        .await
        .ok()?;
    parse_df(&out)
}

/// The size and free bytes in the output of `df -Pk`.
fn parse_df(out: &str) -> Option<(u64, u64)> {
    // Filesystem 1024-blocks Used Available Capacity Mounted-on
    let fields: Vec<&str> = out.lines().nth(1)?.split_whitespace().collect();
    let size: u64 = fields.get(1)?.parse().ok()?;
    let free: u64 = fields.get(3)?.parse().ok()?;
    Some((size.checked_mul(1024)?, free.checked_mul(1024)?))
}

/// A size that may be unknown, for the log and the command line.
pub fn human_opt(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "size unknown".to_owned(), human)
}

/// The bytes of the worktrees in `removed` whose size is known, and how
/// many have none.
pub fn known_total(removed: &[Removed]) -> (u64, usize) {
    let bytes = removed.iter().filter_map(|r| r.bytes).sum();
    let unknown = removed.iter().filter(|r| r.bytes.is_none()).count();
    (bytes, unknown)
}

/// [`known_total`] in words: "1.5 KB", or "1.5 KB, 2 of unknown size".
pub fn human_total(removed: &[Removed]) -> String {
    match known_total(removed) {
        (bytes, 0) => human(bytes),
        (bytes, unknown) => format!("{}, {unknown} of unknown size", human(bytes)),
    }
}

/// Bytes as a short human-readable size.
pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    #[allow(clippy::cast_precision_loss)]
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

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

    #[test]
    fn prints_sizes() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(1536), "1.5 KB");
        assert_eq!(human(3 * 1024 * 1024 * 1024), "3.0 GB");
        assert_eq!(human_opt(None), "size unknown");
        assert_eq!(human_opt(Some(512)), "512 B");
    }

    #[test]
    fn reads_du_and_df() {
        assert_eq!(parse_du("12\t.\n"), Some(12 * 1024));
        assert_eq!(parse_du(""), None);
        assert_eq!(parse_du("du: cannot read\n"), None);
        let df = "Filesystem 1024-blocks Used Available Capacity Mounted on\n\
                  /dev/disk1 1000 400 600 40% /\n";
        assert_eq!(parse_df(df), Some((1000 * 1024, 600 * 1024)));
        assert_eq!(parse_df("Filesystem\n"), None);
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
