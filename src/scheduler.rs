//! The daemon loop: claim work, keep tickets moving, watch pull requests.

use crate::{forge::Issue, lifecycle::Services, live::Live};
pub(crate) use amaru_support::lock;
pub use amaru_support::log;
use anyhow::{Result, bail};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

/// How long a ticket rests after each error in a row before it is tried
/// again: an API that answers with errors or a rate limit usually passes
/// within the hour. One more error after the last pause blocks the ticket.
const RETRY_PAUSES: [Duration; 4] = [
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
    Duration::from_secs(60 * 60),
];

/// How long a ticket rests after the first error in a row that came from no
/// connection. The rest doubles up to `OFFLINE_GROWTH` times as long and then
/// stays so: these errors never block the ticket, which goes on by itself once
/// the network is back.
const OFFLINE_PAUSE: Duration = Duration::from_secs(60);
const OFFLINE_GROWTH: u32 = 5;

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

/// The key a host's sign-in is recorded under: `<host>/<agent>`. Without a
/// host it is the agent's own name, the daemon's machine.
pub fn sign_in_key(host: Option<&str>, agent: &str) -> String {
    host.map_or_else(|| agent.to_owned(), |h| format!("{h}/{agent}"))
}

/// Refuse a command that runs the scheduler without the web page when hosts
/// are enabled: hosts connect through the web page, so none could.
pub fn refuse_without_web(settings: &crate::settings::Settings, intake: &Intake) -> Result<()> {
    let command = match intake {
        Intake::Manual => "claim --now",
        Intake::Milestone { .. } => "drain",
        Intake::Autonomous => "serve",
    };
    if settings.daemon.hosts.enabled {
        bail!(
            "amaru {command} needs the web page when hosts.enabled is set; \
             use amaru serve"
        );
    }
    Ok(())
}

/// Log the failure of a step whose loss the caller can go on without,
/// such as a note in the event log.
pub(crate) fn log_err<T>(result: Result<T>, what: &str) {
    if let Err(e) = result {
        log(&format!("{what}: {e:#}"));
    }
}

/// A ticket currently running on a worker slot.
struct RunSlot {
    stop: watch::Sender<bool>,
    /// When this run was dispatched, so `forward_stop` can tell guidance
    /// that caused the wake-up from guidance that arrived during the run.
    dispatched_at: String,
}

