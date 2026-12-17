//! Running tickets on the worker slots.

use super::{Scheduler, hosts::Place, lock, log, log_err};
use crate::{
    db::Conflict,
    host::hub::Permit,
    lifecycle::{Job, Services},
    site::HostGone,
    ticket::Ticket,
};
use anyhow::{Context, Result};
use serde_json::json;
use std::{
    pin::pin,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, watch};

/// What a running ticket holds: a worker slot of the daemon's machine, or a
/// host. Dropping it gives it back.
#[derive(Debug, Default)]
pub(super) struct Slot {
    _local: Option<OwnedSemaphorePermit>,
    _host: Option<Permit>,
}

impl Scheduler {
    /// Start every ticket that needs a slot and is not already running.
    pub(super) fn dispatch(self: &Arc<Self>) -> Result<()> {
        self.drain_retries();
        for ticket in self.svc().store.unfinished()? {
            if !ticket.state.needs_slot() || self.is_running(ticket.id) || self.resting(ticket.id) {
                continue;
            }
            let svc = self.svc();
            let project = svc.settings.project(&ticket.repo);
            if project.is_some_and(|p| !self.can_run(p, &ticket)) {
                continue;
            }
            let (stop, cancel) = watch::channel(false);
            lock(&self.running).insert(
                ticket.id,
                super::RunSlot {
                    stop,
                    dispatched_at: crate::db::now(),
                },
            );
            let me = Arc::clone(self);
            tokio::spawn(async move { Box::pin(me.work(ticket, cancel)).await });
        }
        Ok(())
    }

    async fn work(self: Arc<Self>, ticket: Ticket, cancel: watch::Receiver<bool>) {
        let id = ticket.id;
        let worker = ticket.needs_worker();
        let slot = if worker {
            Box::pin(self.take_slot(&ticket)).await
        } else {
            Ok(Slot::default())
        };
        let Ok(slot) = slot else {
            // The next poll starts the ticket again.
            log_err(slot, &format!("{}: no slot", ticket.reference()));
            self.done_with(id);
            return;
        };
        // The ticket may have waited for the slot for a long time; work on
        // it as it is now, not as it was when it was dispatched.
        match self.svc().store.get(id) {
            Ok(Some(current)) if current.state.needs_slot() && current.needs_worker() == worker => {
                Box::pin(self.run_ticket(current, cancel, worker)).await;
            }
            Ok(_) => {}
            Err(e) => log(&format!("{}: {e:#}", ticket.reference())),
        }
        drop(slot);
        self.done_with(id);
        self.hand_over(&ticket, worker);
    }

    /// A job stops where the ticket starts or stops needing a slot (into or
    /// out of checks that run elsewhere): go on now, not at the next poll.
    fn hand_over(self: &Arc<Self>, ticket: &Ticket, worker: bool) {
        // On a failed read the next poll hands the ticket over instead.
        let t = match self.svc().store.get(ticket.id) {
            Ok(Some(t)) => t,
            Ok(None) => return,
            Err(e) => {
                log(&format!(
                    "{}: cannot read it to hand over: {e:#}",
                    ticket.reference()
                ));
                return;
            }
        };
        if t.state.needs_slot() {
            if t.needs_worker() != worker
                && let Err(e) = self.dispatch()
            {
                log(&format!("{}: {e:#}", ticket.reference()));
            }
        } else {
            self.queue_wake(ticket.id);
        }
    }

    fn done_with(&self, id: i64) {
        lock(&self.running).remove(&id);
    }

    /// Wait for a worker slot, or for a host, and tell the ticket's page
    /// why it waits.
    pub(super) async fn take_slot(&self, ticket: &Ticket) -> Result<Slot> {
        match self.place(ticket) {
            Place::Local => self.take_local(ticket).await,
            Place::Host(host) => self.take_host(ticket, Some(host)).await,
            Place::Any => self.take_host(ticket, None).await,
        }
    }

    async fn take_local(&self, ticket: &Ticket) -> Result<Slot> {
        if let Ok(slot) = Arc::clone(&self.slots).try_acquire_owned() {
            return Ok(Slot {
                _local: Some(slot),
                _host: None,
            });
        }
        let reference = ticket.reference();
        let holders = self.slot_holders(ticket.id);
        log(&format!(
            "{reference}: waiting for a worker slot (all {} are busy: {})",
            self.svc().settings.daemon.max_parallel,
            holders.join(", ")
        ));
        // The event log is best effort.
        log_err(
            self.svc().store.event(
                ticket.id,
                "WAITING_FOR_SLOT",
                &json!({ "state": ticket.state, "busy": holders }),
            ),
            &format!("{reference}: cannot record WAITING_FOR_SLOT"),
        );
        // The semaphore is never closed, so taking a slot does not fail.
        let slot = Arc::clone(&self.slots).acquire_owned().await?;
        Ok(Slot {
            _local: Some(slot),
            _host: None,
        })
    }

