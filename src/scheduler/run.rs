//! Running tickets on the worker slots.

use super::{
    OFFLINE_GROWTH, Scheduler,
    host_queue::Asked,
    hosts::Place,
    lock, log, log_err,
    slots::{self, SlotGuard, Take, Waiting, ticket_rank},
};
use crate::{
    changes::Notice,
    db::Conflict,
    host::hub::Permit,
    lifecycle::{Job, Outranked, Services, UsageLimited, Yield},
    process::{is_out_of_time, is_unreachable},
    settings::slot_capacity,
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
    time::Duration,
};
use tokio::sync::watch;

/// What stops a ticket without its fault after a failed run.
enum Wait {
    /// One of its agents is signed out.
    SignIn,
    /// Its host went away, as this error says.
    Host(anyhow::Error),
}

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

/// The ticket event of a job that waits for a worker slot. It is no activity
/// on the ticket: the build output of a ticket that only waits can be freed
/// (see [`crate::cleanup::free_build`]).
pub(crate) const WAITING_FOR_SLOT: &str = "WAITING_FOR_SLOT";

/// How often a job that got its slot checks whether the clean of its build
/// output is over.
const CLEAN_POLL: Duration = Duration::from_millis(200);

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
        // Before the requests, so that they meet the settings of the moment.
        self.resize();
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
                },
            );
            let seat = self.seat(&ticket);
            start.push((ticket, cancel, seat));
        }
        // Closing the batch hands out the free slots by rank.
        drop(batch);
        // After the tickets were asked whether they wait: a limit that was over
        // for one of them is over here too, however close the reset is.
        log_err(self.lift_limits(), "cannot update the usage limits");
        self.start(start);
        Ok(())
    }

    /// Start the jobs of a batch, and tell the open web pages which of their
    /// tickets wait.
    fn start(self: &Arc<Self>, jobs: Vec<(Ticket, watch::Receiver<bool>, Seat)>) {
        if !jobs.is_empty() {
            self.tell_queue();
        }
        for (ticket, cancel, seat) in jobs {
            let me = Arc::clone(self);
            tokio::spawn(async move { Box::pin(me.work(ticket, cancel, seat)).await });
        }
    }

    /// Whether the ticket takes a slot, and its request for one (inside
    /// the open batch) when it does.
    pub(super) fn seat(&self, ticket: &Ticket) -> Seat {
        let worker = self.uses_worker(ticket);
        let bonus = if worker { self.stack_bonus(ticket) } else { 0 };
        let take = worker.then(|| self.request(ticket, ticket_rank(ticket) + bonus));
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
                let request = slots::Request {
                    id: ticket.id,
                    state: ticket.state,
                    rank,
                    resident: self.tied_here(ticket),
                };
                return Request::Local(self.slots.acquire(request));
            }
            Place::Host(host) => Some(host),
            Place::Any => None,
        };
        Request::Host(self.host_queue.ask(ticket.clone(), rank, sticky))
    }

    /// Asked by a job at each state change: whether its ticket (with its
    /// stack `bonus`) should give its slot, or the `host` it holds, to a
    /// waiting job that outranks the new step. A yes is noted in `yielded`,
    /// so that the job is started again at once. While the daemon is
    /// paused every job gives up what it holds at its next step, and waits.
    pub(super) fn outranked(
        self: &Arc<Self>,
        bonus: u32,
        yielded: &Arc<AtomicBool>,
        host: Option<&str>,
    ) -> Outranked {
        let me = Arc::clone(self);
        let yielded = Arc::clone(yielded);
        let host = host.map(str::to_owned);
        Arc::new(move |ticket| {
            let rank = ticket_rank(ticket) + bonus;
            // From the settings of the moment: the slots learn of a pause
            // only at the next dispatch.
            let why = if me.svc().settings.daemon.paused {
                Some(Yield::Paused)
            } else {
                let outranked = match &host {
                    Some(host) => me.outranked_on(host, rank),
                    None => me.slots.outranked(rank),
                };
                outranked.then_some(Yield::Outranked)
            };
            if why.is_some() {
                yielded.store(true, Ordering::SeqCst);
            }
            why
        })
    }

    /// Whether a job that waits for `host`, and whose agents are signed in
    /// there, ranks above `rank`, and would get the host if the ticket that
    /// asks let go of its slot. A host over its `slots` after a reload
    /// lowered them would still be full: its tickets keep their slots
    /// rather than give them up one by one for nothing. A host at 0 slots
    /// keeps one for the tickets tied to it, so only those count there.
    pub(super) fn outranked_on(&self, host: &str, rank: u32) -> bool {
        let svc = self.svc();
        let Some(hub) = &svc.hub else { return false };
        let slots = svc.settings.daemon.hosts.slots(host);
        let freed = hub.held(host) <= slot_capacity(slots, true);
        let takes = |waiting: &Ticket| {
            (slots > 0 || waiting.host() == Some(host)) && self.usable_by(waiting, host)
        };
        freed && self.host_queue.outranked(host, rank, &takes)
    }

    async fn work(self: Arc<Self>, ticket: Ticket, cancel: watch::Receiver<bool>, seat: Seat) {
        let id = ticket.id;
        let (worker, bonus) = (seat.worker, seat.bonus);
        let Some(slot) = Box::pin(self.seated_or_done(&ticket, seat, cancel.clone())).await else {
            return;
        };
        // The queue let go of a job that takes a worker without giving it
        // one: the machine it waited for takes no new ticket any more, or the
        // daemon's machine takes them again. Dispatched again, it waits in
        // the right place.
        let moved = worker && !slot.held();
        // The build output of a ticket that waited may be being freed: build
        // nothing under the clean, and keep the slot meanwhile.
        if slot.held() {
            self.until_cleaned(id, cancel.clone()).await;
        }
        let yielded = Arc::new(AtomicBool::new(false));
        let outranked = worker.then(|| self.outranked(bonus, &yielded, slot.host()));
        // The ticket may have waited for the slot for a long time; work on
        // it as it is now, not as it was when it was dispatched. The ticket
        // that had the slot may have hit the usage limit this one needs too.
        match self.svc().store.get(id) {
            Ok(Some(current))
                if current.state.needs_slot()
                    && slot.held() == worker
                    && self.uses_worker(&current) == worker
                    && !self.waits_for_limit(&current) =>
            {
                Box::pin(self.run_ticket(current, cancel, worker, outranked)).await;
            }
            Ok(_) => {}
            Err(e) => log(&format!("{}: {e:#}", ticket.reference())),
        }
        // The slot goes to the next waiting job before this ticket asks for
        // one again.
        drop(slot);
        // A rest after an error is not in the ticket's row, and neither is that
        // a limit stopped it, which shows once the ticket has no slot.
        self.svc().tell_ticket(id);
        self.done_with(id);
        self.hand_over(&ticket, worker, yielded.load(Ordering::SeqCst) || moved);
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
        // `stacked_on` holds the parents' numbers, of any kind but a fork
        // issue's (`Store::dependents`). A failed read only changes the
        // order: the ticket is ranked by its step.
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

    /// `seated`, or None when the wait failed: the job is then done, and the
    /// next poll starts the ticket again.
    async fn seated_or_done(
        &self,
        ticket: &Ticket,
        seat: Seat,
        stop: watch::Receiver<bool>,
    ) -> Option<Slot> {
        match self.seated(ticket, seat, stop).await {
            Ok(slot) => Some(slot),
            Err(e) => {
                log(&format!("{}: no slot: {e:#}", ticket.reference()));
                self.done_with(ticket.id);
                None
            }
        }
    }

    /// Wait for what `dispatch` asked for the ticket: a worker slot, or a
    /// host. A ticket that takes no worker waits for nothing.
    pub(super) async fn seated(
        &self,
        ticket: &Ticket,
        seat: Seat,
        stop: watch::Receiver<bool>,
    ) -> Result<Slot> {
        Ok(match seat.take {
            Some(Request::Local(take)) => Slot {
                _local: self.leave_queue(ticket, take, stop).await,
                host: None,
            },
            Some(Request::Host(asked)) => Slot {
                _local: None,
                host: self.take_host(ticket, asked, stop).await?,
            },
            None => Slot::default(),
        })
    }

    /// `take_slot`, and tell the open web pages that the ticket left the queue
    /// and those behind it moved up.
    async fn leave_queue(
        &self,
        ticket: &Ticket,
        take: Take,
        stop: watch::Receiver<bool>,
    ) -> Option<SlotGuard> {
        let slot = self.take_slot(ticket, take, stop).await;
        self.tell_place(ticket.id);
        self.tell_queue();
        slot
    }

    /// Wait for the worker slot asked for in `dispatch`, and tell the
    /// ticket's page why it waits. None when the ticket is cancelled while it
    /// waits, or when the queue lets go of it because the daemon's machine
    /// went to 0 slots and the ticket is not resident there (`Slots::set`):
    /// it leaves the queue, and `work` dispatches it again.
    async fn take_slot(
        &self,
        ticket: &Ticket,
        take: Take,
        mut stop: watch::Receiver<bool>,
    ) -> Option<SlotGuard> {
        let pending = match take {
            Take::Now(slot) => return Some(slot),
            Take::Wait(pending) => pending,
        };
        // A job of a batch that got a free slot did not wait: say nothing.
        if let Some(waiting) = pending.waiting().await {
            self.note_wait(ticket, &waiting);
        }
        let granted = pending.granted();
        tokio::pin!(granted);
        loop {
            tokio::select! {
                slot = &mut granted => return slot,
                stopped = stop.changed() => if stopped.is_err() {
                    return granted.await;
                },
            }
            // New guidance stops a job too: the ticket then keeps its place.
            if self.needs_no_slot(ticket) {
                return None;
            }
        }
    }

    /// Tell the open web pages where each waiting ticket stands now.
    fn tell_queue(&self) {
        for id in self.slots.queue() {
            self.tell_place(id);
        }
    }

    /// Tell the open web pages that the place of ticket `id` in the queue for a
    /// slot changed. Its run shows it too.
    fn tell_place(&self, id: i64) {
        let svc = self.svc();
        svc.tell_ticket(id);
        match svc.store.active_run(id) {
            Ok(Some(run)) => {
                let notice = Notice::Run {
                    id: run.id,
                    ticket: id,
                };
                svc.store.changes().publish(notice);
            }
            Ok(None) => {}
            // Only the run's page misses it.
            Err(e) => log(&format!("ticket {id}: cannot read its run: {e:#}")),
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

    /// Log that the ticket waits for a slot, and record it on its page with
    /// who holds the slots, where it stands, and whether the daemon is
    /// paused, which a wait with no holder means.
    fn note_wait(&self, ticket: &Ticket, waiting: &Waiting) {
        let reference = ticket.reference();
        let holders = self.slot_holders(&waiting.holders);
        let paused = self.svc().settings.daemon.paused;
        log(&format!(
            "{reference}: waiting for a worker slot ({} of {}; held by {}){}",
            waiting.position,
            waiting.waiting,
            holders.join(", "),
            paused_note(paused)
        ));
        // The event log is best effort.
        log_err(
            self.svc().store.event(
                ticket.id,
                WAITING_FOR_SLOT,
                &with_paused(
                    json!({
                        "state": ticket.state,
                        "holders": holders,
                        "position": waiting.position,
                        "waiting": waiting.waiting,
                    }),
                    paused,
                ),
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
    ///
    /// The wait ends without a host when the ticket's own host goes away or
    /// the job is told to stop (a merged pull request, a closed issue, a
    /// cancel): the ticket then leaves `running`, so that the main loop can
    /// finish or cancel it while its host is away. Neither is the ticket's
    /// fault, and no error is counted; the next poll starts it again.
    ///
    /// None when a ticket that has no host yet would now run on the daemon's
    /// machine (its `max_parallel` went up from 0, and no host can take the
    /// ticket): it leaves the queue to be dispatched there.
    async fn take_host(
        &self,
        ticket: &Ticket,
        mut asked: Asked,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<Option<Permit>> {
        let hub = self.svc().hub.clone().context("hosts are not enabled")?;
        let mut told = false;
        loop {
            still_wanted(ticket, &hub, &cancel)?;
            if ticket.host().is_none() && self.place(ticket) == Place::Local {
                return Ok(None);
            }
            // Enabled before the offer, so that a host freed in between is
            // seen.
            let mut changed = pin!(hub.changed().notified());
            changed.as_mut().enable();
            self.host_queue
                .offer(&|waiting, sticky| self.reserve(&hub, waiting, sticky));
            if let Some(permit) = asked.taken() {
                return self.assigned(ticket, permit).map(Some);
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
                    return self.assigned(ticket, permit).map(Some);
                }
                () = &mut changed => {}
                () = tokio::time::sleep(again) => {}
                () = stopped(&mut cancel) => {}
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
    /// the next reservation. None while the daemon is paused.
    fn reserve(
        &self,
        hub: &Arc<crate::host::Hub>,
        ticket: &Ticket,
        sticky: Option<&str>,
    ) -> Option<Permit> {
        let svc = self.svc();
        if svc.settings.daemon.paused {
            return None;
        }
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
        let host = ticket.host();
        let which = host.map_or_else(|| "a host".to_owned(), |h| format!("host {h}"));
        let holders = self.host_holders(hub);
        let (position, waiting) = asked.standing().unwrap_or((1, 1));
        let paused = self.svc().settings.daemon.paused;
        log(&format!(
            "{reference}: waiting for {which} ({position} of {waiting}; held by {}){}",
            holders.join(", "),
            paused_note(paused)
        ));
        // The event log is best effort.
        log_err(
            self.svc().store.event(
                ticket.id,
                "WAITING_FOR_SLOT",
                &with_paused(
                    json!({
                        "state": ticket.state,
                        "host": host,
                        "holders": holders,
                        "position": position,
                        "waiting": waiting,
                    }),
                    paused,
                ),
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
            if ticket.host().is_some() || !ticket.state.needs_slot() {
                return Ok(());
            }
            ticket.set_host(Some(host));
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
        let began = crate::db::now();
        // The job keeps the services it starts with, settings and all.
        // With a host, the workspace routes through the hub.
        let found = svc_for_ticket(&self.svc(), &ticket);
        let svc = found.map_err(|e| self.when_gone(id, e))?;
        let had = svc.forget_stop(&ticket)?;
        // Boxed, and built outside this future: a job is large, and this
        // future holds two.
        let mut job = new_job(&svc, ticket, Some(cancel), Some(worker), outranked)?;
        let Err(error) = Box::pin(job.drive()).await else {
            return Ok(job.into_ticket().state);
        };
        // Neither is a usage limit the ticket's fault: the ticket waits for the
        // reset, with its errors in a row as they were.
        if let Some(limited) = error.downcast_ref::<UsageLimited>() {
            svc.stop_at_limit(id, limited, had);
            return Err(error);
        }
        // A host that went away is not the ticket's fault either: it waits
        // for the host, and asking the same host again would only wait more.
        if error.is::<HostGone>() {
            return Err(self.when_gone(id, error));
        }
        // An agent signed out mid-run is not the ticket's fault: do not count
        // the error, and start the ticket again once the agent is signed in.
        match Box::pin(self.sign_in_wait(job.ticket(), &error)).await? {
            Some(Wait::SignIn) => {
                return Err(error.context("the agent is not signed in; the ticket waits for it"));
            }
            Some(Wait::Host(gone)) => return Err(self.waiting_for_host(id, gone)),
            None => {}
        }
        if !self.rests_after(&svc, id, &error, &began).await? {
            Box::pin(self.give_up(&svc, job.into_ticket(), &error)).await?;
        }
        Err(error)
    }

    /// Whether the ticket waits for an agent or a host that went away, which
    /// is not its fault, after `error`. A wait for a sign-in is recorded.
    async fn sign_in_wait(&self, ticket: &Ticket, error: &anyhow::Error) -> Result<Option<Wait>> {
        let id = ticket.id;
        match self.signed_out(ticket).await {
            Ok(None) => {}
            Ok(Some(agent)) => {
                let payload = json!({ "agent": agent, "error": format!("{error:#}") });
                self.svc()
                    .store
                    .event(id, "WAITING_FOR_SIGN_IN", &payload)?;
                return Ok(Some(Wait::SignIn));
            }
            Err(e) if e.is::<HostGone>() => return Ok(Some(Wait::Host(e))),
            // The check failed: go on as if the agent were signed in.
            Err(e) => log(&format!("ticket {id}: cannot check the sign-in: {e:#}")),
        }
        Ok(None)
    }

    /// `error`, and when it says that the ticket's host is gone, recorded as
    /// a wait for it ([`Self::waiting_for_host`]).
    fn when_gone(&self, id: i64, error: anyhow::Error) -> anyhow::Error {
        if error.is::<HostGone>() {
            return self.waiting_for_host(id, error);
        }
        error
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

    /// Block `ticket`, whose pauses are used up, with its last `error`.
    async fn give_up(&self, svc: &Services, ticket: Ticket, error: &anyhow::Error) -> Result<()> {
        let id = ticket.id;
        // Start from the stored ticket: the job may have saved progress.
        let stored = self.svc().store.get(id)?.unwrap_or(ticket);
        let mut fresh = new_job(svc, stored, None, None, None)?;
        Box::pin(fresh.fail(error)).await?;
        lock(&self.errors).remove(&id);
        Ok(())
    }

    /// Let the ticket rest after `error`. False when it had its share of errors
    /// and should be blocked, which one from no connection never does.
    async fn rests_after(
        &self,
        svc: &Services,
        id: i64,
        error: &anyhow::Error,
        began: &str,
    ) -> Result<bool> {
        if self.offline(svc, error).await {
            self.rest_offline(id, error, began)?;
            return Ok(true);
        }
        Ok(self.count_error(id, error, began)?.is_some())
    }

    /// Whether `error` came from no connection rather than from the ticket.
    /// An agent CLI does not say so in a way that can be told apart, so after
    /// any other error GitHub is asked, with one call, whether it is there. The
    /// same goes for a call that ran out of time: it is the network only when
    /// this small one gets no answer in time either.
    async fn offline(&self, svc: &Services, error: &anyhow::Error) -> bool {
        is_unreachable(error)
            || svc
                .forge
                .login()
                .await
                .is_err_and(|probe| is_unreachable(&probe) || is_out_of_time(&probe))
    }

    /// Let the ticket rest after an error from no connection, for as long as
    /// `OFFLINE_PAUSE` says. The event is recorded while the pause still grows:
    /// a long outage does not fill the ticket's page.
    fn rest_offline(&self, id: i64, error: &anyhow::Error, began: &str) -> Result<()> {
        let (count, pause) =
            lock(&self.errors)
                .entry(id)
                .or_default()
                .add_offline(error, began, self.offline_pause);
        let retry_in = pause.as_secs();
        if let Some(ticket) = self.svc().store.get(id)? {
            log(&format!(
                "{}: no connection ({count} in a row); trying again in {retry_in}s",
                ticket.reference()
            ));
        }
        if count > 1 && 2_u32.saturating_pow(count - 2) >= OFFLINE_GROWTH {
            return Ok(());
        }
        self.svc().store.event(
            id,
            "ERROR",
            &json!({
                "error": format!("{error:#}"),
                "count": count,
                "retry_in_secs": retry_in,
                "offline": true,
            }),
        )
    }

    /// Count one more error in a row for the ticket, of the try that `began`
    /// then, record it, and set when the ticket runs again. Returns that pause,
    /// or none when the pauses are used up and the ticket should be blocked.
    fn count_error(&self, id: i64, error: &anyhow::Error, began: &str) -> Result<Option<Duration>> {
        let (count, pause) =
            lock(&self.errors)
                .entry(id)
                .or_default()
                .add(error, began, &self.retry_pauses);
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
        !project.is_some_and(|p| !self.can_run(p, ticket)) && !self.waits_for_limit(ticket)
    }

    /// Whether the ticket's build output is being freed: `dispatch` starts
    /// it at the next poll after, and a job that got its slot meanwhile waits
    /// in [`Self::until_cleaned`], so that it does not build under the clean.
    fn cleaning(&self, id: i64) -> bool {
        lock(&self.svc().cleaning).contains(&id)
    }

    /// Wait, holding the slot, while the ticket's build output is being
    /// freed; a cancel ends the wait early. The clean claims the ticket before
    /// it reads the queue, and the queue grants the slot before this reads the
    /// claim, each under a lock: one side always sees the other.
    async fn until_cleaned(&self, id: i64, mut stop: watch::Receiver<bool>) {
        while self.cleaning(id) && !*stop.borrow() {
            tokio::select! {
                () = tokio::time::sleep(CLEAN_POLL) => {}
                changed = stop.changed() => if changed.is_err() {
                    // Nobody can cancel the job any more: wait the clean out.
                    while self.cleaning(id) {
                        tokio::time::sleep(CLEAN_POLL).await;
                    }
                    return;
                },
            }
        }
    }
}

impl Slot {
    /// Whether it holds a worker slot or a host: a ticket cancelled while it
    /// waited for its slot holds neither.
    pub(super) const fn held(&self) -> bool {
        self._local.is_some() || self.host.is_some()
    }

    /// The host the ticket holds, if it holds one.
    pub(super) fn host(&self) -> Option<&str> {
        self.host.as_ref().map(Permit::host)
    }
}

/// What the log of a wait adds while the daemon is `paused`.
const fn paused_note(paused: bool) -> &'static str {
    if paused { "; the daemon is paused" } else { "" }
}

/// A wait's event, with `paused: true` when the daemon is paused: the
/// ticket's page then says why nothing holds the slot it waits for.
fn with_paused(mut payload: serde_json::Value, paused: bool) -> serde_json::Value {
    if paused {
        payload["paused"] = json!(true);
    }
    payload
}

/// Whether a job that waits for a host should go on waiting: not when the
/// ticket's own host is offline (`HostGone`), nor when it is told to stop.
fn still_wanted(
    ticket: &Ticket,
    hub: &crate::host::Hub,
    cancel: &watch::Receiver<bool>,
) -> Result<()> {
    if let Some(host) = ticket.host()
        && !hub.online(host)
    {
        return Err(HostGone(format!("{host}: offline")).into());
    }
    if *cancel.borrow() {
        anyhow::bail!("stopped while waiting for a host");
    }
    Ok(())
}

/// Until the job is told to stop. Without a sender nobody can stop it, and
/// this never ends.
async fn stopped(cancel: &mut watch::Receiver<bool>) {
    if cancel.changed().await.is_err() {
        std::future::pending::<()>().await;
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