/// Keeps tickets moving with at most `max_parallel` running at once. At 0
/// the daemon's machine finishes the tickets tied to it, one at a time, and
/// takes no new one; while `paused`, no step that takes a worker starts on
/// any machine.
pub struct Scheduler {
    live: Arc<Live>,
    /// The worker slots, `max_parallel` and `paused` as of the last round or
    /// dispatch, served by step (see [`slots`]).
    slots: Arc<slots::Slots>,
    /// The jobs that wait for a host, with hosts enabled: they take no
    /// worker slot, and are served by step too (see [`host_queue`]).
    host_queue: Arc<host_queue::HostQueue>,
    running: Arc<Mutex<HashMap<i64, RunSlot>>>,
    /// `Services::errors`.
    errors: Arc<Mutex<HashMap<i64, Errors>>>,
    /// The pauses between retries; tests shorten them.
    retry_pauses: Vec<Duration>,
    /// The first pause without a connection; tests shorten it.
    offline_pause: Duration,
    intake: Intake,
    wake_ids: Mutex<Vec<i64>>,
    /// Held while the projects' access is checked, one round at a time.
    checking_access: Arc<tokio::sync::Mutex<()>>,
    /// The machines with a pass freeing build output running, `None` for the
    /// daemon's: a pass can take minutes, so it runs beside the loop, one at
    /// a time on each machine, and the machines never wait for one another.
    freeing: Arc<Mutex<HashSet<Option<String>>>>,
    /// The settings `resize` last followed: a reload makes new ones.
    followed: Mutex<Option<Arc<crate::settings::Settings>>>,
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

/// Holds a machine in `Scheduler::freeing` while its pass frees build
/// output; dropped when the pass ends, a panic included, so a failed pass
/// does not stop the next ones.
struct Freeing {
    passes: Arc<Mutex<HashSet<Option<String>>>>,
    host: Option<String>,
}

impl Freeing {
    /// `None` when the machine's pass runs already.
    fn claim(passes: &Arc<Mutex<HashSet<Option<String>>>>, host: Option<String>) -> Option<Self> {
        if !lock(passes).insert(host.clone()) {
            return None;
        }
        Some(Self {
            passes: Arc::clone(passes),
            host,
        })
    }
}

impl Drop for Freeing {
    fn drop(&mut self) {
        lock(&self.passes).remove(&self.host);
    }
}

/// One machine's pass of [`Scheduler::free_build`]: `host`, or the daemon's
/// machine for `None`, logged. A host that is offline or lost is logged as
/// skipped and left for a later round.
async fn free_on(svc: Arc<Services>, host: Option<String>, running: Vec<i64>) {
    let done = pass_on(svc, host.as_deref(), running).await;
    for line in pass_lines(host.as_deref(), &done) {
        log(&line);
    }
}

/// One machine's pass, run.
async fn pass_on(
    svc: Arc<Services>,
    host: Option<&str>,
    running: Vec<i64>,
) -> Result<Vec<crate::cleanup::Freed>> {
    let options = crate::cleanup::Free {
        running,
        ..Default::default()
    };
    let svc = match host {
        Some(host) => svc.on_host(host, crate::cleanup::CLEAN_WAIT)?,
        None => svc,
    };
    crate::cleanup::free_build(&svc, &options).await
}

/// What the log says of one machine's pass.
fn pass_lines(host: Option<&str>, done: &Result<Vec<crate::cleanup::Freed>>) -> Vec<String> {
    let on = machine(host);
    match done {
        Ok(all) => all.iter().map(freed_line).collect(),
        Err(e) if e.is::<crate::site::HostGone>() => {
            vec![format!(
                "freeing build output skipped {on}: offline ({e:#})"
            )]
        }
        Err(e) => vec![format!("freeing build output on {on} failed: {e:#}")],
    }
}

/// "this machine" or "host mac", for the log.
fn machine(host: Option<&str>) -> String {
    host.map_or_else(|| "this machine".to_owned(), |h| format!("host {h}"))
}

/// What the log says of one worktree a pass freed, or could not.
fn freed_line(freed: &crate::cleanup::Freed) -> String {
    let path = freed.path.display();
    let on = machine(freed.host.as_deref());
    match &freed.error {
        Some(e) => format!("cannot free the build output of {path} on {on}: {e}"),
        None => format!(
            "freed the build output of {path} on {on} ({})",
            crate::cleanup::human_opt(freed.bytes)
        ),
    }
}

impl Scheduler {
    /// A scheduler for services that do not change.
    pub fn new(svc: Arc<Services>, intake: Intake) -> Self {
        Self::live(Live::new(Arc::unwrap_or_clone(svc)), intake)
    }

    /// A scheduler that follows the settings as they change.
    pub fn live(live: Arc<Live>, intake: Intake) -> Self {
        let svc = live.current();
        let slots = Arc::clone(&svc.slots);
        let daemon = &svc.settings.daemon;
        slots.set(daemon.max_parallel, daemon.paused);
        let errors = Arc::clone(&svc.errors);
        Self {
            live,
            slots,
            host_queue: Arc::default(),
            running: Arc::default(),
            errors,
            retry_pauses: RETRY_PAUSES.to_vec(),
            offline_pause: OFFLINE_PAUSE,
            intake,
            wake_ids: Mutex::default(),
            checking_access: Arc::default(),
            freeing: Arc::default(),
            followed: Mutex::default(),
        }
    }

    /// The services as they are now.
    fn svc(&self) -> Arc<Services> {
        self.live.current()
    }

