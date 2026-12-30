//! The hub: which hosts are connected, the calls sent to them and what comes
//! back. It does no I/O: the web routes feed it, and the daemon asks it.
//!
//! Delivery rules (a host only ever makes requests, so each side may lose a
//! message and the next poll repairs it):
//!
//! 1. Every poll answer contains each unfinished call that `running` does
//!    not list, so a lost answer is sent again.
//! 2. The host lists a call in `running` from when it receives it until its
//!    `done` is acknowledged, and never starts an id twice.
//! 3. The host retries `lines` and `done` until acknowledged, in order for
//!    each call. The hub ignores a `seq` it has seen and any unknown call.
//! 4. `cancel` lists every id in `running` that the hub no longer wants.

use super::protocol::{Answer, Call, Done, Hello, Lines, Op, Poll, PollAnswer, Welcome};
use crate::{settings::slot_capacity, site::HostGone};
use anyhow::Result;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::PathBuf,
    pin::pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Notify, mpsc},
    time::{Instant, sleep_until, timeout_at},
};

/// A host is online if it polled within this long.
pub const ONLINE: Duration = Duration::from_secs(60);
/// A call in flight fails with `HostGone` after no poll for this long.
pub const LOST: Duration = Duration::from_secs(10 * 60);

/// The hub is shut down.
#[derive(Debug)]
pub struct Closed;

impl std::fmt::Display for Closed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the daemon is shutting down")
    }
}

impl std::error::Error for Closed {}

/// Why [`Hub::hello`] failed.
#[derive(Debug)]
pub enum HelloError {
    Taken(NameTaken),
    Closed(Closed),
}

/// Another host with this name is connected.
#[derive(Debug)]
pub struct NameTaken(pub String);

impl std::fmt::Display for NameTaken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "a host named {} is already connected", self.0)
    }
}

impl std::error::Error for NameTaken {}

/// The session is not the host's current one: it must say hello again.
#[derive(Debug)]
pub struct UnknownSession;

impl std::fmt::Display for UnknownSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown session")
    }
}

impl std::error::Error for UnknownSession {}

/// What the page shows about a host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HostView {
    pub name: String,
    pub platform: String,
    pub online: bool,
    /// The tickets that hold a slot of the host, by id.
    pub tickets: Vec<i64>,
}

/// What a call reports, in order.
#[derive(Debug)]
pub enum CallEvent {
    Lines(Vec<String>),
    Done(Result<Answer, String>),
    /// The host went away, or the call was cancelled.
    Gone(String),
}

#[derive(Debug)]
struct CallRec {
    op: Op,
    tx: mpsc::UnboundedSender<CallEvent>,
    last_seq: Option<u64>,
    /// The caller asked the host to stop the call but still wants its `Done`.
    cancelling: bool,
}

#[derive(Debug)]
struct HostRec {
    instance: String,
    session: String,
    root: PathBuf,
    platform: String,
    last_poll: Instant,
    /// The tickets that hold a slot of the host.
    tickets: BTreeSet<i64>,
    /// The calls that are not finished.
    calls: BTreeMap<String, CallRec>,
    /// Calls whose `done` arrived, until the host stops listing them.
    finished: HashSet<String>,
}

impl HostRec {
    fn new(h: &Hello, session: String, tickets: BTreeSet<i64>, now: Instant) -> Self {
        Self {
            instance: h.instance.clone(),
            session,
            root: h.root.clone(),
            platform: h.platform.clone(),
            last_poll: now,
            tickets,
            calls: BTreeMap::new(),
            finished: HashSet::new(),
        }
    }

    /// End calls the host never received that the caller already cancelled:
    /// waiting for a process that was never started is wasted time.
    fn end_early_cancels(&mut self, running: &HashSet<&str>) {
        let ids: Vec<String> = (self.calls.iter())
            .filter(|(id, c)| c.cancelling && !running.contains(id.as_str()))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(call) = self.calls.remove(&id) {
                let result = Ok(Answer::Exited {
                    exit: crate::process::Exit::Cancelled,
                    stderr: String::new(),
                });
                let _ = call.tx.send(CallEvent::Done(result));
            }
        }
    }
}

#[derive(Debug, Default)]
struct Inner {
    hosts: BTreeMap<String, HostRec>,
    /// Host name by session.
    sessions: HashMap<String, String>,
    closed: bool,
}