    /// Reserve a host for the ticket: its own (`sticky`), or any one where
    /// its agents are signed in. When they are all busy, wait for one to be
    /// free. A ticket that had no host gets the one it reserved.
    async fn take_host(&self, ticket: &Ticket, sticky: Option<String>) -> Result<Slot> {
        let hub = self.svc().hub.clone().context("hosts are not enabled")?;
        let mut told = false;
        loop {
            // Enabled before the try, so that a host freed in between is seen.
            let mut changed = pin!(hub.changed().notified());
            changed.as_mut().enable();
            if let Some(permit) = self.reserve(&hub, ticket, sticky.as_deref()) {
                self.assign_host(ticket.id, permit.host())?;
                return Ok(Slot {
                    _local: None,
                    _host: Some(permit),
                });
            }
            if !std::mem::replace(&mut told, true) {
                self.waiting_for_slot(ticket, sticky.as_deref());
            }
            // Sign-ins change without the hub knowing: look again each poll.
            let again = self.svc().settings.daemon.poll_interval.0;
            let _ = tokio::time::timeout(again, changed).await;
        }
    }

    fn reserve(
        &self,
        hub: &Arc<crate::host::Hub>,
        ticket: &Ticket,
        sticky: Option<&str>,
    ) -> Option<Permit> {
        let svc = self.svc();
        let project = svc.settings.project(&ticket.repo)?;
        let agents = self.agents_of(project, Some(ticket));
        hub.reserve(ticket.id, sticky, &|host| self.ready_on(host, &agents))
    }

    fn waiting_for_slot(&self, ticket: &Ticket, host: Option<&str>) {
        let reference = ticket.reference();
        let which = host.map_or_else(|| "a host".to_owned(), |h| format!("host {h}"));
        log(&format!("{reference}: waiting for {which}"));
        // The event log is best effort.
        log_err(
            self.svc().store.event(
                ticket.id,
                "WAITING_FOR_SLOT",
                &json!({ "state": ticket.state, "host": host }),
            ),
            &format!("{reference}: cannot record WAITING_FOR_SLOT"),
        );
    }

    /// Record the host a ticket runs on, from the stored ticket and before
    /// the job starts. A ticket that has one keeps it.
    fn assign_host(&self, id: i64, host: &str) -> Result<()> {
        for _ in 0..3 {
            let Some(mut ticket) = self.svc().store.get(id)? else {
                return Ok(());
            };
            if ticket.host.is_some() || !ticket.state.needs_slot() {
                return Ok(());
            }
            ticket.host = Some(host.to_owned());
            let payload = json!({ "host": host });
            match self
                .svc()
                .store
                .save_with_event(&mut ticket, None, "HOST_ASSIGNED", &payload)
            {
                Err(e) if e.is::<Conflict>() => {}
                result => return result,
            }
        }
        anyhow::bail!("ticket {id} kept changing; it has no host yet")
    }

    /// The other running tickets that hold a slot, as `owner/name#N (state)`.
    fn slot_holders(&self, id: i64) -> Vec<String> {
        let ids: Vec<i64> = lock(&self.running)
            .keys()
            .copied()
            .filter(|i| *i != id)
            .collect();
        // Only a log line names the holders: one that cannot be read is
        // left out of it.
        ids.into_iter()
            .filter_map(|i| match self.svc().store.get(i) {
                Ok(t) => t,
                Err(e) => {
                    log(&format!("ticket {i}: cannot read it: {e:#}"));
                    None
                }
            })
            .filter(Ticket::needs_worker)
            .map(|t| format!("{} ({})", t.reference(), t.state))
            .collect()
    }

    async fn run_ticket(&self, ticket: Ticket, cancel: watch::Receiver<bool>, worker: bool) {
        let id = ticket.id;
        let reference = ticket.reference();
        log(&format!("{reference}: working ({})", ticket.state));
        match Box::pin(self.drive(ticket, cancel, worker)).await {
            Ok(state) => {
                log(&format!("{reference}: {state}"));
                lock(&self.errors).remove(&id);
            }
            Err(e) => log(&format!("{reference}: {e:#}")),
        }
    }

    /// Drive the ticket; after repeated errors, block it with the last one.
    pub(super) async fn drive(
        &self,
        ticket: Ticket,
        cancel: watch::Receiver<bool>,
        worker: bool,
    ) -> Result<crate::ticket::State> {
        let id = ticket.id;
        // The job keeps the services it starts with, settings and all.
        // With a host, the workspace routes through the hub.
        let svc = svc_for_ticket(&self.svc(), &ticket);
        // Boxed, and built outside this future: a job is large, and this
        // future holds two.
        let mut job = new_job(&svc, ticket, Some(cancel), Some(worker))?;
        let Err(error) = Box::pin(job.drive()).await else {
            return Ok(job.into_ticket().state);
        };
        // A host that went away is not the ticket's fault either: it waits
        // for the host, and asking the same host again would only wait more.
        if error.is::<HostGone>() {
            return Err(self.waiting_for_host(id, error));
        }
        // An agent signed out mid-run is not the ticket's fault: do not count
        // the error, and start the ticket again once the agent is signed in.
        if let Some(wait) = Box::pin(self.signed_out(job.ticket(), &error)).await? {
            return Err(wait);
        }
        let pause = self.count_error(id, &error)?;
        if pause.is_none() {
            // Start from the stored ticket: the job may have saved progress.
            let stored = self
                .svc()
                .store
                .get(id)?
                .unwrap_or_else(|| job.into_ticket());
            let mut fresh = new_job(&svc, stored, None, None)?;
            Box::pin(fresh.fail(&error)).await?;
            lock(&self.errors).remove(&id);
        }
        Err(error)
    }

