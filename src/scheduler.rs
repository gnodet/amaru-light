//! The daemon loop: claim work, keep tickets moving, watch pull requests.

pub mod cache;

use crate::{db::now, forge::Issue, lifecycle::Services, live::Live, signal::SignalEvent};
use anyhow::Result;
use cache::RepoCache;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, broadcast, watch};

/// How long a ticket rests after each error in a row before it is tried
/// again: an API outage, a rate limit or a dropped connection usually passes
/// within the hour. One more error after the last pause blocks the ticket.
const RETRY_PAUSES: [Duration; 4] = [
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
    Duration::from_secs(60 * 60),
];

/// The errors in a row of one ticket, and when it may run again.
#[derive(Clone, Copy, Debug, Default)]
struct Errors {
    count: u32,
    retry_at: Option<Instant>,
}

/// Where new work comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intake {
    /// Issues matching each project's label and assignee selectors.
    Autonomous,
    /// Every open issue of one milestone, until none is left to start.
    Milestone { repo: String, milestone: String },
    /// Only tickets claimed by hand.
    Manual,
}

pub fn log(message: &str) {
    eprintln!("{} {message}", now());
}

/// Keeps tickets moving with at most `max_parallel` running at once.
pub struct Scheduler {
    live: Arc<Live>,
    slots: Arc<Semaphore>,
    /// How many slots there are: `max_parallel` as of the last round.
    capacity: AtomicUsize,
    running: Arc<Mutex<HashMap<i64, watch::Sender<bool>>>>,
    errors: Arc<Mutex<HashMap<i64, Errors>>>,
    /// The pauses between retries; tests shorten them.
    retry_pauses: Vec<Duration>,
    intake: Intake,
    wake_ids: Mutex<Vec<i64>>,
    /// In-memory cache of open PRs and issues, shared with the web API.
    cache: RepoCache,
    /// Broadcast channel for signals detected between poll cycles.
    signal_tx: broadcast::Sender<SignalEvent>,
}

impl std::fmt::Debug for Scheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scheduler")
            .field("intake", &self.intake)
            .finish_non_exhaustive()
    }
}

fn has_label(issue: &Issue, label: &str) -> bool {
    issue.labels.iter().any(|l| l.eq_ignore_ascii_case(label))
}

/// Sort key: priority label first, then milestone due date, then age.
fn rank(issue: &Issue, priority: &[String]) -> (usize, String, String) {
    let level = priority
        .iter()
        .position(|p| has_label(issue, p))
        .unwrap_or(priority.len());
    let due = issue.milestone_due.clone().unwrap_or_else(|| "~".into());
    (level, due, issue.created_at.clone())
}