/// Tracks connected hosts, dispatches calls and collects results.
#[derive(Debug)]
pub struct Hub {
    inner: Mutex<Inner>,
    changed: Notify,
    /// Wakes the held polls.
    wake: Notify,
}

/// A slot of a host kept for one ticket, until dropped.
#[derive(Debug)]
pub struct Permit {
    hub: Arc<Hub>,
    host: String,
    ticket: i64,
}

impl Permit {
    pub fn host(&self) -> &str {
        &self.host
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        {
            let mut inner = self.hub.lock();
            if let Some(rec) = inner.hosts.get_mut(&self.host) {
                rec.tickets.remove(&self.ticket);
            }
        }
        self.hub.announce();
    }
}

/// One call to a host. Dropping it cancels the call.
#[derive(Debug)]
pub struct CallHandle {
    hub: Arc<Hub>,
    host: String,
    session: String,
    id: String,
    rx: mpsc::UnboundedReceiver<CallEvent>,
}

impl CallHandle {
    /// The next thing the call reports. After `Done` or `Gone` it only
    /// returns `Gone`.
    pub async fn next(&mut self) -> CallEvent {
        loop {
            let Some(due) = self.hub.lost_at(&self.host, &self.session) else {
                // The host said hello again: what it sent is queued.
                return self.rx.recv().await.unwrap_or_else(gone);
            };
            tokio::select! {
                event = self.rx.recv() => return event.unwrap_or_else(gone),
                () = sleep_until(due) => {
                    if self.hub.lost_at(&self.host, &self.session) == Some(due) {
                        self.cancel();
                        return gone_for(&self.host);
                    }
                }
            }
        }
    }

    /// Tell the host to stop the call but keep it: its `Done` still arrives
    /// through [`next`](Self::next). Unlike [`cancel`](Self::cancel), the hub
    /// goes on tracking the call, so the caller knows the process is dead
    /// before it lets another one use the same worktree.
    pub fn request_cancel(&self) {
        self.hub.request_cancel(&self.host, &self.session, &self.id);
    }

    /// Stop wanting the call: the host is told to stop it.
    pub fn cancel(&self) {
        self.hub.forget(&self.host, &self.session, &self.id);
    }
}

fn gone() -> CallEvent {
    CallEvent::Gone("the call was cancelled".into())
}

fn gone_for(host: &str) -> CallEvent {
    CallEvent::Gone(format!("host {host} stopped polling"))
}

