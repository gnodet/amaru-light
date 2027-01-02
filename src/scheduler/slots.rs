//! The worker slots, served by step rather than by arrival.
//!
//! A job that needs a worker slot and finds none free waits in a queue.
//! When a slot frees, it goes to the waiting job with the highest rank: the
//! step its ticket was in when it was dispatched ([`step_rank`]), one more
//! for a stack parent. Work that is not at its checks yet gains one for each
//! [`AGEING`] it has waited, up to the rank of the checks: an old ticket goes
//! before the younger ones, never before one at its checks or further. Ties go to
//! the ticket nearer done, then by arrival.
//!
//! At 0 slots (`max_parallel: 0`) the daemon's machine takes no new ticket,
//! but keeps one slot for the tickets whose worktree is already here
//! ([`slot_capacity`]): they finish, one at a time. While paused, no slot is
//! handed out at all.

use super::lock;
use crate::{
    settings::slot_capacity,
    ticket::{State, Ticket},
};
use serde::Serialize;
use std::{
    cmp::Reverse,
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Notify, oneshot},
    time::Instant,
};

/// A waiting job gains one rank for each of these it waits, up to [`AGED`].
pub(super) const AGEING: Duration = Duration::from_secs(20 * 60);

/// The highest rank that waiting gives. Tickets of a long backlog all get old;
/// without a limit they would keep nearly finished work waiting for hours.
const AGED: u32 = step_rank(State::Checking);

/// How close a ticket in `state` is to done: a higher rank gets a free slot
/// first. Nearly finished work, often awaited by a person, goes before
/// work that has not started.
pub(super) const fn step_rank(state: State) -> u32 {
    match state {
        State::Publishing => 8,
        State::AddressingReview => 7,
        State::SelfReview => 6,
        State::Checking => 5,
        State::Implementing => 4,
        State::Analyzing | State::Planning => 3,
        State::Preparing => 2,
        State::Queued => 1,
        _ => 0,
    }
}

/// The rank of the step `ticket` is at. Checks that run again because the
/// branch changed since (`Ticket::recheck`) rank as a publish, which is the step
/// that mostly owes them: a ticket on its way to the push keeps its place.
pub(super) const fn ticket_rank(ticket: &Ticket) -> u32 {
    match ticket.state {
        State::Checking if ticket.recheck.is_due() => step_rank(State::Publishing),
        state => step_rank(state),
    }
}

/// The worker slots: who holds them, and who waits for one. The services
/// carry them, so the web page shows who waits.
#[derive(Debug)]
pub(crate) struct Slots {
    inner: Mutex<Inner>,
    /// Told when a batch closes, for jobs that wait to know where they
    /// stand.
    closed: Notify,
}

#[derive(Debug)]
struct Inner {
    /// `max_parallel`: 0 keeps one slot for resident requests only.
    capacity: usize,
    /// No slot is handed out while paused.
    paused: bool,
    /// The holders by the sequence number of their request: ticket id, and
    /// the state it took the slot in.
    holders: HashMap<u64, (i64, State)>,
    /// A few dozen at most: a linear scan picks the next one.
    waiting: Vec<Waiter>,
    seq: u64,
    /// Open batches: while one is open, requests queue up and no slot is
    /// handed out, so that a batch is served by rank, not by arrival.
    batches: usize,
    /// The tickets that got a slot, in order.
    #[cfg(test)]
    granted: Vec<i64>,
}

#[derive(Debug)]
struct Waiter {
    id: i64,
    /// Whether the ticket's worktree is on the daemon's machine already.
    resident: bool,
    state: State,
    rank: u32,
    since: Instant,
    seq: u64,
    grant: oneshot::Sender<()>,
}