fn lock<T>(mutex: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>> {
    mutex
        .lock()
        .map_err(|_| anyhow::anyhow!("scheduler lock poisoned"))
}

impl Scheduler {
    /// A scheduler for services that do not change.
    pub fn new(svc: Arc<Services>, intake: Intake) -> Self {
        Self::live(Live::new(Arc::unwrap_or_clone(svc)), intake)
    }

    /// A scheduler that follows the settings as they change.
    pub fn live(live: Arc<Live>, intake: Intake) -> Self {
        let slots = live.current().settings.daemon.max_parallel;
        let (signal_tx, _) = broadcast::channel(256);
        Self {
            live,
            slots: Arc::new(Semaphore::new(slots)),
            capacity: AtomicUsize::new(slots),
            running: Arc::default(),
            errors: Arc::default(),
            retry_pauses: RETRY_PAUSES.to_vec(),
            intake,
            wake_ids: Mutex::default(),
            cache: RepoCache::new(),
            signal_tx,
        }
    }

    /// The in-memory cache of open PRs and issues.
    pub const fn cache(&self) -> &RepoCache {
        &self.cache
    }

    /// Subscribe to signals emitted after each poll cycle.
    pub fn subscribe(&self) -> broadcast::Receiver<SignalEvent> {
        self.signal_tx.subscribe()
    }

    /// The services as they are now.
    fn svc(&self) -> Arc<Services> {
        self.live.current()
    }

    /// Follow a changed `max_parallel`: add slots, or take free ones away.
    /// Busy slots are taken away as they come free, at later rounds.
    fn resize(&self) {
        let want = self.svc().settings.daemon.max_parallel;
        let have = self.capacity.load(Ordering::SeqCst);
        if want > have {
            self.slots.add_permits(want - have);
            self.capacity.store(want, Ordering::SeqCst);
        } else if want < have {
            let taken = self.slots.forget_permits(have - want);
            self.capacity.fetch_sub(taken, Ordering::SeqCst);
        }
    }

    /// Signal the main loop to run `maintain()` for one ticket now.
    pub(super) fn queue_wake(&self, id: i64) {
        if let Ok(mut ids) = lock(&self.wake_ids) {
            ids.push(id);
        }
        self.svc().wake.notify_one();
    }

    /// Poll until `stop` is set, or until a milestone drain has nothing left.
    pub async fn run(self: Arc<Self>, mut stop: watch::Receiver<bool>) -> Result<()> {
        loop {
            let interval = self.svc().settings.daemon.poll_interval.0;
            if let Err(e) = self.tick().await {
                log(&format!("poll failed: {e:#}"));
            }
            if self.intake != Intake::Autonomous && self.drained()? {
                log("done: every ticket has a pull request or needs a human");
                return Ok(());
            }
            let wake = Arc::clone(&self.svc().wake);
            let sleep = tokio::time::sleep(interval);
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    () = &mut sleep => break,
                    _ = stop.wait_for(|s| *s) => return Ok(()),
                    _ = wake.notified() => {
                        self.maintain_woken().await;
                    }
                }
            }
        }
    }

    /// Process tickets that asked for immediate maintenance.
    async fn maintain_woken(self: &Arc<Self>) {
        let ids = lock(&self.wake_ids)
            .map(|mut ids| std::mem::take(&mut *ids))
            .unwrap_or_default();
        for id in ids {
            if let Ok(Some(ticket)) = self.svc().store.get(id)
                && let Err(e) = Box::pin(self.maintain(ticket)).await
            {
                log(&format!("ticket update failed: {e:#}"));
            }
        }
        if let Err(e) = self.dispatch() {
            log(&format!("dispatch after wake failed: {e:#}"));
        }
    }

    /// One round: check that the agents are signed in, claim new work,
    /// update tickets, start what can run, and delete the worktrees of
    /// tickets that are finished.
    pub async fn tick(self: &Arc<Self>) -> Result<()> {
        self.resize();
        let result = self.poll().await;
        // Even when GitHub cannot be reached, the disk is freed.
        if let Err(e) = self.sweep().await {
            log(&format!("worktree cleanup failed: {e:#}"));
        }
        result
    }

    async fn poll(self: &Arc<Self>) -> Result<()> {
        self.check_agents().await;
        self.claim_new().await?;
        if let Err(e) = self.poll_prs().await {
            log(&format!("PR polling failed: {e:#}"));
        }
        for ticket in self.svc().store.unfinished()? {
            if let Err(e) = Box::pin(self.maintain(ticket)).await {
                log(&format!("ticket update failed: {e:#}"));
            }
        }
        self.dispatch()
    }

    /// Delete the worktrees no unfinished ticket uses, build output and all.
    /// The first poll after a start also catches what older versions left.
    async fn sweep(&self) -> Result<()> {
        let running = lock(&self.running)?.keys().copied().collect();
        let options = crate::cleanup::Sweep {
            running,
            ..Default::default()
        };
        for gone in crate::cleanup::sweep(&self.svc(), &options).await? {
            let path = gone.path.display();
            match gone.error {
                Some(e) => log(&format!("cannot remove the worktree {path}: {e}")),
                None => log(&format!(
                    "removed the worktree {path} ({})",
                    crate::cleanup::human(gone.bytes)
                )),
            }
        }
        Ok(())
    }

    fn is_running(&self, id: i64) -> Result<bool> {
        Ok(lock(&self.running)?.contains_key(&id))
    }

    fn drained(&self) -> Result<bool> {
        // Work cannot start while an agent is signed out: wait for it.
        if !self
            .svc()
            .settings
            .projects
            .iter()
            .all(|p| self.can_work(p))
        {
            return Ok(false);
        }
        let svc = self.svc();
        let busy = svc.store.unfinished()?.iter().any(|t| t.state.needs_slot());
        Ok(!busy && lock(&self.running)?.is_empty())
    }

    /// Clear the error backoff for a ticket so `dispatch()` picks it up
    /// immediately on the next poll.
    pub fn clear_errors(&self, id: i64) -> Result<()> {
        lock(&self.errors)?.remove(&id);
        Ok(())
    }

    /// Pick up retry requests from the actions layer and clear the
    /// corresponding error backoff entries.
    fn drain_retries(&self) {
        let ids: Vec<i64> = self
            .svc()
            .retries
            .lock()
            .ok()
            .map(|mut set| set.drain().collect())
            .unwrap_or_default();
        if !ids.is_empty()
            && let Ok(mut errors) = lock(&self.errors)
        {
            for id in ids {
                errors.remove(&id);
            }
        }
    }
}

mod dispatch;
mod intake;
mod maintain;
mod poll;
mod run;
mod sign_in;

#[cfg(test)]
mod tests;