impl Drop for CallHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// An id that never repeats, not even after a restart: the host never starts
/// an id twice, so a reused one would be ignored.
fn random_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // No system randomness: the clock and a counter still never repeat.
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        bytes.copy_from_slice(&(nanos ^ (u128::from(count) << 96)).to_be_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Hub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner::default()),
            changed: Notify::new(),
            wake: Notify::new(),
        })
    }

    /// A `Notify` that fires when a host connects or a permit is dropped.
    pub const fn changed(&self) -> &Notify {
        &self.changed
    }

    /// Shut the hub down: held and new polls end at once with
    /// `UnknownSession` (410), and hello gets `Closed`.
    pub fn close(&self) {
        let mut inner = self.lock();
        inner.closed = true;
        inner.sessions.clear();
        for rec in inner.hosts.values_mut() {
            for call in std::mem::take(&mut rec.calls).into_values() {
                let _ = call.tx.send(CallEvent::Gone("hub closed".into()));
            }
        }
        drop(inner);
        self.wake.notify_waiters();
        self.announce();
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // The state stays consistent between statements: go on after a
        // panic elsewhere.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn announce(&self) {
        // `notify_one` keeps the wake for a waiter that is not there yet.
        self.changed.notify_one();
        self.changed.notify_waiters();
    }

    /// A host says hello. A new hello for a name fails the calls its old
    /// session had in flight and replaces the session. The tickets that
    /// hold its slots keep them: their jobs still own the permits.
    pub fn hello(&self, h: Hello) -> Result<Welcome, HelloError> {
        let now = Instant::now();
        let session = random_id();
        {
            let mut inner = self.lock();
            if inner.closed {
                return Err(HelloError::Closed(Closed));
            }
            let mut tickets = BTreeSet::new();
            if let Some(old) = inner.hosts.remove(&h.name) {
                if old.instance != h.instance && now < old.last_poll + ONLINE {
                    inner.hosts.insert(h.name.clone(), old);
                    return Err(HelloError::Taken(NameTaken(h.name)));
                }
                inner.sessions.remove(&old.session);
                tickets = old.tickets;
                for call in old.calls.into_values() {
                    // A handle that was dropped no longer listens.
                    let _ = call.tx.send(gone_for(&h.name));
                }
            }
            inner.sessions.insert(session.clone(), h.name.clone());
            let rec = HostRec::new(&h, session.clone(), tickets, now);
            inner.hosts.insert(h.name, rec);
        }
        self.wake.notify_waiters();
        self.announce();
        Ok(Welcome { session })
    }

    /// The calls a host should start and stop. Holds the request up to
    /// `hold` while there is nothing to say.
    pub async fn poll(&self, p: Poll, hold: Duration) -> Result<PollAnswer, UnknownSession> {
        let end = Instant::now() + hold;
        loop {
            let mut woken = pin!(self.wake.notified());
            woken.as_mut().enable();
            let answer = self.answer(&p)?;
            if !answer.calls.is_empty() || !answer.cancel.is_empty() {
                return Ok(answer);
            }
            if timeout_at(end, woken).await.is_err() {
                return self.answer(&p);
            }
        }
    }

    fn answer(&self, p: &Poll) -> Result<PollAnswer, UnknownSession> {
        let mut inner = self.lock();
        let rec = Self::host_of(&mut inner, &p.session)?;
        rec.last_poll = Instant::now();
        let running: HashSet<&str> = p.running.iter().map(String::as_str).collect();
        rec.finished.retain(|id| running.contains(id.as_str()));
        rec.end_early_cancels(&running);
        let calls = (rec.calls.iter())
            .filter(|(id, c)| !running.contains(id.as_str()) && !c.cancelling)
            .map(|(id, c)| Call {
                id: id.clone(),
                op: c.op.clone(),
            })
            .collect();
        let cancel = (p.running.iter())
            .filter(|id| match rec.calls.get(*id) {
                Some(call) => call.cancelling,
                None => !rec.finished.contains(*id),
            })
            .cloned()
            .collect();
        Ok(PollAnswer { calls, cancel })
    }

    /// Output of a call. A `seq` already seen, or an unknown call, is
    /// ignored and acknowledged.
    pub fn lines(&self, l: Lines) -> Result<(), UnknownSession> {
        let mut inner = self.lock();
        let rec = Self::host_of(&mut inner, &l.session)?;
        if let Some(call) = rec.calls.get_mut(&l.call)
            && call.last_seq.is_none_or(|seen| l.seq > seen)
        {
            call.last_seq = Some(l.seq);
            // A handle that was dropped no longer listens.
            let _ = call.tx.send(CallEvent::Lines(l.lines));
        }
        Ok(())
    }

    /// A call finished. Repeated or unknown, it is ignored and acknowledged.
    pub fn done(&self, d: Done) -> Result<(), UnknownSession> {
        let mut inner = self.lock();
        let rec = Self::host_of(&mut inner, &d.session)?;
        if let Some(call) = rec.calls.remove(&d.call) {
            rec.finished.insert(d.call);
            // A handle that was dropped no longer listens.
            let _ = call.tx.send(CallEvent::Done(d.result));
        }
        Ok(())
    }

    fn host_of<'a>(inner: &'a mut Inner, session: &str) -> Result<&'a mut HostRec, UnknownSession> {
        let name = inner.sessions.get(session).ok_or(UnknownSession)?;
        inner.hosts.get_mut(name).ok_or(UnknownSession)
    }

    fn is_online(rec: &HostRec) -> bool {
        Instant::now() < rec.last_poll + ONLINE
    }

    /// Whether the host polled within a minute.
    pub fn online(&self, host: &str) -> bool {
        self.lock().hosts.get(host).is_some_and(Self::is_online)
    }

    /// How many tickets hold a slot of `host`: 0 for a host it does not
    /// know.
    pub fn held(&self, host: &str) -> usize {
        self.lock()
            .hosts
            .get(host)
            .map_or(0, |rec| rec.tickets.len())
    }

    /// The hosts that said hello since the daemon started, by name.
    pub fn hosts(&self) -> Vec<HostView> {
        (self.lock().hosts.iter())
            .map(|(name, rec)| HostView {
                name: name.clone(),
                platform: rec.platform.clone(),
                online: Self::is_online(rec),
                tickets: rec.tickets.iter().copied().collect(),
            })
            .collect()
    }

    /// The directory the host keeps its work under.
    pub fn root(&self, host: &str) -> Option<PathBuf> {
        self.lock().hosts.get(host).map(|rec| rec.root.clone())
    }

    /// Send `op` to `host`. Fails with `HostGone` when the host is offline.
    pub fn start(self: &Arc<Self>, host: &str, op: Op) -> Result<CallHandle> {
        let id = random_id();
        let (tx, rx) = mpsc::unbounded_channel();
        let session = {
            let mut inner = self.lock();
            let rec = (inner.hosts.get_mut(host))
                .filter(|rec| Self::is_online(rec))
                .ok_or_else(|| HostGone(host.to_string()))?;
            let call = CallRec {
                op,
                tx,
                last_seq: None,
                cancelling: false,
            };
            rec.calls.insert(id.clone(), call);
            rec.session.clone()
        };
        self.wake.notify_waiters();
        Ok(CallHandle {
            hub: Arc::clone(self),
            host: host.to_string(),
            session,
            id,
            rx,
        })
    }

    /// A slot on an online host that `usable` accepts, or only on `sticky`
    /// when given. A host has a free slot while it holds fewer tickets than
    /// `slots` says it runs at once: one whose number was lowered under what
    /// it holds keeps its tickets and takes no new one. A host at 0 takes no
    /// new ticket, but keeps one slot for its own (`sticky`), so that they
    /// finish one at a time (`slot_capacity`). A host that already
    /// holds `ticket` is not given it twice. Of the hosts with a free slot,
    /// the one that holds the fewest tickets is taken, so that the work
    /// spreads over the hosts; the first by name on a tie.
    pub fn reserve(
        self: &Arc<Self>,
        ticket: i64,
        sticky: Option<&str>,
        usable: &(dyn Fn(&str) -> bool + Sync),
        slots: &(dyn Fn(&str) -> usize + Sync),
    ) -> Option<Permit> {
        let mut inner = self.lock();
        let (name, rec) = (inner.hosts.iter_mut())
            .filter(|(name, rec)| {
                sticky.is_none_or(|s| s == name.as_str())
                    && rec.tickets.len() < slot_capacity(slots(name), sticky.is_some())
                    && !rec.tickets.contains(&ticket)
                    && Self::is_online(rec)
                    && usable(name)
            })
            .min_by_key(|(_, rec)| rec.tickets.len())?;
        rec.tickets.insert(ticket);
        Some(Permit {
            hub: Arc::clone(self),
            host: name.clone(),
            ticket,
        })
    }

    /// When the call's host counts as lost, or `None` if the session ended.
    fn lost_at(&self, host: &str, session: &str) -> Option<Instant> {
        let inner = self.lock();
        let rec = inner.hosts.get(host).filter(|r| r.session == session)?;
        Some(rec.last_poll + LOST)
    }

    /// Mark a call as to be stopped, and keep it.
    fn request_cancel(&self, host: &str, session: &str, id: &str) {
        let marked = {
            let mut inner = self.lock();
            (inner.hosts.get_mut(host))
                .filter(|r| r.session == session)
                .and_then(|r| r.calls.get_mut(id))
                .map(|call| call.cancelling = true)
                .is_some()
        };
        if marked {
            self.wake.notify_waiters();
        }
    }

    /// Drop a call: a host that still runs it is told to stop it.
    fn forget(&self, host: &str, session: &str, id: &str) {
        let removed = {
            let mut inner = self.lock();
            (inner.hosts.get_mut(host))
                .filter(|r| r.session == session)
                .is_some_and(|r| r.calls.remove(id).is_some())
        };
        if removed {
            self.wake.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::Exit;

    fn hello(hub: &Hub, name: &str, instance: &str) -> String {
        let h = Hello {
            protocol: 1,
            name: name.into(),
            instance: instance.into(),
            root: PathBuf::from("/root"),
            platform: "test".into(),
            version: "0".into(),
        };
        hub.hello(h).unwrap().session
    }

    fn poll(session: &str, running: &[&str]) -> Poll {
        Poll {
            session: session.into(),
            running: running.iter().map(ToString::to_string).collect(),
        }
    }

    fn op() -> Op {
        Op::Exists {
            path: PathBuf::from("/x"),
        }
    }

    async fn once(hub: &Hub, session: &str, running: &[&str]) -> PollAnswer {
        hub.poll(poll(session, running), Duration::ZERO)
            .await
            .unwrap()
    }

    fn lines(session: &str, call: &str, seq: u64, text: &str) -> Lines {
        Lines {
            session: session.into(),
            call: call.into(),
            seq,
            lines: vec![text.into()],
        }
    }

    fn done(session: &str, call: &str) -> Done {
        Done {
            session: session.into(),
            call: call.into(),
            result: Ok(Answer::Exited {
                exit: Exit::Code(0),
                stderr: String::new(),
            }),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_call_to_an_offline_host_fails_at_once() {
        let hub = Hub::new();
        let e = hub.start("mac", op()).unwrap_err();
        assert!(e.is::<HostGone>());
        hello(&hub, "mac", "i1");
        let _call = hub.start("mac", op()).unwrap();
        tokio::time::advance(ONLINE).await;
        assert!(!hub.online("mac"));
        assert!(hub.start("mac", op()).unwrap_err().is::<HostGone>());
    }

    #[tokio::test(start_paused = true)]
    async fn a_poll_answer_that_is_thrown_away_is_sent_again() {
        let hub = Hub::new();
        let s = hello(&hub, "mac", "i1");
        let handle = hub.start("mac", op()).unwrap();
        let first = once(&hub, &s, &[]).await;
        assert_eq!(first.calls.len(), 1);
        // The answer never reached the host: it lists nothing.
        let second = once(&hub, &s, &[]).await;
        assert_eq!(second.calls.len(), 1);
        assert_eq!(second.calls[0].id, first.calls[0].id);
        // Once it runs the call, the call is not sent again.
        let id = first.calls[0].id.as_str();
        let third = once(&hub, &s, &[id]).await;
        assert!(third.calls.is_empty() && third.cancel.is_empty());
        drop(handle);
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_lines_arrive_once_and_in_order() {
        let hub = Hub::new();
        let s = hello(&hub, "mac", "i1");
        let mut handle = hub.start("mac", op()).unwrap();
        let id = once(&hub, &s, &[]).await.calls[0].id.clone();
        hub.lines(lines(&s, &id, 0, "a")).unwrap();
        hub.lines(lines(&s, &id, 0, "a")).unwrap();
        hub.lines(lines(&s, &id, 1, "b")).unwrap();
        hub.lines(lines(&s, &id, 1, "b")).unwrap();
        hub.lines(lines(&s, "unknown", 0, "z")).unwrap();
        hub.done(done(&s, &id)).unwrap();
        let mut seen = Vec::new();
        loop {
            match handle.next().await {
                CallEvent::Lines(l) => seen.extend(l),
                CallEvent::Done(r) => {
                    assert!(r.is_ok());
                    break;
                }
                CallEvent::Gone(why) => {
                    seen.push(format!("gone: {why}"));
                    break;
                }
            }
        }
        assert_eq!(seen, ["a", "b"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_repeated_done_is_acknowledged_and_not_cancelled() {
        let hub = Hub::new();
        let s = hello(&hub, "mac", "i1");
        let mut handle = hub.start("mac", op()).unwrap();
        let id = once(&hub, &s, &[]).await.calls[0].id.clone();
        hub.done(done(&s, &id)).unwrap();
        hub.done(done(&s, &id)).unwrap();
        assert!(matches!(handle.next().await, CallEvent::Done(_)));
        // The host still lists it until it saw the acknowledgement.
        assert!(once(&hub, &s, &[&id]).await.cancel.is_empty());
        // After that it is not listed, and a stray listing is cancelled.
        assert!(once(&hub, &s, &[]).await.cancel.is_empty());
        assert_eq!(once(&hub, &s, &[&id]).await.cancel, [id]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_done_after_a_new_hello_is_refused_and_calls_fail() {
        let hub = Hub::new();
        let old = hello(&hub, "mac", "i1");
        let mut handle = hub.start("mac", op()).unwrap();
        let id = once(&hub, &old, &[]).await.calls[0].id.clone();
        let new = hello(&hub, "mac", "i1");
        assert_ne!(old, new);
        assert!(matches!(handle.next().await, CallEvent::Gone(_)));
        assert!(hub.done(done(&old, &id)).is_err());
        assert!(hub.lines(lines(&old, &id, 0, "a")).is_err());
        assert!(hub.poll(poll(&old, &[]), Duration::ZERO).await.is_err());
        // The new session never ran it: nothing is sent, nothing cancelled.
        let answer = once(&hub, &new, &[]).await;
        assert!(answer.calls.is_empty() && answer.cancel.is_empty());
        assert!(hub.done(done(&new, &id)).is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_held_poll_returns_at_once_for_a_new_call() {
        let hub = Hub::new();
        let s = hello(&hub, "mac", "i1");
        let waiting = {
            let hub = Arc::clone(&hub);
            tokio::spawn(async move { hub.poll(poll(&s, &[]), Duration::from_secs(25)).await })
        };
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        let start = Instant::now();
        let _handle = hub.start("mac", op()).unwrap();
        let answer = waiting.await.unwrap().unwrap();
        assert_eq!(answer.calls.len(), 1);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_held_poll_returns_at_once_for_a_cancellation() {
        let hub = Hub::new();
        let s = hello(&hub, "mac", "i1");
        let handle = hub.start("mac", op()).unwrap();
        let id = once(&hub, &s, &[]).await.calls[0].id.clone();
        let waiting = {
            let (hub, s, id) = (Arc::clone(&hub), s.clone(), id.clone());
            tokio::spawn(async move { hub.poll(poll(&s, &[&id]), Duration::from_secs(25)).await })
        };
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        let start = Instant::now();
        handle.cancel();
        let answer = waiting.await.unwrap().unwrap();
        assert_eq!(answer.cancel, [id]);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_poll_answers_empty_after_the_hold() {
        let hub = Hub::new();
        let s = hello(&hub, "mac", "i1");
        let answer = hub.poll(poll(&s, &[]), Duration::from_secs(25)).await;
        let answer = answer.unwrap();
        assert!(answer.calls.is_empty() && answer.cancel.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_a_handle_cancels_the_call() {
        let hub = Hub::new();
        let s = hello(&hub, "mac", "i1");
        let handle = hub.start("mac", op()).unwrap();
        let id = once(&hub, &s, &[]).await.calls[0].id.clone();
        drop(handle);
        assert_eq!(once(&hub, &s, &[&id]).await.cancel, [id]);
        assert!(once(&hub, &s, &[]).await.calls.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_fails_after_ten_minutes_without_a_poll() {
        let hub = Hub::new();
        let s = hello(&hub, "mac", "i1");
        let mut handle = hub.start("mac", op()).unwrap();
        let id = once(&hub, &s, &[]).await.calls[0].id.clone();
        // Polling keeps it alive past the first deadline.
        tokio::time::advance(LOST - Duration::from_secs(1)).await;
        once(&hub, &s, &[&id]).await;
        let start = Instant::now();
        let event = handle.next().await;
        assert!(matches!(event, CallEvent::Gone(_)));
        assert!(start.elapsed() >= LOST - Duration::from_secs(1));
        // The host that comes back is told to stop it.
        assert_eq!(once(&hub, &s, &[&id]).await.cancel, [id]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_name_in_use_is_refused_until_the_host_is_offline() {
        let hub = Hub::new();
        let s = hello(&hub, "mac", "i1");
        let other = Hello {
            protocol: 1,
            name: "mac".into(),
            instance: "i2".into(),
            root: PathBuf::new(),
            platform: "test".into(),
            version: "0".into(),
        };
        assert!(hub.hello(other.clone()).is_err());
        // The refused hello changed nothing.
        assert!(hub.poll(poll(&s, &[]), Duration::ZERO).await.is_ok());
        tokio::time::advance(ONLINE).await;
        assert!(hub.hello(other).is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn session_ids_and_call_ids_are_random() {
        let hub = Hub::new();
        let a = hello(&hub, "a", "i");
        let b = hello(&hub, "b", "i");
        assert_ne!(a, b);
        assert_eq!(a.len(), 32);
        let h1 = hub.start("a", op()).unwrap();
        let h2 = hub.start("a", op()).unwrap();
        assert_ne!(h1.id, h2.id);
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_is_reserved_for_one_ticket_until_the_permit_drops() {
        let hub = Hub::new();
        hello(&hub, "a", "i");
        hello(&hub, "b", "i");
        let any = |_: &str| true;
        let one = |_: &str| 1;
        let first = hub.reserve(1, None, &any, &one).unwrap();
        assert_eq!(first.host(), "a");
        let second = hub.reserve(2, None, &any, &one).unwrap();
        assert_eq!(second.host(), "b");
        assert!(hub.reserve(3, None, &any, &one).is_none());
        let tickets: Vec<_> = hub.hosts().into_iter().map(|h| h.tickets).collect();
        assert_eq!(tickets, [[1], [2]]);
        drop(first);
        assert!(hub.reserve(3, Some("b"), &any, &one).is_none());
        let third = hub.reserve(3, Some("a"), &any, &one).unwrap();
        assert_eq!(third.host(), "a");
        let only_b = |name: &str| name == "b";
        drop(second);
        assert_eq!(hub.reserve(4, None, &only_b, &one).unwrap().host(), "b");
        assert_eq!(hub.root("a"), Some(PathBuf::from("/root")));
        assert_eq!(hub.root("nope"), None);
    }

    #[tokio::test(start_paused = true)]
    async fn an_offline_host_is_not_reserved_and_changed_fires() {
        let hub = Hub::new();
        hello(&hub, "a", "i");
        tokio::time::advance(ONLINE).await;
        assert!(hub.reserve(1, None, &|_| true, &|_| 1).is_none());
        assert!(!hub.hosts()[0].online);
        let s = hello(&hub, "a", "i");
        // `hello` stored a wake for the scheduler.
        tokio::time::timeout(Duration::from_secs(1), hub.changed().notified())
            .await
            .unwrap();
        let permit = hub.reserve(1, None, &|_| true, &|_| 1).unwrap();
        drop(permit);
        tokio::time::timeout(Duration::from_secs(1), hub.changed().notified())
            .await
            .unwrap();
        assert!(hub.poll(poll(&s, &[]), Duration::ZERO).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_runs_as_many_tickets_as_its_slots_and_spreads_the_work() {
        let hub = Hub::new();
        hello(&hub, "a", "i");
        hello(&hub, "b", "i");
        let any = |_: &str| true;
        let slots = |name: &str| if name == "a" { 3 } else { 1 };
        // The least loaded host first, the first by name on a tie.
        let permits: Vec<_> = (1..=4)
            .map(|t| hub.reserve(t, None, &any, &slots).unwrap())
            .collect();
        let hosts: Vec<_> = permits.iter().map(Permit::host).collect();
        assert_eq!(hosts, ["a", "b", "a", "a"]);
        assert!(
            hub.reserve(5, None, &any, &slots).is_none(),
            "every slot is taken"
        );
        let held: Vec<_> = hub.hosts().into_iter().map(|h| h.tickets).collect();
        assert_eq!(held, [vec![1, 3, 4], vec![2]]);
        // Dropping one permit frees that slot only.
        let mut permits = permits.into_iter();
        let first = permits.next().unwrap();
        drop(first);
        assert_eq!(hub.hosts()[0].tickets, [3, 4]);
        assert_eq!(hub.reserve(5, None, &any, &slots).unwrap().host(), "a");
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_never_holds_one_ticket_twice() {
        let hub = Hub::new();
        hello(&hub, "a", "i");
        let any = |_: &str| true;
        let two = |_: &str| 2;
        let permit = hub.reserve(1, None, &any, &two).unwrap();
        assert!(hub.reserve(1, None, &any, &two).is_none());
        drop(permit);
        assert!(hub.hosts()[0].tickets.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_over_its_lowered_slots_keeps_its_tickets_and_takes_no_new_one() {
        let hub = Hub::new();
        hello(&hub, "a", "i");
        let any = |_: &str| true;
        let three = |_: &str| 3;
        let first = hub.reserve(1, None, &any, &three).unwrap();
        let second = hub.reserve(2, None, &any, &three).unwrap();
        let third = hub.reserve(3, None, &any, &three).unwrap();
        // A reload lowers the host to one slot while the three run.
        let one = |_: &str| 1;
        assert!(hub.reserve(4, None, &any, &one).is_none());
        assert_eq!(hub.hosts()[0].tickets, [1, 2, 3], "no ticket is dropped");
        drop(first);
        drop(second);
        assert!(hub.reserve(4, None, &any, &one).is_none(), "still at one");
        drop(third);
        assert_eq!(hub.reserve(4, None, &any, &one).unwrap().host(), "a");
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_at_zero_takes_its_own_tickets_one_at_a_time_and_no_new_one() {
        let hub = Hub::new();
        hello(&hub, "a", "i");
        let any = |_: &str| true;
        let zero = |_: &str| 0;
        assert!(hub.reserve(1, None, &any, &zero).is_none(), "no new ticket");
        let own = hub.reserve(2, Some("a"), &any, &zero).unwrap();
        assert!(
            hub.reserve(3, Some("a"), &any, &zero).is_none(),
            "one at a time"
        );
        drop(own);
        assert_eq!(hub.reserve(3, Some("a"), &any, &zero).unwrap().host(), "a");
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_hello_keeps_every_ticket_that_holds_the_host() {
        let hub = Hub::new();
        hello(&hub, "a", "i1");
        let any = |_: &str| true;
        let two = |_: &str| 2;
        let first = hub.reserve(1, None, &any, &two).unwrap();
        let second = hub.reserve(2, None, &any, &two).unwrap();
        // The host restarts and says hello again.
        tokio::time::advance(ONLINE).await;
        hello(&hub, "a", "i2");
        assert_eq!(hub.hosts()[0].tickets, [1, 2]);
        assert!(
            hub.reserve(3, None, &any, &two).is_none(),
            "both slots still held"
        );
        drop(second);
        assert_eq!(hub.hosts()[0].tickets, [1]);
        drop(first);
        assert!(hub.hosts()[0].tickets.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_host_fails_the_calls_of_every_ticket_it_runs() {
        let hub = Hub::new();
        let s = hello(&hub, "mac", "i1");
        let two = |_: &str| 2;
        let _first = hub.reserve(1, None, &|_| true, &two).unwrap();
        let _second = hub.reserve(2, None, &|_| true, &two).unwrap();
        let mut one = hub.start("mac", op()).unwrap();
        let mut other = hub.start("mac", op()).unwrap();
        assert_eq!(once(&hub, &s, &[]).await.calls.len(), 2);
        // The host stops polling: both tickets' calls fail.
        assert!(matches!(one.next().await, CallEvent::Gone(_)));
        assert!(matches!(other.next().await, CallEvent::Gone(_)));
    }

    #[tokio::test(start_paused = true)]
    async fn close_ends_held_polls_and_refuses_hello() {
        let hub = Hub::new();
        let s = hello(&hub, "mac", "i1");
        let mut handle = hub.start("mac", op()).unwrap();
        let id = once(&hub, &s, &[]).await.calls[0].id.clone();
        let waiting = {
            let (hub, s, id) = (Arc::clone(&hub), s.clone(), id.clone());
            tokio::spawn(async move { hub.poll(poll(&s, &[&id]), Duration::from_secs(25)).await })
        };
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        hub.close();
        let result = waiting.await.unwrap();
        assert!(result.is_err(), "held poll ended with an error after close");
        assert!(matches!(handle.next().await, CallEvent::Gone(_)));
        let h = Hello {
            protocol: 1,
            name: "mac".into(),
            instance: "i1".into(),
            root: PathBuf::new(),
            platform: "test".into(),
            version: "0".into(),
        };
        assert!(matches!(hub.hello(h), Err(super::HelloError::Closed(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancel_before_the_host_received_the_call_ends_at_once() {
        let hub = Hub::new();
        let s = hello(&hub, "mac", "i1");
        let mut handle = hub.start("mac", op()).unwrap();
        // The host has not polled yet: it does not know about the call.
        handle.request_cancel();
        // A poll triggers the early cancel.
        once(&hub, &s, &[]).await;
        let event = handle.next().await;
        assert!(
            matches!(
                &event,
                CallEvent::Done(Ok(Answer::Exited {
                    exit: Exit::Cancelled,
                    ..
                }))
            ),
            "expected Done(Cancelled), got {event:?}"
        );
    }
}