impl Waiter {
    /// The rank now, ageing included, and what decides between equal ones.
    /// Many reach the limit: the one nearest done goes first among them.
    fn rank_at(&self, now: Instant) -> (u64, u32, Reverse<u64>) {
        let own = u64::from(self.rank);
        let waited = now.saturating_duration_since(self.since).as_secs() / AGEING.as_secs();
        let aged = (own + waited).min(u64::from(AGED));
        (own.max(aged), self.rank, Reverse(self.seq))
    }
}

/// Where a waiting job stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Waiting {
    /// The tickets that hold a slot, and the state they took it in (they
    /// may have moved on since).
    pub holders: Vec<(i64, State)>,
    /// The job's place in the queue, from 1.
    pub position: usize,
    /// How many jobs wait, this one included.
    pub waiting: usize,
}

/// A ticket's place in the queue for a slot, as the web page shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Place {
    /// From 1: the one that gets the next free slot.
    pub position: usize,
    /// How many tickets wait, this one included.
    pub waiting: usize,
}

/// A request for a slot: ticket `id`, dispatched in `state`, at `rank` (see
/// [`ticket_rank`]). It is `resident` when the ticket's worktree is on the
/// daemon's machine already, which a machine at 0 slots still serves.
#[derive(Debug, Clone, Copy)]
pub(super) struct Request {
    pub id: i64,
    pub state: State,
    pub rank: u32,
    pub resident: bool,
}

/// The answer to a request for a slot.
pub(super) enum Take {
    /// A slot was free.
    Now(SlotGuard),
    /// The job waits: in a batch, or because every slot is held.
    Wait(Pending),
}

/// An open batch of requests; closing it (dropping) hands out the free
/// slots by rank.
#[derive(Debug)]
pub(super) struct Batch {
    slots: Arc<Slots>,
}

impl Drop for Batch {
    fn drop(&mut self) {
        {
            let mut inner = lock(&self.slots.inner);
            inner.batches = inner.batches.saturating_sub(1);
            inner.grant_next();
        }
        self.slots.closed.notify_waiters();
    }
}

/// A held slot; dropping it frees the slot for the next waiting job.
#[derive(Debug)]
pub(super) struct SlotGuard {
    slots: Arc<Slots>,
    seq: u64,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut inner = lock(&self.slots.inner);
        inner.holders.remove(&self.seq);
        inner.grant_next();
    }
}

/// A job waiting for a slot. Dropping it leaves the queue, and gives back
/// a slot granted in the meantime.
#[derive(Debug)]
pub(super) struct Pending {
    slots: Arc<Slots>,
    seq: u64,
    grant: Option<oneshot::Receiver<()>>,
}

impl Pending {
    /// Where the job stands once no batch is open, or None if it has its
    /// slot by then. Inside a batch every request queues, even one that
    /// gets a free slot when the batch closes: asking before would report
    /// a wait that never happens.
    pub async fn waiting(&self) -> Option<Waiting> {
        loop {
            let closed = self.slots.closed.notified();
            tokio::pin!(closed);
            // Registered before the check, so a batch closing in between
            // still wakes this job.
            closed.as_mut().enable();
            {
                let inner = lock(&self.slots.inner);
                if inner.batches == 0 {
                    return inner.standing(self.seq);
                }
            }
            closed.await;
        }
    }

    /// Where the job stands right now, batch or not.
    #[cfg(test)]
    pub fn position(&self) -> Option<Waiting> {
        lock(&self.slots.inner).standing(self.seq)
    }

    /// Wait until the slot is granted. None when the queue let go of the job
    /// without a slot: [`Slots::set`] does so at 0 slots for a ticket that is
    /// not resident, which then waits for a host instead.
    pub async fn granted(mut self) -> Option<SlotGuard> {
        let grant = self.grant.take()?;
        let granted = grant.await.is_ok();
        let seq = self.seq;
        let slots = Arc::clone(&self.slots);
        // The slot is the guard's now: the drop below must not free it.
        self.seq = u64::MAX;
        granted.then_some(SlotGuard { slots, seq })
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if self.seq == u64::MAX {
            return;
        }
        let mut inner = lock(&self.slots.inner);
        inner.waiting.retain(|w| w.seq != self.seq);
        if inner.holders.remove(&self.seq).is_some() {
            inner.grant_next();
        }
    }
}

