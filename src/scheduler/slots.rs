//! The worker slots, served by step rather than by arrival.
//!
//! A job that needs a worker slot and finds none free waits in a queue.
//! When a slot frees, it goes to the waiting job with the highest rank: the
//! step its ticket was in when it was dispatched ([`step_rank`]), one more
//! for a stack parent, and one more for each [`AGEING`] it has waited, so
//! that a steady flow of review rounds does not starve new tickets. Ties go
//! by arrival.

use super::lock;
use crate::ticket::State;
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

/// A waiting job gains one rank for each of these it waits.
pub(super) const AGEING: Duration = Duration::from_secs(20 * 60);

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
        State::Analyzing => 3,
        State::Preparing => 2,
        State::Queued => 1,
        _ => 0,
    }
}

/// The worker slots: who holds them, and who waits for one.
#[derive(Debug)]
pub(super) struct Slots {
    inner: Mutex<Inner>,
    /// Told when a batch closes, for jobs that wait to know where they
    /// stand.
    closed: Notify,
}

#[derive(Debug)]
struct Inner {
    capacity: usize,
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
    state: State,
    rank: u32,
    since: Instant,
    seq: u64,
    grant: oneshot::Sender<()>,
}

impl Waiter {
    /// The rank now, ageing included.
    fn rank_at(&self, now: Instant) -> (u64, Reverse<u64>) {
        let aged = now.saturating_duration_since(self.since).as_secs() / AGEING.as_secs();
        (u64::from(self.rank) + aged, Reverse(self.seq))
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

    /// Wait until the slot is granted. None only if the queue let go of the
    /// job without a slot, which it does not do while the job waits.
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
        while self.holders.len() < self.capacity {
            let Some(best) = self
                .waiting
                .iter()
                .enumerate()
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

    /// Put a job in the queue, and give back its grant to wait on.
    fn enqueue(&mut self, id: i64, state: State, rank: u32, seq: u64) -> oneshot::Receiver<()> {
        let (grant, granted) = oneshot::channel();
        self.waiting.push(Waiter {
            id,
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

impl Slots {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                capacity,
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

    /// Ask for a slot for ticket `id`, dispatched in `state`, at `rank`
    /// (see [`step_rank`]).
    pub fn acquire(self: &Arc<Self>, id: i64, state: State, rank: u32) -> Take {
        let mut inner = lock(&self.inner);
        inner.seq += 1;
        let seq = inner.seq;
        // Outside a batch, free slots are always handed out at once, so a
        // free slot means that nobody waits.
        if inner.batches == 0 && inner.holders.len() < inner.capacity {
            inner.holders.insert(seq, (id, state));
            #[cfg(test)]
            inner.granted.push(id);
            return Take::Now(SlotGuard {
                slots: Arc::clone(self),
                seq,
            });
        }
        let grant = inner.enqueue(id, state, rank, seq);
        Take::Wait(Pending {
            slots: Arc::clone(self),
            seq,
            grant: Some(grant),
        })
    }

    /// Open a batch: the requests made until it closes are served by rank,
    /// even those that find a free slot.
    pub fn batch(self: &Arc<Self>) -> Batch {
        lock(&self.inner).batches += 1;
        Batch {
            slots: Arc::clone(self),
        }
    }

    /// Whether a waiting job ranks above `rank` now, ageing included: a
    /// holder entering a step of that rank should give its slot to it.
    pub fn outranked(&self, rank: u32) -> bool {
        let inner = lock(&self.inner);
        let now = Instant::now();
        inner
            .waiting
            .iter()
            .any(|w| w.rank_at(now).0 > u64::from(rank))
    }

    /// Follow a changed `max_parallel`. Holders above a smaller capacity
    /// keep their slot until they free it.
    pub fn resize(&self, capacity: usize) {
        let mut inner = lock(&self.inner);
        inner.capacity = capacity;
        inner.grant_next();
    }

    /// The slots nobody holds.
    #[cfg(test)]
    pub fn free(&self) -> usize {
        let inner = lock(&self.inner);
        inner.capacity.saturating_sub(inner.holders.len())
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

    /// The tickets that got a slot so far, in order.
    #[cfg(test)]
    pub fn granted(&self) -> Vec<i64> {
        lock(&self.inner).granted.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now(slots: &Arc<Slots>, id: i64) -> SlotGuard {
        match slots.acquire(id, State::Implementing, 4) {
            Take::Now(guard) => guard,
            Take::Wait(..) => unreachable!("{id} had to wait"),
        }
    }

    fn wait(slots: &Arc<Slots>, id: i64, state: State, rank: u32) -> (Waiting, Pending) {
        match slots.acquire(id, state, rank) {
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
    async fn a_long_wait_overtakes_a_fresh_review_round() {
        let slots = Arc::new(Slots::new(1));
        let held = now(&slots, 99);
        let (_, old) = wait(&slots, 1, State::Queued, step_rank(State::Queued));
        slots.age(1, AGEING * 7);
        let (waiting, review) = wait(&slots, 2, State::AddressingReview, 7);
        // 1 + 7 for the wait beats 7.
        assert_eq!(waiting.position, 2);
        drop(held);
        drop(old.granted().await.unwrap());
        drop(review.granted().await.unwrap());
        assert_eq!(slots.granted(), [99, 1, 2]);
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
        slots.resize(2);
        let a = a.granted().await.unwrap();
        assert_eq!(slots.waiting(), 1);
        slots.resize(1);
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
    async fn a_holder_is_outranked_only_by_a_waiter_above_its_step() {
        let slots = Arc::new(Slots::new(1));
        let _held = now(&slots, 99);
        assert!(!slots.outranked(1));
        let (_, _review) = wait(&slots, 1, State::AddressingReview, 7);
        assert!(slots.outranked(step_rank(State::Checking)));
        assert!(!slots.outranked(step_rank(State::AddressingReview)));
        assert!(!slots.outranked(step_rank(State::Publishing)));
    }
}
