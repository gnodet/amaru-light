//! Running tickets on the worker slots.

use super::{Scheduler, lock, log};
use crate::{
    lifecycle::{Job, Services},
    ticket::Ticket,
};
use anyhow::Result;
use serde_json::json;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, watch};

impl Scheduler {
    /// Start every ticket that needs a slot and is not already running.
    pub(super) fn dispatch(self: &Arc<Self>) -> Result<()> {
        self.drain_retries();
        for ticket in self.svc().store.unfinished()? {
            if !ticket.state.needs_slot() || self.is_running(ticket.id)? || self.resting(ticket.id)
            {
                continue;
            }
            let svc = self.svc();
            let project = svc.settings.project(&ticket.repo);
            if project.is_some_and(|p| !self.can_run(p, &ticket)) {
                continue;
            }
            let (stop, cancel) = watch::channel(false);
            lock(&self.running)?.insert(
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
        // The semaphore is never closed, so taking a slot does not fail.
        let slot = if worker {
            self.take_slot(&ticket).await.ok()
        } else {
            None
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
        let current = self.svc().store.get(ticket.id).ok().flatten();
        let Some(ref t) = current else { return };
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
        if let Ok(mut running) = lock(&self.running) {
            running.remove(&id);
        }
    }

    /// Wait for a worker slot, and tell the ticket's page why it waits.
    async fn take_slot(
        &self,
        ticket: &Ticket,
    ) -> Result<OwnedSemaphorePermit, tokio::sync::AcquireError> {
        if let Ok(slot) = Arc::clone(&self.slots).try_acquire_owned() {
            return Ok(slot);
        }
        let reference = ticket.reference();
        let holders = self.slot_holders(ticket.id);
        log(&format!(
            "{reference}: waiting for a worker slot (all {} are busy: {})",
            self.svc().settings.daemon.max_parallel,
            holders.join(", ")
        ));
        // The event log is best effort.
        let _ = self.svc().store.event(
            ticket.id,
            "WAITING_FOR_SLOT",
            &json!({ "state": ticket.state, "busy": holders }),
        );
        Arc::clone(&self.slots).acquire_owned().await
    }

    /// The other running tickets that hold a slot, as `owner/name#N (state)`.
    fn slot_holders(&self, id: i64) -> Vec<String> {
        let ids: Vec<i64> = lock(&self.running)
            .map(|r| r.keys().copied().filter(|i| *i != id).collect())
            .unwrap_or_default();
        ids.into_iter()
            .filter_map(|i| self.svc().store.get(i).ok().flatten())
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
                if let Ok(mut errors) = lock(&self.errors) {
                    errors.remove(&id);
                }
            }
            Err(e) => log(&format!("{reference}: {e:#}")),
        }
    }

    /// Drive the ticket; after repeated errors, block it with the last one.
    async fn drive(
        &self,
        ticket: Ticket,
        cancel: watch::Receiver<bool>,
        worker: bool,
    ) -> Result<crate::ticket::State> {
        let id = ticket.id;
        // The job keeps the services it starts with, settings and all.
        let svc = self.svc();
        // Boxed, and built outside this future: a job is large, and this
        // future holds two.
        let mut job = new_job(&svc, ticket, Some(cancel), Some(worker))?;
        let Err(error) = Box::pin(job.drive()).await else {
            return Ok(job.into_ticket().state);
        };
        // An agent signed out mid-run is not the ticket's fault: do not count
        // the error, and start the ticket again once the agent is signed in.
        if !Box::pin(self.still_signed_in(job.ticket())).await {
            self.svc().store.event(
                id,
                "WAITING_FOR_SIGN_IN",
                &serde_json::json!({ "error": format!("{error:#}") }),
            )?;
            return Err(error.context("the agent is not signed in; the ticket waits for it"));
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
            lock(&self.errors)?.remove(&id);
        }
        Err(error)
    }

    /// Count one more error in a row for the ticket, record it, and set when
    /// the ticket runs again. Returns that pause, or none when the pauses
    /// are used up and the ticket should be blocked.
    fn count_error(&self, id: i64, error: &anyhow::Error) -> Result<Option<Duration>> {
        let (count, pause) = {
            let mut errors = lock(&self.errors)?;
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
            .ok()
            .and_then(|e| e.get(&id).and_then(|e| e.retry_at))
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
