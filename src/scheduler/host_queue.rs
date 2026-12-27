//! The tickets that wait for a host, served by step like the worker slots.
//!
//! A host is not any slot: a ticket that has one waits for that one, and a
//! new ticket takes any host where its agents are signed in. So a free host
//! cannot simply go to the first waiting job, as a worker slot does
//! ([`super::slots`]). The waiting jobs are kept here instead, and each time
//! a host may be free every one of them offers the free hosts to all of
//! them ([`HostQueue::offer`]), in the order the worker slots are served in:
//! the step the ticket was in when it was dispatched, one more for a stack
//! parent, one more for each [`AGEING`] it has waited, and ties by arrival.
//! A job that cannot take a host (its own is busy, its agents are signed in
//! on none) holds up nobody behind it.

use super::{lock, slots::AGEING};
use crate::{host::hub::Permit, ticket::Ticket};
use std::{
    cmp::Reverse,
    sync::{Arc, Mutex},
};
use tokio::{sync::oneshot, time::Instant};

/// The jobs that wait for a host.
#[derive(Debug, Default)]
pub(super) struct HostQueue {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    /// A few dozen at most: sorted at each offer.
    waiting: Vec<Waiter>,
    seq: u64,
}

#[derive(Debug)]
struct Waiter {
    /// The ticket as it was dispatched.
    ticket: Ticket,
    rank: u32,
    since: Instant,
    seq: u64,
    /// The ticket's own host; a ticket with none takes any.
    sticky: Option<String>,
    grant: oneshot::Sender<Permit>,
}

impl Waiter {
    /// The rank now, ageing included.
    fn rank_at(&self, now: Instant) -> (u64, Reverse<u64>) {
        let aged = now.saturating_duration_since(self.since).as_secs() / AGEING.as_secs();
        (u64::from(self.rank) + aged, Reverse(self.seq))
    }

    /// Whether the job could take `host`, were it free.
    fn takes(&self, host: &str) -> bool {
        self.sticky.as_deref().is_none_or(|own| own == host)
    }
}

/// A job waiting for a host. Dropping it leaves the queue, and gives back a
/// host granted in the meantime.
#[derive(Debug)]
pub(super) struct Asked {
    queue: Arc<HostQueue>,
    seq: u64,
    grant: oneshot::Receiver<Permit>,
}

impl Asked {
    /// The host, if an offer gave the job one.
    pub fn taken(&mut self) -> Option<Permit> {
        self.grant.try_recv().ok()
    }

    /// Wait until an offer gives the job a host. None only if the queue let
    /// go of the job without one, which it does not do while the job waits.
    pub async fn granted(&mut self) -> Option<Permit> {
        (&mut self.grant).await.ok()
    }

    /// The job's place in the queue, from 1, and how many jobs wait, this
    /// one included; None if it does not wait.
    pub fn standing(&self) -> Option<(usize, usize)> {
        let inner = lock(&self.queue.inner);
        let now = Instant::now();
        let mine = inner
            .waiting
            .iter()
            .find(|w| w.seq == self.seq)?
            .rank_at(now);
        let ahead = inner
            .waiting
            .iter()
            .filter(|w| w.rank_at(now) > mine)
            .count();
        Some((ahead + 1, inner.waiting.len()))
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        lock(&self.queue.inner)
            .waiting
            .retain(|w| w.seq != self.seq);
    }
}

type Reserve<'a> = &'a dyn Fn(&Ticket, Option<&str>) -> Option<Permit>;

impl HostQueue {
    /// Queue `ticket` for a host at `rank` (see [`super::slots::step_rank`]):
    /// for `sticky`, its own, or for any.
    pub fn ask(self: &Arc<Self>, ticket: Ticket, rank: u32, sticky: Option<String>) -> Asked {
        let (grant, granted) = oneshot::channel();
        let mut inner = lock(&self.inner);
        inner.seq += 1;
        let seq = inner.seq;
        inner.waiting.push(Waiter {
            ticket,
            rank,
            since: Instant::now(),
            seq,
            sticky,
            grant,
        });
        Asked {
            queue: Arc::clone(self),
            seq,
            grant: granted,
        }
    }