impl Inner {
    /// Hand free slots to the waiting jobs with the highest rank.
    fn grant_next(&mut self) {
        if self.batches > 0 {
            return;
        }
        let now = Instant::now();
        loop {
            // At 0 only resident waiters may take the one slot, so a new
            // ticket never holds up one that is already here.
            let Some(best) = self
                .waiting
                .iter()
                .enumerate()
                .filter(|(_, w)| self.has_room(w.resident))
                .max_by_key(|(_, w)| w.rank_at(now))
                .map(|(i, _)| i)
            else {
                return;
            };
            let waiter = self.waiting.swap_remove(best);
            // A waiter whose job is gone takes nothing: try the next one.
            if waiter.grant.send(()).is_ok() {
                self.holders.insert(waiter.seq, (waiter.id, waiter.state));
                #[cfg(test)]
                self.granted.push(waiter.id);
            }
        }
    }

    /// Whether a request, `resident` or not, may take a slot now.
    fn has_room(&self, resident: bool) -> bool {
        !self.paused && self.holders.len() < slot_capacity(self.capacity, resident)
    }

    /// How many slots a request, `resident` or not, finds free now.
    fn free_for(&self, resident: bool) -> usize {
        if self.paused {
            return 0;
        }
        slot_capacity(self.capacity, resident).saturating_sub(self.holders.len())
    }

    /// Put a job in the queue, and give back its grant to wait on.
    fn enqueue(&mut self, request: Request, seq: u64) -> oneshot::Receiver<()> {
        let (grant, granted) = oneshot::channel();
        let Request {
            id,
            state,
            rank,
            resident,
        } = request;
        self.waiting.push(Waiter {
            id,
            resident,
            state,
            rank,
            since: Instant::now(),
            seq,
            grant,
        });
        granted
    }

    /// Where the waiting job `seq` stands, or None if it does not wait.
    fn standing(&self, seq: u64) -> Option<Waiting> {
        let now = Instant::now();
        let mine = self.waiting.iter().find(|w| w.seq == seq)?.rank_at(now);
        let ahead = self
            .waiting
            .iter()
            .filter(|w| w.rank_at(now) > mine)
            .count();
        Some(Waiting {
            holders: self.holders(),
            position: ahead + 1,
            waiting: self.waiting.len(),
        })
    }

    fn holders(&self) -> Vec<(i64, State)> {
        let mut all: Vec<_> = self.holders.iter().map(|(s, h)| (*s, *h)).collect();
        all.sort_unstable_by_key(|(s, _)| *s);
        all.into_iter().map(|(_, h)| h).collect()
    }
}

/// Set to 0, until the scheduler sets how many there are: no slot for a new
/// ticket, one for a resident one (see [`slot_capacity`]).
impl Default for Slots {
    fn default() -> Self {
        Self::new(0)
    }
}