    /// Whether the error is an agent or a host that went away, and not the
    /// ticket's fault: the error to return, after recording the wait.
    async fn signed_out(
        &self,
        ticket: &Ticket,
        error: &anyhow::Error,
    ) -> Result<Option<anyhow::Error>> {
        let id = ticket.id;
        match self.still_signed_in(ticket).await {
            Ok(true) => {}
            Ok(false) => {
                let payload = json!({ "error": format!("{error:#}") });
                self.svc()
                    .store
                    .event(id, "WAITING_FOR_SIGN_IN", &payload)?;
                let context = "the agent is not signed in; the ticket waits for it";
                return Ok(Some(anyhow::anyhow!("{error:#}").context(context)));
            }
            Err(e) if e.is::<HostGone>() => return Ok(Some(self.waiting_for_host(id, e))),
            // The check failed: go on as if the agent were signed in.
            Err(e) => log(&format!("ticket {id}: cannot check the sign-in: {e:#}")),
        }
        Ok(None)
    }

    /// Record that the ticket waits for its host: no error is counted, and
    /// the ticket is not blocked. It starts again once the host is back.
    fn waiting_for_host(&self, id: i64, error: anyhow::Error) -> anyhow::Error {
        let payload = json!({ "error": format!("{error:#}") });
        // The event log is best effort.
        log_err(
            self.svc().store.event(id, "WAITING_FOR_HOST", &payload),
            &format!("ticket {id}: cannot record WAITING_FOR_HOST"),
        );
        error.context("the host is gone; the ticket waits for it")
    }

    /// Count one more error in a row for the ticket, record it, and set when
    /// the ticket runs again. Returns that pause, or none when the pauses
    /// are used up and the ticket should be blocked.
    fn count_error(&self, id: i64, error: &anyhow::Error) -> Result<Option<Duration>> {
        let (count, pause) = {
            let mut errors = lock(&self.errors);
            let entry = errors.entry(id).or_default();
            entry.count += 1;
            let index = usize::try_from(entry.count - 1).unwrap_or(usize::MAX);
            let pause = self.retry_pauses.get(index).copied();
            entry.retry_at = pause.map(|p| Instant::now() + p);
            (entry.count, pause)
        };
        let retry_in = pause.map(|p| p.as_secs());
        self.svc().store.event(
            id,
            "ERROR",
            &serde_json::json!({ "error": format!("{error:#}"), "count": count, "retry_in_secs": retry_in }),
        )?;
        if let (Some(pause), Some(ticket)) = (pause, self.svc().store.get(id)?) {
            log(&format!(
                "{}: error {count} in a row; trying again in {}s",
                ticket.reference(),
                pause.as_secs()
            ));
        }
        Ok(pause)
    }

    /// Whether the ticket rests after an error, and must not start yet.
    pub(super) fn resting(&self, id: i64) -> bool {
        lock(&self.errors)
            .get(&id)
            .and_then(|e| e.retry_at)
            .is_some_and(|at| Instant::now() < at)
    }
}

/// A job for `ticket`, on the heap.
fn new_job(
    svc: &Services,
    ticket: Ticket,
    cancel: Option<watch::Receiver<bool>>,
    worker: Option<bool>,
) -> Result<Box<Job<'_>>> {
    let job = Job::new(svc, ticket, cancel)?;
    Ok(Box::new(match worker {
        Some(held) => job.on_worker(held),
        None => job,
    }))
}

/// A `Services` whose workspace routes through the host, when the ticket
/// has an online host. The workspace is the only thing that changes: every
/// other field stays the same.
fn svc_for_ticket(svc: &Arc<Services>, ticket: &Ticket) -> Arc<Services> {
    if let (Some(hub), Some(host)) = (&svc.hub, ticket.host.as_deref())
        && hub.online(host)
        && let Some(root) = hub.root(host)
    {
        let site: std::sync::Arc<dyn crate::site::Site> =
            std::sync::Arc::new(crate::host::RemoteSite::new(
                std::sync::Arc::clone(hub),
                host,
                crate::lifecycle::HOST_WAIT,
            ));
        let mut copy = (**svc).clone();
        copy.workspace = svc.workspace.on_host(site, &root);
        return Arc::new(copy);
    }
    Arc::clone(svc)
}
