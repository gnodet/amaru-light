//! Freeing disk: deleting the worktrees no unfinished ticket uses, with the
//! build output in them. The daemon does it on every poll; `amaru clean`
//! does it by hand.

use crate::{
    db::Conflict,
    lifecycle::Services,
    ticket::{State, Ticket},
    worktree::{disk_usage, measure_usage},
};
use anyhow::Result;
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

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
    pub bytes: u64,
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

/// Bytes a worktree that `sweep` deletes takes. A remote site reports 0: the
/// daemon cannot walk the files of another machine, and does not ask it to.
async fn swept_bytes(svc: &Services, path: &Path) -> Result<u64> {
    if svc.workspace.site().host().is_some() {
        return Ok(0);
    }
    let measured = path.to_path_buf();
    Ok(tokio::task::spawn_blocking(move || disk_usage(&measured)).await?)
}

/// The worktree paths to keep. With `options.blocked`, blocked tickets give
/// theirs up, and forget them.
fn in_use(svc: &Services, options: &Sweep) -> Result<HashSet<String>> {
    let mut keep = HashSet::new();
    for ticket in svc.store.unfinished()? {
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
        if let Some(ticket) = svc.store.get(*id)? {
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
}

/// The ticket of each worktree path: an unfinished one when there is one,
/// else the newest, so a reused branch names its latest ticket.
fn owners(svc: &Services) -> Result<HashMap<String, Ticket>> {
    let mut owners = HashMap::new();
    for ticket in svc.store.unfinished()? {
        for path in paths(svc, &ticket) {
            owners.insert(path, ticket.clone());
        }
    }
    for ticket in svc.store.recent(i64::MAX)? {
        for path in paths(svc, &ticket) {
            owners.entry(path).or_insert_with(|| ticket.clone());
        }
    }
    Ok(owners)
}

/// Every worktree on disk with its ticket, and whether a cleanup would
/// delete it. Quick: it reads directories and the store, not the files in
/// the worktrees; [`measure`] sizes them one by one.
pub async fn survey(svc: &Services) -> Result<Vec<Worktree>> {
    let found = svc.workspace.worktrees().await?;
    let owners = owners(svc)?;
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
        });
    }
    Ok(all)
}

/// Walks over worktree files at once for [`measure`]: more only make the
/// disk seek. `sweep` measures what it deletes outside this limit, so that
/// a cleanup never waits behind the Disk page.
static MEASURING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// The size in bytes of one worktree on disk; `None` when `path` is not one
/// of the worktrees [`survey`] lists, or is gone by the time its walk starts
/// (a cleanup deleted it), and on a remote host's site, whose files the
/// daemon cannot walk. A file that cannot be read fails the measure
/// rather than giving a partial size. It walks over every file, so it is
/// slow on large build trees: call it when asked, not on every poll.
pub async fn measure(svc: &Services, path: &Path) -> Result<Option<u64>> {
    if svc.workspace.site().host().is_some() {
        return Ok(None);
    }
    let known = svc
        .workspace
        .worktrees()
        .await?
        .into_iter()
        .any(|(_, p)| p == path);
    if !known {
        return Ok(None);
    }
    let measured = path.to_path_buf();
    match walk(&MEASURING, move || measure_usage(&measured)).await? {
        Ok(bytes) => Ok(Some(bytes)),
        // Only the root reports `NotFound`: the worktree is gone.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::Error::new(e).context(format!("measuring {}", path.display()))),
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
/// worktrees, as `df` reports them; `None` when `df` cannot tell.
pub async fn disk(svc: &Services) -> Option<(u64, u64)> {
    let mut dir = svc.workspace.root().to_path_buf();
    while !dir.is_dir() {
        dir = dir.parent()?.to_path_buf();
    }
    let timeout = std::time::Duration::from_secs(10);
    // Run in the directory itself: a relative state_dir is relative to the
    // daemon, not to `dir`.
    let out = crate::process::capture("df", &["-Pk", "."], &dir, timeout)
        .await
        .ok()?;
    // Filesystem 1024-blocks Used Available Capacity Mounted-on
    let fields: Vec<&str> = out.lines().nth(1)?.split_whitespace().collect();
    let size: u64 = fields.get(1)?.parse().ok()?;
    let free: u64 = fields.get(3)?.parse().ok()?;
    Some((size * 1024, free * 1024))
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
        assert!(listed.iter().any(|r| r.path == gone && r.bytes >= 4096));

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