impl Slots {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                capacity,
                paused: false,
                holders: HashMap::new(),
                waiting: Vec::new(),
                seq: 0,
                batches: 0,
                #[cfg(test)]
                granted: Vec::new(),
            }),
            closed: Notify::new(),
        }
    }

    /// Ask for a slot (see [`Request`]).
    pub(super) fn acquire(self: &Arc<Self>, request: Request) -> Take {
        let mut inner = lock(&self.inner);
        inner.seq += 1;
        let seq = inner.seq;
        // Outside a batch, free slots are always handed out at once, so a
        // free slot means that nobody waits who could take it.
        if inner.batches == 0 && inner.has_room(request.resident) {
            inner.holders.insert(seq, (request.id, request.state));
            #[cfg(test)]
            inner.granted.push(request.id);
            return Take::Now(SlotGuard {
                slots: Arc::clone(self),
                seq,
            });
        }
        let grant = inner.enqueue(request, seq);
        Take::Wait(Pending {
            slots: Arc::clone(self),
            seq,
            grant: Some(grant),
        })
    }

    /// Open a batch: the requests made until it closes are served by rank,
    /// even those that find a free slot.
    pub(super) fn batch(self: &Arc<Self>) -> Batch {
        lock(&self.inner).batches += 1;
        Batch {
            slots: Arc::clone(self),
        }
    }

    /// Whether a waiting job's own step ranks above `rank`: a holder entering
    /// a step of that rank should give its slot to it. The time a job waited
    /// does not count here: it only orders the waiting jobs when a slot
    /// frees. Otherwise a backlog of new tickets, once old enough, would take
    /// the slot from each ticket right before its checks. At 0 slots only a
    /// resident waiter counts: a new one could not take the slot. A pause
    /// is not asked here: the scheduler reads it from the settings of the
    /// moment, and the job says which of the two made it stop.
    pub fn outranked(&self, rank: u32) -> bool {
        let inner = lock(&self.inner);
        inner
            .waiting
            .iter()
            .any(|w| w.rank > rank && slot_capacity(inner.capacity, w.resident) > 0)
    }

    /// Where ticket `id` stands in the queue; `None` when it does not wait, or
    /// gets a free slot as soon as the open batch closes.
    pub fn place(&self, id: i64) -> Option<Place> {
        let inner = lock(&self.inner);
        let me = inner.waiting.iter().find(|w| w.id == id)?;
        let (seq, resident) = (me.seq, me.resident);
        let Waiting {
            position, waiting, ..
        } = inner.standing(seq)?;
        let free = inner.free_for(resident);
        let position = position.checked_sub(free).filter(|p| *p > 0)?;
        Some(Place {
            position,
            waiting: waiting - free,
        })
    }

    /// The tickets that wait for a slot, in no order.
    pub fn queue(&self) -> Vec<i64> {
        lock(&self.inner).waiting.iter().map(|w| w.id).collect()
    }

    /// Whether ticket `id` has a slot, and so is at work.
    pub fn holds(&self, id: i64) -> bool {
        lock(&self.inner).holders.values().any(|(h, _)| *h == id)
    }

    /// Whether ticket `id` waits in the queue and holds no slot: its job
    /// runs nothing yet. Both are read under one lock, so a ticket being
    /// granted its slot is never seen as both, nor as neither.
    pub fn only_waits(&self, id: i64) -> bool {
        let inner = lock(&self.inner);
        inner.waiting.iter().any(|w| w.id == id) && !inner.holders.values().any(|(h, _)| *h == id)
    }

    /// Follow a changed `max_parallel`, and whether the daemon is `paused`.
    /// Holders above a smaller capacity keep their slot until they free it.
    /// At 0 the queue lets go of the jobs whose ticket is not resident: their
    /// [`Pending::granted`] ends without a slot, and the scheduler sends them
    /// to a host instead, since this machine takes no new ticket.
    pub fn set(&self, capacity: usize, paused: bool) {
        let mut inner = lock(&self.inner);
        inner.capacity = capacity;
        inner.paused = paused;
        if capacity == 0 {
            // Dropping a waiter drops its grant, which lets its job go.
            inner.waiting.retain(|w| w.resident);
        }
        inner.grant_next();
    }

    /// The slots a new ticket finds free.
    #[cfg(test)]
    pub fn free(&self) -> usize {
        lock(&self.inner).free_for(false)
    }

    /// How many jobs wait for a slot.
    #[cfg(test)]
    pub fn waiting(&self) -> usize {
        lock(&self.inner).waiting.len()
    }

    /// Make ticket `id` look as if it had waited `by` longer.
    #[cfg(test)]
    pub fn age(&self, id: i64, by: Duration) {
        for waiter in lock(&self.inner).waiting.iter_mut().filter(|w| w.id == id) {
            waiter.since = waiter.since.checked_sub(by).unwrap_or(waiter.since);
        }
    }

    /// Ask for a slot for ticket `id` in `state` from outside the scheduler,
    /// as its `dispatch` does. Dropping what comes back gives the request, or
    /// the slot it got, back.
    #[cfg(test)]
    pub(crate) fn request(self: &Arc<Self>, id: i64, state: State) -> Box<dyn std::any::Any> {
        let request = Request {
            id,
            state,
            rank: step_rank(state),
            resident: false,
        };
        match self.acquire(request) {
            Take::Now(guard) => Box::new(guard),
            Take::Wait(pending) => Box::new(pending),
        }
    }

    /// The tickets that got a slot so far, in order.
    #[cfg(test)]
    pub fn granted(&self) -> Vec<i64> {
        lock(&self.inner).granted.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(id: i64, state: State, rank: u32) -> Request {
        Request {
            id,
            state,
            rank,
            resident: false,
        }
    }

    fn resident(id: i64, state: State) -> Request {
        Request {
            resident: true,
            ..ask(id, state, step_rank(state))
        }
    }

    fn now(slots: &Arc<Slots>, id: i64) -> SlotGuard {
        match slots.acquire(ask(id, State::Implementing, 4)) {
            Take::Now(guard) => guard,
            Take::Wait(..) => unreachable!("{id} had to wait"),
        }
    }

    fn wait(slots: &Arc<Slots>, id: i64, state: State, rank: u32) -> (Waiting, Pending) {
        waits(slots, ask(id, state, rank))
    }

    fn waits(slots: &Arc<Slots>, request: Request) -> (Waiting, Pending) {
        let id = request.id;
        match slots.acquire(request) {
            Take::Wait(pending) => (pending.position().unwrap(), pending),
            Take::Now(_) => unreachable!("{id} got a slot at once"),
        }
    }

    fn queue(slots: &Arc<Slots>, id: i64, state: State) -> tokio::task::JoinHandle<()> {
        let (_, pending) = wait(slots, id, state, step_rank(state));
        tokio::spawn(async move {
            let guard = pending.granted().await;
            // Hold the slot until the test lets go of it.
            tokio::time::sleep(Duration::from_secs(1)).await;
            drop(guard);
        })
    }

    /// Let every task that can run do so.
    async fn settle() {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn only_a_ticket_in_the_queue_without_a_slot_only_waits() {
        let slots = Arc::new(Slots::new(1));
        let held = now(&slots, 1);
        let (_, pending) = wait(&slots, 2, State::Checking, 5);
        assert!(!slots.only_waits(1));
        assert!(slots.only_waits(2));
        assert!(!slots.only_waits(3));
        drop(held);
        // Granted, though its job has not taken the slot yet.
        assert!(!slots.only_waits(2) && slots.holds(2));
        drop(pending);
        assert!(!slots.only_waits(2) && !slots.holds(2));
    }

    #[tokio::test]
    async fn a_freed_slot_goes_to_the_step_nearest_done() {
        let slots = Arc::new(Slots::new(1));
        let held = now(&slots, 99);
        let tasks = [
            queue(&slots, 1, State::Implementing),
            queue(&slots, 2, State::Queued),
            queue(&slots, 3, State::Publishing),
        ];
        drop(held);
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(slots.granted(), [99, 3, 1, 2]);
        assert_eq!(slots.free(), 1);
    }

    #[tokio::test]
    async fn tells_the_place_of_each_waiting_ticket() {
        let slots = Arc::new(Slots::new(1));
        let held = now(&slots, 99);
        let _queued = wait(&slots, 1, State::Queued, 1);
        let _publishing = wait(&slots, 2, State::Publishing, 8);
        let place = |position, waiting| Some(Place { position, waiting });
        assert_eq!(slots.place(2), place(1, 2));
        assert_eq!(slots.place(1), place(2, 2));
        assert_eq!(slots.place(99), None, "it has a slot");
        assert!(slots.holds(99) && !slots.holds(1));
        drop(held);
        assert_eq!(slots.place(2), None);
        assert_eq!(slots.place(1), place(1, 1));
    }

    #[tokio::test]
    async fn a_ticket_that_gets_a_free_slot_after_the_batch_does_not_wait() {
        let slots = Arc::new(Slots::new(1));
        let batch = slots.batch();
        let _queued = wait(&slots, 1, State::Queued, 1);
        let _publishing = wait(&slots, 2, State::Publishing, 8);
        let next = Some(Place {
            position: 1,
            waiting: 1,
        });
        assert_eq!((slots.place(2), slots.place(1)), (None, next));
        drop(batch);
        assert_eq!((slots.place(2), slots.place(1)), (None, next));
    }

    #[tokio::test]
    async fn a_stack_parent_goes_first_and_ties_go_by_arrival() {
        let slots = Arc::new(Slots::new(1));
        let held = now(&slots, 99);
        let (_, first) = wait(&slots, 1, State::Implementing, 4);
        let (_, second) = wait(&slots, 2, State::Implementing, 4);
        let (_, parent) = wait(&slots, 3, State::Implementing, 5);
        drop(held);
        let parent = parent.granted().await.unwrap();
        drop(parent);
        let first = first.granted().await.unwrap();
        drop(first);
        drop(second.granted().await.unwrap());
        assert_eq!(slots.granted(), [99, 3, 1, 2]);
    }

    #[tokio::test]
    async fn a_long_wait_never_overtakes_nearly_finished_work() {
        let slots = Arc::new(Slots::new(1));
        let held = now(&slots, 99);
        let (_, old) = wait(&slots, 1, State::Queued, step_rank(State::Queued));
        slots.age(1, AGEING * 30);
        let (_, fresh) = wait(&slots, 2, State::Implementing, 4);
        let (waiting, review) = wait(&slots, 3, State::SelfReview, 6);
        assert_eq!(waiting.position, 1);
        drop(held);
        drop(review.granted().await.unwrap());
        // It does go before younger work that is not that far.
        drop(old.granted().await.unwrap());
        drop(fresh.granted().await.unwrap());
        assert_eq!(slots.granted(), [99, 3, 1, 2]);
    }

    #[tokio::test]
    async fn the_oldest_tickets_go_by_their_step_and_then_by_arrival() {
        let slots = Arc::new(Slots::new(1));
        let held = now(&slots, 99);
        let (_, queued) = wait(&slots, 1, State::Queued, 1);
        let (_, planning) = wait(&slots, 2, State::Planning, 3);
        let (_, parent) = wait(&slots, 3, State::Queued, 2);
        let (_, second) = wait(&slots, 4, State::Queued, 1);
        let (_, checking) = wait(&slots, 5, State::Checking, 5);
        for id in 1..=5 {
            slots.age(id, AGEING * 9);
        }
        drop(held);
        for pending in [checking, planning, parent, queued, second] {
            drop(pending.granted().await.unwrap());
        }
        assert_eq!(slots.granted(), [99, 5, 2, 3, 1, 4]);
    }

    #[tokio::test]
    async fn a_job_that_stops_waiting_leaves_the_queue() {
        let slots = Arc::new(Slots::new(1));
        let held = now(&slots, 99);
        let (_, gone) = wait(&slots, 1, State::Publishing, 8);
        let (_, next) = wait(&slots, 2, State::Queued, 1);
        drop(gone);
        assert_eq!(slots.waiting(), 1);
        drop(held);
        drop(next.granted().await.unwrap());
        assert_eq!(slots.granted(), [99, 2]);
    }

    #[tokio::test]
    async fn a_slot_granted_to_a_job_that_is_gone_goes_to_the_next() {
        let slots = Arc::new(Slots::new(1));
        let held = now(&slots, 99);
        let (_, first) = wait(&slots, 1, State::Publishing, 8);
        let (_, next) = wait(&slots, 2, State::Queued, 1);
        drop(held);
        // Granted, but the job is gone before it took the slot.
        drop(first);
        drop(next.granted().await.unwrap());
        assert_eq!(slots.granted(), [99, 1, 2]);
        assert_eq!(slots.free(), 1);
    }

    #[tokio::test]
    async fn resizing_grants_new_slots_and_keeps_the_holders() {
        let slots = Arc::new(Slots::new(1));
        let held = now(&slots, 99);
        let (_, a) = wait(&slots, 1, State::Implementing, 4);
        let (_, b) = wait(&slots, 2, State::Implementing, 4);
        slots.set(2, false);
        let a = a.granted().await.unwrap();
        assert_eq!(slots.waiting(), 1);
        slots.set(1, false);
        drop(held);
        settle().await;
        // Two held for one slot: the next waits for both.
        assert_eq!(slots.free(), 0);
        assert_eq!(slots.waiting(), 1);
        drop(a);
        drop(b.granted().await.unwrap());
        assert_eq!(slots.granted(), [99, 1, 2]);
    }

    #[tokio::test]
    async fn a_waiting_job_learns_the_holders_and_its_place() {
        let slots = Arc::new(Slots::new(2));
        let _a = now(&slots, 10);
        let _b = now(&slots, 11);
        let (first, _p1) = wait(&slots, 1, State::Queued, 1);
        assert_eq!(first.holders.len(), 2);
        assert_eq!(first.holders[0].0, 10);
        assert_eq!((first.position, first.waiting), (1, 1));
        let (second, _p2) = wait(&slots, 2, State::Publishing, 8);
        assert_eq!((second.position, second.waiting), (1, 2));
        let (third, _p3) = wait(&slots, 3, State::Implementing, 4);
        assert_eq!((third.position, third.waiting), (2, 3));
    }

    #[tokio::test]
    async fn a_batch_is_served_by_rank_even_with_free_slots() {
        let slots = Arc::new(Slots::new(1));
        let batch = slots.batch();
        let (_, queued) = wait(&slots, 1, State::Queued, 1);
        let (_, publishing) = wait(&slots, 2, State::Publishing, 8);
        drop(batch);
        assert!(publishing.position().is_none(), "the slot went to #2");
        assert_eq!(queued.waiting().await.map(|w| w.position), Some(1));
        drop(publishing.granted().await.unwrap());
        drop(queued.granted().await.unwrap());
        assert_eq!(slots.granted(), [2, 1]);
    }

    #[tokio::test]
    async fn a_job_in_a_batch_learns_where_it_stands_once_the_batch_closes() {
        let slots = Arc::new(Slots::new(1));
        let batch = slots.batch();
        let (_, first) = wait(&slots, 1, State::Publishing, 8);
        let asked = tokio::spawn(async move {
            let standing = first.waiting().await;
            (standing, first)
        });
        settle().await;
        assert!(!asked.is_finished(), "it answered inside the batch");
        drop(batch);
        let (standing, first) = asked.await.unwrap();
        // It got the free slot: it never waited.
        assert_eq!(standing, None);
        drop(first.granted().await.unwrap());
    }

    #[tokio::test]
    async fn a_backlog_that_waited_long_does_not_take_the_slot_before_the_checks() {
        let slots = Arc::new(Slots::new(1));
        let held = now(&slots, 99);
        let (_, old) = wait(&slots, 1, State::Implementing, 4);
        slots.age(1, 5 * AGEING);
        assert!(!slots.outranked(step_rank(State::Checking)));
        // Nor does it get the next free slot before a younger ticket's checks.
        let (_, young) = wait(&slots, 2, State::Checking, 5);
        drop(held);
        young.granted().await;
        old.granted().await;
        assert_eq!(slots.granted(), [99, 2, 1]);
    }

    #[tokio::test]
    async fn a_holder_is_outranked_only_by_a_waiter_above_its_step() {
        let slots = Arc::new(Slots::new(1));
        let _held = now(&slots, 99);
        assert!(!slots.outranked(1));
        let (_, _review) = wait(&slots, 1, State::AddressingReview, 7);
        assert!(slots.outranked(step_rank(State::Checking)));
        assert!(!slots.outranked(step_rank(State::AddressingReview)));
        assert!(!slots.outranked(step_rank(State::Publishing)));
    }

    #[tokio::test]
    async fn at_zero_a_resident_request_takes_the_one_slot() {
        let slots = Arc::new(Slots::new(0));
        let Take::Now(held) = slots.acquire(resident(1, State::AddressingReview)) else {
            unreachable!("a resident ticket waited at 0 with nothing held");
        };
        assert!(slots.holds(1));
        drop(held);
        assert_eq!(slots.granted(), [1]);
    }

    #[tokio::test]
    async fn at_zero_a_new_request_waits() {
        let slots = Arc::new(Slots::new(0));
        let (_, pending) = wait(&slots, 1, State::Queued, 1);
        settle().await;
        assert_eq!(slots.free(), 0);
        assert!(slots.granted().is_empty());
        assert!(pending.position().is_some());
    }

    #[tokio::test]
    async fn at_zero_residents_go_one_at_a_time() {
        let slots = Arc::new(Slots::new(0));
        let batch = slots.batch();
        let (_, second) = waits(&slots, resident(2, State::Implementing));
        // A new ticket that ranks above them takes nothing, and holds up none.
        let (_, _new) = wait(&slots, 9, State::Publishing, 8);
        let (_, first) = waits(&slots, resident(1, State::Checking));
        drop(batch);
        let first = first.granted().await.unwrap();
        settle().await;
        assert_eq!(slots.granted(), [1]);
        assert!(second.position().is_some(), "two at once at 0");
        drop(first);
        drop(second.granted().await.unwrap());
        assert_eq!(slots.granted(), [1, 2]);
    }

    #[tokio::test]
    async fn going_to_zero_lets_go_of_new_waiters() {
        let slots = Arc::new(Slots::new(1));
        let held = now(&slots, 99);
        let (_, new) = wait(&slots, 1, State::Queued, 1);
        let (_, here) = waits(&slots, resident(2, State::AddressingReview));
        slots.set(0, false);
        assert!(
            new.granted().await.is_none(),
            "the new ticket goes to a host"
        );
        assert_eq!(slots.queue(), [2]);
        // The holder above the new number keeps its slot until it frees it.
        assert!(here.position().is_some());
        drop(held);
        drop(here.granted().await.unwrap());
        assert_eq!(slots.granted(), [99, 2]);
    }

    #[tokio::test]
    async fn paused_grants_nothing_and_resume_serves_by_rank() {
        let slots = Arc::new(Slots::new(2));
        slots.set(2, true);
        let (_, queued) = wait(&slots, 1, State::Queued, 1);
        let (_, here) = waits(&slots, resident(2, State::Publishing));
        settle().await;
        assert!(slots.granted().is_empty());
        assert_eq!(slots.free(), 0);
        slots.set(2, true);
        assert!(slots.granted().is_empty(), "still paused");
        slots.set(1, false);
        drop(here.granted().await.unwrap());
        drop(queued.granted().await.unwrap());
        assert_eq!(slots.granted(), [2, 1]);
    }

    #[tokio::test]
    async fn at_zero_only_a_resident_waiter_outranks() {
        let slots = Arc::new(Slots::new(0));
        let Take::Now(_held) = slots.acquire(resident(99, State::Implementing)) else {
            unreachable!("the slot was free");
        };
        let (_, _new) = wait(&slots, 1, State::Publishing, 8);
        assert!(!slots.outranked(4), "a new ticket cannot take the slot");
        let (_, _review) = waits(&slots, resident(2, State::AddressingReview));
        assert!(slots.outranked(4));
    }
}