    /// Offer the free hosts to the waiting jobs, the highest rank first.
    /// `reserve` keeps a host for a ticket (its own when it has one), or
    /// says that it has to wait. A job that got a host leaves the queue.
    pub fn offer(&self, reserve: Reserve<'_>) {
        let mut inner = lock(&self.inner);
        let now = Instant::now();
        let mut waiting = std::mem::take(&mut inner.waiting);
        waiting.sort_by_key(|w| Reverse(w.rank_at(now)));
        for waiter in waiting {
            // A waiter whose job is gone takes nothing.
            if waiter.grant.is_closed() {
                continue;
            }
            match reserve(&waiter.ticket, waiter.sticky.as_deref()) {
                // A job that went away in between drops the permit with
                // the message, which frees the host again.
                Some(permit) => drop(waiter.grant.send(permit)),
                None => inner.waiting.push(waiter),
            }
        }
    }

    /// Whether a waiting job that could run on `host` ranks above `rank`
    /// now, ageing included: the job that holds `host` and enters a step of
    /// that rank should give the host to it. `usable` says whether a
    /// waiting ticket's agents are signed in there.
    pub fn outranked(&self, host: &str, rank: u32, usable: &dyn Fn(&Ticket) -> bool) -> bool {
        let inner = lock(&self.inner);
        let now = Instant::now();
        inner
            .waiting
            .iter()
            .any(|w| w.rank_at(now).0 > u64::from(rank) && w.takes(host) && usable(&w.ticket))
    }