    /// Follow a changed `max_parallel`, `paused` or hosts' `slots`: hand out
    /// new slots, take busy ones away as they come free, and after a reload
    /// let the jobs that wait for a host look again, since a host's `slots`,
    /// the daemon's or a resume may change where they go.
    fn resize(&self) {
        let svc = self.svc();
        let daemon = &svc.settings.daemon;
        self.slots.set(daemon.max_parallel, daemon.paused);
        let reloaded = {
            let mut followed = lock(&self.followed);
            let same = followed
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &svc.settings));
            *followed = Some(Arc::clone(&svc.settings));
            !same
        };
        if reloaded && let Some(hub) = &svc.hub {
            hub.changed().notify_waiters();
        }
    }

    /// Signal the main loop to run `maintain()` for one ticket now.
    pub(super) fn queue_wake(&self, id: i64) {
        lock(&self.wake_ids).push(id);
        self.svc().wake.notify_one();
    }

    /// Put right what an earlier daemon left behind.
    fn pick_up(&self) {
        let svc = self.svc();
        let given = crate::lifecycle::give_runs(&svc);
        log_err(given, "cannot look for tickets without a workflow run");
        let released = svc.store.release_follow_ups();
        log_err(
            released,
            "cannot release the notes whose issue was being opened",
        );
    }

    /// Poll until `stop` is set, or until a milestone drain has nothing left.
    pub async fn run(self: Arc<Self>, mut stop: watch::Receiver<bool>) -> Result<()> {
        self.pick_up();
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

    /// Stop the jobs whose tickets a person cancelled, on the page or with
    /// `amaru cancel`, and those of discussions a person resolved: `poll`
    /// updates unfinished tickets only.
    fn stop_cancelled(&self) {
        let ids: Vec<i64> = lock(&self.running).keys().copied().collect();
        for id in ids {
            match self.svc().store.get(id) {
                Ok(Some(t)) if t.state == crate::ticket::State::Cancelled || t.is_resolved() => {
                    if let Some(slot) = lock(&self.running).get(&id) {
                        // The job may have finished meanwhile: nothing to stop.
                        let _ = slot.stop.send(true);
                    }
                }
                Ok(_) => {}
                // The next poll reads it again.
                Err(e) => log(&format!("ticket {id}: cannot read it: {e:#}")),
            }
        }
    }

    /// Process tickets that asked for immediate maintenance.
    async fn maintain_woken(self: &Arc<Self>) {
        self.stop_cancelled();
        let mut ids = std::mem::take(&mut *lock(&self.wake_ids));
        ids.append(&mut lock(&self.svc().wake_ids));
        for id in ids {
            // A failed read skips this wake only: the next poll updates
            // every unfinished ticket again.
            let ticket = match self.svc().store.get(id) {
                Ok(Some(ticket)) => ticket,
                Ok(None) => continue,
                Err(e) => {
                    log(&format!("ticket {id}: cannot read it after a wake: {e:#}"));
                    continue;
                }
            };
            if let Err(e) = Box::pin(self.maintain(ticket)).await {
                log(&format!("ticket update failed: {e:#}"));
            }
        }
        // A wake may come from a host's hello: check it before it gets work.
        if self.svc().hub.is_some() {
            self.check_new_hosts().await;
        }
        if let Err(e) = self.dispatch() {
            log(&format!("dispatch after wake failed: {e:#}"));
        }
    }

    /// One round: check that the agents are signed in, claim new work,
    /// update tickets, start what can run, delete the worktrees of tickets
    /// that are finished, the merged branches no ticket uses any more and
    /// the integration branches ended tickets could not delete, and free the
    /// build output of the worktrees kept.
    pub async fn tick(self: &Arc<Self>) -> Result<()> {
        self.resize();
        self.stop_cancelled();
        self.check_access();
        let result = self.poll().await;
        // Even when GitHub cannot be reached, the disk is freed.
        if let Err(e) = Box::pin(self.sweep()).await {
            log(&format!("worktree cleanup failed: {e:#}"));
        }
        let running: Vec<i64> = lock(&self.running).keys().copied().collect();
        if let Err(e) = crate::lifecycle::delete_owed(&self.svc(), &running).await {
            log(&format!("merged branch cleanup failed: {e:#}"));
        }
        let owed = crate::lifecycle::delete_owed_integrations(&self.svc(), &running).await;
        if let Err(e) = owed {
            log(&format!("integration branch cleanup failed: {e:#}"));
        }
        self.free_build();
        result
    }

    /// Check, beside the poll, the access of each project whose last check is
    /// missing or old: with GitHub or Jira down it takes a while.
    fn check_access(&self) {
        let Ok(turn) = Arc::clone(&self.checking_access).try_lock_owned() else {
            return;
        };
        let live = Arc::clone(&self.live);
        tokio::spawn(async move {
            live.check_due_access().await;
            drop(turn);
        });
    }

    /// Free, beside the loop, the build output of the worktrees kept for a
    /// review, blocked, or of tickets whose job waits for a slot, in the
    /// projects that set `workspace.clean`, once they have been untouched
    /// for `clean.after`: on the daemon's machine and on each online host, in
    /// a pass of its own for each, so a slow host holds up neither the loop
    /// nor the other machines. An offline host is left for a round where it
    /// is back. Tickets dispatched while it runs are safe: `dispatch` skips
    /// those being freed, a waiting job that gets its slot waits for the
    /// clean to end, and the pass reads each ticket again once it holds it.
    ///
    /// A pass takes no worker slot and no host slot, as on the daemon's
    /// machine: the ticket's claim in `Services::cleaning` already keeps a
    /// build off its worktree, and a host lowered to 0 slots, or full of
    /// work, is the one whose disk needs it.
    pub(super) fn free_build(self: &Arc<Self>) {
        let svc = self.svc();
        let wanted = svc
            .settings
            .projects
            .iter()
            .any(|p| p.workspace.clean.is_some());
        if !wanted {
            return;
        }
        let machines = std::iter::once(None).chain(self.online_hosts().into_iter().map(Some));
        for host in machines {
            let Some(pass) = Freeing::claim(&self.freeing, host.clone()) else {
                continue;
            };
            let running = lock(&self.running).keys().copied().collect();
            let svc = Arc::clone(&svc);
            tokio::spawn(async move {
                let _pass = pass;
                free_on(svc, host, running).await;
            });
        }
    }

    async fn poll(self: &Arc<Self>) -> Result<()> {
        Box::pin(self.check_agents()).await;
        self.claim_new().await?;
        self.claim_reviews().await?;
        self.claim_backports().await?;
        self.maintain_all().await?;
        self.dispatch()
    }

    /// Keep every unfinished ticket in step. The tickets of one host go one
    /// after the other; the hosts and the daemon's machine go at the same
    /// time, so a host that stops answering holds up only its own tickets.
    async fn maintain_all(self: &Arc<Self>) -> Result<()> {
        let mut groups: BTreeMap<Option<String>, Vec<crate::ticket::Ticket>> = BTreeMap::new();
        let hosts = self.svc().hub.is_some();
        for ticket in self.svc().store.unfinished()? {
            let host = ticket.host().map(str::to_owned).filter(|_| hosts);
            groups.entry(host).or_default().push(ticket);
        }
        let mut set = tokio::task::JoinSet::new();
        for tickets in groups.into_values() {
            let me = Arc::clone(self);
            set.spawn(async move {
                for ticket in tickets {
                    let (id, rested) = (ticket.id, me.rested(&ticket));
                    if let Err(e) = Box::pin(me.maintain(ticket)).await {
                        log(&format!("ticket update failed: {e:#}"));
                    }
                    // Also after a failed update, which must not hold it for ever.
                    if rested {
                        me.end_rested(id);
                    }
                }
            });
        }
        while let Some(done) = set.join_next().await {
            log_err(done.map_err(Into::into), "ticket update task");
        }
        Ok(())
    }

    fn is_running(&self, id: i64) -> bool {
        lock(&self.running).contains_key(&id)
    }

    fn drained(&self) -> Result<bool> {
        // Work cannot start while an agent is signed out or out of usage:
        // wait for it.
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
        Ok(!busy && lock(&self.running).is_empty())
    }

    /// Clear the error backoff for a ticket so `dispatch()` picks it up
    /// immediately on the next poll.
    pub fn clear_errors(&self, id: i64) {
        lock(&self.errors).remove(&id);
    }

    /// Pick up retry requests from the actions layer and clear the
    /// corresponding error backoff entries and usage limit stops.
    fn drain_retries(&self) {
        let ids: Vec<i64> = lock(&self.svc().retries).drain().collect();
        for id in ids {
            lock(&self.errors).remove(&id);
            lock(&self.svc().limit_stops).remove(&id);
            self.svc().tell_ticket(id);
        }
    }
}

mod backports;
mod builds;
mod host_queue;
mod hosts;
mod intake;
mod limits;
mod maintain;
mod rest;
mod reviews;
mod run;
mod sign_in;
mod slots;

pub(crate) use hosts::tied_here;
pub use rest::{Errors, Resting};
pub(crate) use run::WAITING_FOR_SLOT;
pub(crate) use slots::{Place, Slots};

#[cfg(test)]
mod hosts_test;
#[cfg(test)]
pub(crate) mod tests;
