//! Running tickets on the worker slots.

use super::{
    Scheduler,
    host_queue::Asked,
    hosts::Place,
    lock, log, log_err,
    slots::{SlotGuard, Take, Waiting, step_rank},
};
use crate::{
    db::Conflict,
    host::hub::Permit,
    lifecycle::{Job, Outranked, Services},
    site::HostGone,
    ticket::Ticket,
};
use anyhow::{Context, Result};
use serde_json::json;
use std::{
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;

/// What a running ticket holds: a worker slot of the daemon's machine, or a
/// host. Dropping it gives it back.
#[derive(Debug, Default)]
pub(super) struct Slot {
    _local: Option<SlotGuard>,
    host: Option<Permit>,
}

/// The request for what a ticket that takes a worker runs on.
enum Request {
    /// A worker slot of the daemon's machine.
    Local(Take),
    /// A host: the ticket's own, or any one.
    Host(Asked),
}

/// What a dispatched job needs about its worker slot.
pub(super) struct Seat {
    /// Whether the ticket takes a slot.
    worker: bool,
    /// The request for it, made in `dispatch`.
    take: Option<Request>,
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
            if !self.startable(&ticket) {
                continue;
            }
            let (stop, cancel) = watch::channel(false);
            lock(&self.running).insert(
                ticket.id,
                super::RunSlot {
                    stop,
                    dispatched_at: crate::db::now(),
                    seated: false,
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
    pub(super) fn seat(&self, ticket: &Ticket) -> Seat {
        let worker = self.uses_worker(ticket);
        let bonus = if worker { self.stack_bonus(ticket) } else { 0 };
        let take = worker.then(|| self.request(ticket, step_rank(ticket.state) + bonus));
        Seat {
            worker,
            take,
            bonus,
        }
    }

    /// Ask for what the ticket runs on: a worker slot of the daemon's
    /// machine, or with hosts the ticket's own host, or any one. The jobs
    /// that wait for a host have no batch to open: none of them is offered
    /// a host before the jobs of `dispatch` start, after every request.
    fn request(&self, ticket: &Ticket, rank: u32) -> Request {
        let sticky = match self.place(ticket) {
            Place::Local => {
                return Request::Local(self.slots.acquire(ticket.id, ticket.state, rank));
            }
            Place::Host(host) => Some(host),
            Place::Any => None,
        };
        Request::Host(self.host_queue.ask(ticket.clone(), rank, sticky))
    }

    /// Asked by a job at each state change: whether its ticket (with its
    /// stack `bonus`) should give its slot, or the `host` it holds, to a
    /// waiting job that outranks the new step. A yes is noted in `yielded`,
    /// so that the job is started again at once.
    fn outranked(
        self: &Arc<Self>,
        bonus: u32,
        yielded: &Arc<AtomicBool>,
        host: Option<&str>,
    ) -> Outranked {
        let slots = Arc::clone(&self.slots);
        let yielded = Arc::clone(yielded);
        let on_host = host.map(|host| (Arc::clone(self), host.to_owned()));
        Arc::new(move |state| {
            let rank = step_rank(state) + bonus;
            let outranked = match &on_host {
                Some((me, host)) => me.outranked_on(host, rank),
                None => slots.outranked(rank),
            };
            if outranked {
                yielded.store(true, Ordering::SeqCst);
            }
            outranked
        })
    }

    /// Whether a job that waits for `host`, and whose agents are signed in
    /// there, ranks above `rank`.
    fn outranked_on(&self, host: &str, rank: u32) -> bool {
        self.host_queue
            .outranked(host, rank, &|waiting| self.usable_by(waiting, host))
    }

    async fn work(self: Arc<Self>, ticket: Ticket, cancel: watch::Receiver<bool>, seat: Seat) {
        let id = ticket.id;
        let (worker, bonus) = (seat.worker, seat.bonus);
        let Some(slot) = Box::pin(self.sit(&ticket, seat, &cancel)).await else {
            self.done_with(id);
            return;
        };
        let yielded = Arc::new(AtomicBool::new(false));
        let outranked = worker.then(|| self.outranked(bonus, &yielded, slot.host()));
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
        // `stacked_on` holds the parents' numbers among the tickets of its
        // kind (`Kind::siblings`). A failed read only changes the order: the
        // ticket is ranked by its step.
        let parent = match self
            .svc()
            .store
            .dependents(&ticket.repo, &ticket.kind, ticket.number)
        {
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

    /// What the ticket runs on, once it has it. None when its job ends here:
    /// the ticket ended while it waited, or nothing could be had, and then the
    /// next poll starts it again.
    async fn sit(&self, ticket: &Ticket, seat: Seat, stop: &watch::Receiver<bool>) -> Option<Slot> {
        match Box::pin(self.seated_unless_ended(ticket, seat, stop.clone())).await {
            Ok(Some(slot)) => {
                if let Some(running) = lock(&self.running).get_mut(&ticket.id) {
                    running.seated = true;
                }
                return Some(slot);
            }
            Ok(None) => log(&format!(
                "{}: ended while it waited; it leaves the queue",
                ticket.reference()
            )),
            Err(e) => log(&format!("{}: no slot: {e:#}", ticket.reference())),
        }
        None
    }

    /// [`Self::seated`], or none once the ticket ended while it waited:
    /// dropping the wait takes the job out of the queue.
    async fn seated_unless_ended(
        &self,
        ticket: &Ticket,
        seat: Seat,
        mut stop: watch::Receiver<bool>,
    ) -> Result<Option<Slot>> {
        let mut seated = pin!(self.seated(ticket, seat));
        loop {
            tokio::select! {
                slot = &mut seated => return slot.map(Some),
                stopped = stop.changed() => if stopped.is_err() {
                    return seated.await.map(Some);
                },
            }
            // New guidance stops a job too: the ticket then keeps its place.
            if self.needs_no_slot(ticket) {
                return Ok(None);
            }
        }
    }

    /// Whether the ticket, as it is stored now, works no more. On a failed read
    /// it does: it is read again once it has its slot.
    fn needs_no_slot(&self, ticket: &Ticket) -> bool {
        match self.svc().store.get(ticket.id) {
            Ok(stored) => stored.is_none_or(|t| !t.state.needs_slot()),
            Err(e) => {
                log(&format!("{}: {e:#}", ticket.reference()));
                false
            }
        }
    }

    /// Wait for what `dispatch` asked for the ticket: a worker slot, or a
    /// host. A ticket that takes no worker waits for nothing.
    pub(super) async fn seated(&self, ticket: &Ticket, seat: Seat) -> Result<Slot> {
        Ok(match seat.take {
            Some(Request::Local(take)) => Slot {
                _local: self.take_slot(ticket, take).await,
                host: None,
            },
            Some(Request::Host(asked)) => Slot {
                _local: None,
                host: Some(self.take_host(ticket, asked).await?),
            },
            None => Slot::default(),
        })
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

    /// Wait for the host asked for in `dispatch`: the ticket's own, or any
    /// one where its agents are signed in, and tell the ticket's page why it
    /// waits. The free hosts go to the waiting jobs by rank, whichever of
    /// them offers. A ticket that had no host gets the one it reserved.
    async fn take_host(&self, ticket: &Ticket, mut asked: Asked) -> Result<Permit> {
        let hub = self.svc().hub.clone().context("hosts are not enabled")?;
        let mut told = false;
        loop {
            // Enabled before the offer, so that a host freed in between is
            // seen.
            let mut changed = pin!(hub.changed().notified());
            changed.as_mut().enable();
            self.host_queue
                .offer(&|waiting, sticky| self.reserve(&hub, waiting, sticky));
            if let Some(permit) = asked.taken() {
                return self.assigned(ticket, permit);
            }
            // A job that got a free host did not wait: say nothing.
            if !std::mem::replace(&mut told, true) {
                self.note_host_wait(ticket, &hub, &asked);
            }
            // Sign-ins change without the hub knowing: look again each poll.
            let again = self.svc().settings.daemon.poll_interval.0;
            tokio::select! {
                granted = asked.granted() => {
                    let permit = granted.context("the queue of the hosts let go of the job")?;
                    return self.assigned(ticket, permit);
                }
                () = &mut changed => {}
                () = tokio::time::sleep(again) => {}
            }
        }
    }

    /// The host kept for `ticket`, recorded as its own.
    fn assigned(&self, ticket: &Ticket, permit: Permit) -> Result<Permit> {
        self.assign_host(ticket.id, permit.host())?;
        Ok(permit)
    }

    /// Keep a slot of a host for `ticket`: on `sticky`, its own, or on any
    /// one where its agents are signed in. Each host runs as many tickets
    /// as its `slots` in the settings of the moment, so a reload applies to
    /// the next reservation.
    fn reserve(
        &self,
        hub: &Arc<crate::host::Hub>,
        ticket: &Ticket,
        sticky: Option<&str>,
    ) -> Option<Permit> {
        let svc = self.svc();
        let hosts = &svc.settings.daemon.hosts;
        hub.reserve(
            ticket.id,
            sticky,
            &|host| self.usable_by(ticket, host),
            &|host| hosts.slots(host),
        )
    }

    /// Log that the ticket waits for a host, and record it on its page with
    /// the tickets that hold the hosts and where it stands.
    fn note_host_wait(&self, ticket: &Ticket, hub: &crate::host::Hub, asked: &Asked) {
        let reference = ticket.reference();
        let host = ticket.host.as_deref();
        let which = host.map_or_else(|| "a host".to_owned(), |h| format!("host {h}"));
        let holders = self.host_holders(hub);
        let (position, waiting) = asked.standing().unwrap_or((1, 1));
        log(&format!(
            "{reference}: waiting for {which} ({position} of {waiting}; held by {})",
            holders.join(", ")
        ));
        // The event log is best effort.
        log_err(
            self.svc().store.event(
                ticket.id,
                "WAITING_FOR_SLOT",
                &json!({
                    "state": ticket.state,
                    "host": host,
                    "holders": holders,
                    "position": position,
                    "waiting": waiting,
                }),
            ),
            &format!("{reference}: cannot record WAITING_FOR_SLOT"),
        );
    }

    /// The tickets that hold a slot of a host, as `owner/name#N (state) on
    /// host`.
    fn host_holders(&self, hub: &crate::host::Hub) -> Vec<String> {
        // Only the log and the event name the holders: one that cannot be
        // read is named by its id.
        let held = hub
            .hosts()
            .into_iter()
            .flat_map(|h| h.tickets.into_iter().map(move |id| (id, h.name.clone())));
        held.map(|(id, host)| match self.svc().store.get(id) {
            Ok(Some(t)) => format!("{} ({}) on {host}", t.reference(), t.state),
            Ok(None) => format!("ticket {id} on {host}"),
            Err(e) => {
                log(&format!("ticket {id}: cannot read it: {e:#}"));
                format!("ticket {id} on {host}")
            }
        })
        .collect()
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
    pub(super) async fn drive(
        &self,
        ticket: Ticket,
        cancel: watch::Receiver<bool>,
        worker: bool,
        outranked: Option<Outranked>,
    ) -> Result<crate::ticket::State> {
        let id = ticket.id;
        // The job keeps the services it starts with, settings and all.
        // With a host, the workspace routes through the hub.
        let svc = match svc_for_ticket(&self.svc(), &ticket) {
            Ok(svc) => svc,
            Err(e) if e.is::<HostGone>() => return Err(self.waiting_for_host(id, e)),
            Err(e) => return Err(e),
        };
        // Boxed, and built outside this future: a job is large, and this
        // future holds two.
        let mut job = new_job(&svc, ticket, Some(cancel), Some(worker), outranked)?;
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
            let mut fresh = new_job(&svc, stored, None, None, None)?;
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
    /// Whether `dispatch` may start the ticket now: it has work to do, is
    /// not running, resting after an error or being cleaned, and its
    /// project lets it run.
    fn startable(&self, ticket: &Ticket) -> bool {
        if !ticket.state.needs_slot()
            || self.is_running(ticket.id)
            || self.resting(ticket.id)
            || self.cleaning(ticket.id)
        {
            return false;
        }
        let svc = self.svc();
        let project = svc.settings.project(&ticket.repo);
        !project.is_some_and(|p| !self.can_run(p, ticket))
    }

    /// Whether the ticket's build output is being freed: it starts at the
    /// next poll after, so that it does not build under the clean.
    fn cleaning(&self, id: i64) -> bool {
        lock(&self.svc().cleaning).contains(&id)
    }

    pub(super) fn resting(&self, id: i64) -> bool {
        lock(&self.errors)
            .get(&id)
            .and_then(|e| e.retry_at)
            .is_some_and(|at| Instant::now() < at)
    }
}

impl Slot {
    /// The host the ticket holds, if it holds one.
    pub(super) fn host(&self) -> Option<&str> {
        self.host.as_ref().map(Permit::host)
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

/// A `Services` whose workspace routes through the host, when the ticket
/// has one. An offline host is `HostGone`.
fn svc_for_ticket(svc: &Arc<Services>, ticket: &Ticket) -> Result<Arc<Services>> {
    svc.for_ticket(ticket, crate::lifecycle::HOST_WAIT)
}