    /// The tickets that wait, in the order they were queued.
    #[cfg(test)]
    pub fn waiting(&self) -> Vec<i64> {
        let inner = lock(&self.inner);
        inner.waiting.iter().map(|w| w.ticket.id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Hub;
    use crate::host::protocol::Hello;
    use crate::ticket::{Origin, State, Ticket};

    fn ticket(id: i64) -> Ticket {
        Ticket::new(
            id,
            "me/app".into(),
            id.cast_unsigned(),
            format!("t{id}"),
            Origin::Manual,
        )
    }

    fn ticket_at(id: i64, state: State) -> Ticket {
        let mut t = ticket(id);
        t.state = state;
        t
    }

    fn ticket_on_host(id: i64, host: &str) -> Ticket {
        let mut t = ticket(id);
        t.host = Some(host.into());
        t
    }

    fn hub_with(names: &[&str]) -> Arc<Hub> {
        let hub = Hub::new();
        for name in names {
            let hello = Hello {
                protocol: 1,
                name: (*name).into(),
                instance: format!("i-{name}"),
                root: "/root".into(),
                platform: "test".into(),
                version: "0".into(),
            };
            hub.hello(hello).unwrap();
        }
        hub
    }

    fn reserve_from(hub: &Arc<Hub>) -> impl Fn(&Ticket, Option<&str>) -> Option<Permit> + '_ {
        move |ticket, sticky| hub.reserve(ticket.id, sticky, &|_| true, &|_| 1)
    }

    #[test]
    fn highest_rank_gets_a_freed_host() {
        let queue = Arc::new(HostQueue::default());
        let hub = hub_with(&["a"]);

        // t1 at Implementing (rank 4), t2 at Checking (rank 5), t3 at Preparing (rank 2)
        let _a1 = queue.ask(ticket_at(1, State::Implementing), 4, None);
        let mut a2 = queue.ask(ticket_at(2, State::Checking), 5, None);
        let _a3 = queue.ask(ticket_at(3, State::Preparing), 2, None);

        queue.offer(&reserve_from(&hub));
        // t2 has the highest rank (5) and gets the host
        assert!(a2.taken().is_some());
        // t1 and t3 are still waiting
        assert_eq!(queue.waiting().len(), 2);
    }

    #[test]
    fn ties_go_to_the_first_asker() {
        let queue = Arc::new(HostQueue::default());
        let hub = hub_with(&["a"]);

        let mut a1 = queue.ask(ticket(1), 4, None);
        let _a2 = queue.ask(ticket(2), 4, None);

        queue.offer(&reserve_from(&hub));
        assert!(a1.taken().is_some());
        assert_eq!(queue.waiting(), vec![2]);
    }

    #[test]
    fn sticky_host_does_not_block_lower_ranked_on_another() {
        let queue = Arc::new(HostQueue::default());
        let hub = hub_with(&["a", "b"]);

        // t1 (rank 5) wants host "a" which is busy — reserve it first
        let busy = hub.reserve(99, Some("a"), &|_| true, &|_| 1).unwrap();
        let _a1 = queue.ask(ticket_on_host(1, "a"), 5, Some("a".into()));
        // t2 (rank 3) can take any host
        let mut a2 = queue.ask(ticket(2), 3, None);

        queue.offer(&reserve_from(&hub));
        // t1 can't get "a" (busy), t2 gets "b"
        assert!(a2.taken().is_some());
        assert_eq!(queue.waiting(), vec![1]);
        drop(busy);
    }

    #[test]
    fn dropped_asked_leaves_the_queue() {
        let queue = Arc::new(HostQueue::default());

        let a1 = queue.ask(ticket(1), 4, None);
        let _a2 = queue.ask(ticket(2), 3, None);
        assert_eq!(queue.waiting().len(), 2);

        drop(a1);
        assert_eq!(queue.waiting(), vec![2]);
    }

    #[test]
    fn dropped_asked_frees_a_granted_host() {
        let queue = Arc::new(HostQueue::default());
        let hub = hub_with(&["a"]);

        let a1 = queue.ask(ticket(1), 4, None);
        let mut a2 = queue.ask(ticket(2), 3, None);

        queue.offer(&reserve_from(&hub));
        // t1 got the host but drops it without taking
        drop(a1);
        // The host is free again — offer it
        queue.offer(&reserve_from(&hub));
        assert!(a2.taken().is_some());
    }

    #[test]
    fn outranked_true_when_waiting_job_ranks_above() {
        let queue = Arc::new(HostQueue::default());
        let _a1 = queue.ask(ticket(1), 6, None);

        // A job at rank 4 on host "a" is outranked by t1 at rank 6
        assert!(queue.outranked("a", 4, &|_| true));
        // A job at rank 7 is not outranked
        assert!(!queue.outranked("a", 7, &|_| true));
    }

    #[test]
    fn outranked_false_when_agents_not_signed_in() {
        let queue = Arc::new(HostQueue::default());
        let _a1 = queue.ask(ticket(1), 6, None);

        // usable says no: agents not signed in on the host
        assert!(!queue.outranked("a", 4, &|_| false));
    }

    #[test]
    fn outranked_false_when_sticky_host_does_not_match() {
        let queue = Arc::new(HostQueue::default());
        // t1 is sticky to host "b"
        let _a1 = queue.ask(ticket_on_host(1, "b"), 6, Some("b".into()));

        // The job holds host "a", but t1 only wants "b"
        assert!(!queue.outranked("a", 4, &|_| true));
        // t1 does outrank on "b" though
        assert!(queue.outranked("b", 4, &|_| true));
    }

    #[tokio::test(start_paused = true)]
    async fn ageing_promotes_a_long_waiting_ticket() {
        use super::super::slots::AGEING;

        let queue = Arc::new(HostQueue::default());

        // t1 at rank 2 asks first, then time advances so it ages.
        let _a1 = queue.ask(ticket(1), 2, None);
        tokio::time::advance(AGEING * 7).await;
        // t2 at rank 5 asks later (after the advance).
        let mut a2 = queue.ask(ticket(2), 5, None);

        // Register the host after the advance so it is still online.
        let hub = hub_with(&["a"]);

        // t1's effective rank: 2 + 7 = 9, which beats t2's 5.
        queue.offer(&reserve_from(&hub));
        assert_eq!(queue.waiting(), vec![2], "the aged ticket should win");
        assert!(a2.taken().is_none());
    }
}
