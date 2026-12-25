//! Running tickets on the worker slots.

use super::{
    Scheduler, lock, log, log_err,
    slots::{SlotGuard, Take, Waiting, step_rank},
};
use crate::{
    lifecycle::{AgentLimited, Job, Outranked, Services},
    ticket::Ticket,
};
use anyhow::Result;
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;

/// The longest a ticket stopped by a usage limit rests on its own; the
/// store's limit holds it back for the rest of the wait.
const LIMIT_REST: Duration = Duration::from_secs(5 * 60);

/// What a dispatched job needs about its worker slot.
struct Seat {
    /// Whether the ticket takes a slot.
    worker: bool,
    /// The request for it, made in `dispatch`.
    take: Option<Take>,
    /// The ticket's extra rank as a stack parent.
    bonus: u32,
}

impl Scheduler {
    /// Start every ticket that needs a slot and is not already running.
    /// Their requests for a worker slot are made here, in one batch, so
    /// that tickets started together are served by step, not in the order
    /// their jobs happen to run. The jobs start once the batch is closed.
    pub(super) fn dispatch(self: &Arc<Self>) -> Result<()> {
        self.drain_retries();
        let batch = self.slots.batch();
        let mut start = Vec::new();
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
            let seat = self.seat(&ticket);
            start.push((ticket, cancel, seat));
        }
        // Closing the batch hands out the free slots by rank.
        drop(batch);
        for (ticket, cancel, seat) in start {
            let me = Arc::clone(self);
            tokio::spawn(async move { Box::pin(me.work(ticket, cancel, seat)).await });
        }
        Ok(())
    }

    /// Whether the ticket takes a slot, and its request for one (inside
    /// the open batch) when it does.
    fn seat(&self, ticket: &Ticket) -> Seat {
        let worker = self.uses_worker(ticket);
        let bonus = if worker { self.stack_bonus(ticket) } else { 0 };
        let take = worker.then(|| {
            let rank = step_rank(ticket.state) + bonus;
            self.slots.acquire(ticket.id, ticket.state, rank)
        });
        Seat {
            worker,
            take,
            bonus,
        }
    }

    /// Asked by a job at each state change: whether its ticket (with its
    /// stack `bonus`) should give its slot to a waiting job that outranks
    /// the new step. A yes is noted in `yielded`, so that the job is
    /// started again at once.
    fn outranked(&self, bonus: u32, yielded: &Arc<AtomicBool>) -> Outranked {
        let slots = Arc::clone(&self.slots);
        let yielded = Arc::clone(yielded);
        Arc::new(move |state| {
            let outranked = slots.outranked(step_rank(state) + bonus);
            if outranked {
                yielded.store(true, Ordering::SeqCst);
            }
            outranked
        })
    }

    async fn work(self: Arc<Self>, ticket: Ticket, cancel: watch::Receiver<bool>, seat: Seat) {
        let id = ticket.id;
        let worker = seat.worker;
        let slot = match seat.take {
            Some(take) => self.take_slot(&ticket, take).await,
            None => None,
        };
        let yielded = Arc::new(AtomicBool::new(false));
        let outranked = worker.then(|| self.outranked(seat.bonus, &yielded));
        // The ticket may have waited for the slot for a long time; work on
        // it as it is now, not as it was when it was dispatched.
        match self.svc().store.get(id) {
            Ok(Some(current))
                if current.state.needs_slot() && self.uses_worker(&current) == worker =>
            {
                Box::pin(self.run_ticket(current, cancel, worker, outranked)).await;
            }
            Ok(_) => {}
            Err(e) => log(&format!("{}: {e:#}", ticket.reference())),
        }
        // The slot goes to the next waiting job before this ticket asks for
        // one again.
        drop(slot);
        self.done_with(id);
        self.hand_over(&ticket, worker, yielded.load(Ordering::SeqCst));
    }

    /// A job stops where the ticket starts or stops needing a slot (into or
    /// out of checks that run elsewhere), or where it gave its slot to a
    /// ticket nearer done: go on now, not at the next poll.
    fn hand_over(self: &Arc<Self>, ticket: &Ticket, worker: bool, yielded: bool) {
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
            if (yielded || self.uses_worker(&t) != worker)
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

    /// Whether the ticket, in the state it is in, takes a worker slot.
    fn uses_worker(&self, ticket: &Ticket) -> bool {
        self.svc()
            .settings
            .project(&ticket.repo)
            .is_none_or(|p| p.ticket_uses_worker(ticket))
    }

    /// One rank more than its step when other tickets are stacked on the
    /// ticket, since each of them waits on it; none otherwise.
    fn stack_bonus(&self, ticket: &Ticket) -> u32 {
        // `stacked_on` holds the parents' numbers in the same repository, and
        // `dependents` does not tell kinds apart: a ticket of another kind
        // with the same number may get the extra rank. That only changes the
        // order, as does a failed read, which ranks the ticket by its step.
        let parent = match self.svc().store.dependents(&ticket.repo, ticket.number) {
            Ok(dependents) => !dependents.is_empty(),
            Err(e) => {
                log(&format!(
                    "{}: cannot read the tickets stacked on it: {e:#}",
                    ticket.reference()
                ));
                false
            }
        };
        u32::from(parent)
    }

    /// Wait for the worker slot asked for in `dispatch`, and tell the
    /// ticket's page why it waits. None only if the queue lets go of the
    /// job without a slot, which it does not do.
    async fn take_slot(&self, ticket: &Ticket, take: Take) -> Option<SlotGuard> {
        let pending = match take {
            Take::Now(slot) => return Some(slot),
            Take::Wait(pending) => pending,
        };
        // A job of a batch that got a free slot did not wait: say nothing.
        if let Some(waiting) = pending.waiting().await {
            self.note_wait(ticket, &waiting);
        }
        pending.granted().await
    }

    /// Log that the ticket waits for a slot, and record it on its page with
    /// who holds the slots and where it stands.
    fn note_wait(&self, ticket: &Ticket, waiting: &Waiting) {
        let reference = ticket.reference();
        let holders = self.slot_holders(&waiting.holders);
        log(&format!(
            "{reference}: waiting for a worker slot ({} of {}; held by {})",
            waiting.position,
            waiting.waiting,
            holders.join(", ")
        ));
        // The event log is best effort.
        log_err(
            self.svc().store.event(
                ticket.id,
                "WAITING_FOR_SLOT",
                &json!({
                    "state": ticket.state,
                    "holders": holders,
                    "position": waiting.position,
                    "waiting": waiting.waiting,
                }),
            ),
            &format!("{reference}: cannot record WAITING_FOR_SLOT"),
        );
    }

    /// The tickets that hold a slot, as `owner/name#N (state)`, in the
    /// state they are in now: a job keeps its slot from one state to the
    /// next.
    fn slot_holders(&self, holders: &[(i64, crate::ticket::State)]) -> Vec<String> {
        // Only the log and the event name the holders: one that cannot be
        // read is named by its id and the state it took the slot in.
        holders
            .iter()
            .map(|(id, state)| match self.svc().store.get(*id) {
                Ok(Some(t)) => format!("{} ({})", t.reference(), t.state),
                Ok(None) => format!("ticket {id} ({state})"),
                Err(e) => {
                    log(&format!("ticket {id}: cannot read it: {e:#}"));
                    format!("ticket {id} ({state})")
                }
            })
            .collect()
    }

    async fn run_ticket(
        &self,
        ticket: Ticket,
        cancel: watch::Receiver<bool>,
        worker: bool,
        outranked: Option<Outranked>,
    ) {
        let id = ticket.id;
        let reference = ticket.reference();
        log(&format!("{reference}: working ({})", ticket.state));
        match Box::pin(self.drive(ticket, cancel, worker, outranked)).await {
            Ok(state) => {
                log(&format!("{reference}: {state}"));
                lock(&self.errors).remove(&id);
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
        outranked: Option<Outranked>,
    ) -> Result<crate::ticket::State> {
        let id = ticket.id;
        // The job keeps the services it starts with, settings and all.
        let svc = self.svc();
        // Boxed, and built outside this future: a job is large, and this
        // future holds two.
        let mut job = new_job(&svc, ticket, Some(cancel), Some(worker), outranked)?;
        let Err(error) = Box::pin(job.drive()).await else {
            return Ok(job.into_ticket().state);
        };
        if self.waits_for_reset(id, &error) {
            return Err(error.context("the ticket waits for the usage limit to reset"));
        }
        if Box::pin(self.waits_for_sign_in(job.ticket(), &error)).await? {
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
            let mut fresh = new_job(&svc, stored, None, None, None)?;
            Box::pin(fresh.fail(&error)).await?;
            lock(&self.errors).remove(&id);
        }
        Err(error)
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
            &json!({ "error": format!("{error:#}"), "count": count, "retry_in_secs": retry_in }),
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

    /// Whether the ticket's agent signed out mid-run. That is not the
    /// ticket's fault: the error is not counted, and the ticket starts again
    /// once the agent is signed in.
    async fn waits_for_sign_in(&self, ticket: &Ticket, error: &anyhow::Error) -> Result<bool> {
        if Box::pin(self.still_signed_in(ticket)).await {
            return Ok(false);
        }
        self.svc().store.event(
            ticket.id,
            "WAITING_FOR_SIGN_IN",
            &json!({ "error": format!("{error:#}") }),
        )?;
        Ok(true)
    }

    /// Whether the ticket stopped on its agent's usage limit. That is not the
    /// ticket's fault either: the error is not counted. Dispatch holds back
    /// every ticket on that sign-in until the reset, after a restart too; the
    /// ticket also rests until then, or at most `LIMIT_REST`, so that a limit
    /// cleared early lets it go on soon.
    fn waits_for_reset(&self, id: i64, error: &anyhow::Error) -> bool {
        let Some(limited) = error.downcast_ref::<AgentLimited>() else {
            return false;
        };
        // A reset already past leaves no rest: `to_std` refuses it.
        let wait = (limited.resets_at - chrono::Utc::now())
            .to_std()
            .unwrap_or_default()
            .min(LIMIT_REST);
        lock(&self.errors).entry(id).or_default().retry_at = Some(Instant::now() + wait);
        true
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
    outranked: Option<Outranked>,
) -> Result<Box<Job<'_>>> {
    let mut job = Job::new(svc, ticket, cancel)?;
    if let Some(held) = worker {
        job = job.on_worker(held);
    }
    if let Some(outranked) = outranked {
        job = job.yield_to(outranked);
    }
    Ok(Box::new(job))
}
