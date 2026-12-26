//! What changed, for the open web pages.
//!
//! The store and the few parts that keep state outside it publish a
//! [`Notice`] for each change: what kind of thing changed and its id, never
//! the data. `GET /api/live` (`src/web/changes.rs`) passes them on, and the
//! page asks the API again for what it shows. The latest notices are kept, so
//! a page that lost its connection gets the ones it missed; one that missed
//! more than are kept, or that knew an earlier run of the daemon, is told to
//! read everything again ([`Notice::Resync`]).

use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;

/// Notices kept for the pages that reconnect or read slowly.
const KEPT: usize = 1_000;
/// A page that connects for the first time also gets the notices of this
/// long ago: it read its data a moment before it connected. The page waits
/// less than this for its first connection before it reads everything again
/// (`FRESH_MS` in `web/src/lib/api/live.ts`).
const RECENT: Duration = Duration::from_secs(15);

/// Something that changed: its kind and ids only. The page maps each one to
/// what it reads again (`web/src/lib/api/notices.ts`).
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Notice {
    /// A ticket's row, what waits for its agent, or why it does not run now: a
    /// rest after an error, a usage limit or its place in the queue for a slot.
    Ticket {
        id: i64,
    },
    /// A ticket's event log, up to the event `last`; the run and step the
    /// event belongs to, if any. With `changed`, `last` is an older event
    /// that was written again, as a tool's when its output arrives: a page
    /// that has it must read it once more.
    Events {
        ticket: i64,
        last: i64,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        changed: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        run: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        step: Option<i64>,
    },
    Run {
        id: i64,
        ticket: i64,
    },
    Step {
        run: i64,
        step: i64,
        ticket: i64,
    },
    /// Costs were recorded, of a ticket or of a job without one.
    Costs {
        #[serde(skip_serializing_if = "Option::is_none")]
        ticket: Option<i64>,
    },
    /// A cron job or its logs; no id when old logs were deleted.
    Cron {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<i64>,
    },
    /// Something set on the page or in the daemon file.
    Config {
        what: Config,
    },
    /// The output or the end of an account's sign-in.
    SignIn {
        account: String,
    },
    /// The output or the end of a runtime's install or uninstall.
    Install {
        runtime: String,
    },
    /// Worktrees were deleted.
    Worktrees,
    /// A notification was added, changed, read, resolved or deleted
    /// (`crate::notify`): ask for the list and the unread count again.
    Notifications,
    /// Anything may have changed: read everything again.
    Resync,
}

/// The settings a [`Notice::Config`] is about.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Config {
    Projects,
    Runtimes,
    Accounts,
    /// Roles, resources, profiles and the agents chosen for work.
    Agents,
    Mcp,
    Workflows,
    Secrets,
    /// The policy, the setup, a usage limit, or the settings as a whole after a
    /// reload.
    Settings,
}

/// The latest notices, numbered from 1.
#[derive(Debug, Default)]
struct Kept {
    notices: VecDeque<(Instant, Notice)>,
    /// The number of the newest notice.
    latest: u64,
    /// The daemon stops: no reader waits any more.
    closed: bool,
}

impl Kept {
    /// The number of the notice before the oldest one kept.
    fn before_oldest(&self) -> u64 {
        self.latest.saturating_sub(self.notices.len() as u64)
    }

    /// The notice after number `seen`, with its own number.
    fn after(&self, seen: u64) -> Option<(u64, Notice)> {
        if seen >= self.latest {
            return None;
        }
        let Some(skip) = seen.checked_sub(self.before_oldest()) else {
            return Some((self.latest, Notice::Resync));
        };
        let (_, notice) = self.notices.get(usize::try_from(skip).ok()?)?;
        Some((seen + 1, notice.clone()))
    }
}

/// Collects the notices and wakes the pages' readers. Publishing never
/// waits for them.
#[derive(Debug)]
pub struct Changes {
    kept: Mutex<Kept>,
    wake: watch::Sender<()>,
    /// Tells the numbers of this run of the daemon from an earlier one's.
    epoch: String,
}

impl Default for Changes {
    fn default() -> Self {
        Self {
            kept: Mutex::default(),
            wake: watch::Sender::new(()),
            epoch: chrono::Utc::now().timestamp_micros().to_string(),
        }
    }
}

impl Changes {
    pub fn publish(&self, notice: Notice) {
        {
            let mut kept = crate::scheduler::lock(&self.kept);
            if kept.notices.len() == KEPT {
                kept.notices.pop_front();
            }
            kept.notices.push_back((Instant::now(), notice));
            kept.latest += 1;
        }
        self.wake.send_replace(());
    }

    /// Whether a page is connected.
    pub fn watched(&self) -> bool {
        self.wake.receiver_count() > 0
    }

    /// End every reader, so that their connections do not keep a stopping
    /// daemon up.
    pub fn close(&self) {
        crate::scheduler::lock(&self.kept).closed = true;
        self.wake.send_replace(());
    }

    /// Read on after the notice `last` names (see [`Reader::id`]), or from
    /// a moment ago without one.
    pub fn read(self: &Arc<Self>, last: Option<&str>) -> Reader {
        let wake = self.wake.subscribe();
        let kept = crate::scheduler::lock(&self.kept);
        let known = last.and_then(|id| {
            let (epoch, number) = id.split_once('-')?;
            let number = number.parse().ok()?;
            (epoch == self.epoch && number <= kept.latest).then_some(number)
        });
        let seen = known.unwrap_or_else(|| match last {
            Some(_) => kept.latest,
            None => {
                let recent = kept.notices.iter().rev();
                let recent = recent.take_while(|(at, _)| at.elapsed() < RECENT);
                kept.latest.saturating_sub(recent.count() as u64)
            }
        });
        Reader {
            changes: Arc::clone(self),
            wake,
            seen,
            lost: last.is_some() && known.is_none(),
        }
    }
}

/// One page's place in the notices.
#[derive(Debug)]
pub struct Reader {
    changes: Arc<Changes>,
    wake: watch::Receiver<()>,
    seen: u64,
    /// The page named a notice nobody knows: it reads everything again.
    lost: bool,
}

impl Reader {
    /// Names the last notice read, for [`Changes::read`].
    pub fn id(&self) -> String {
        format!("{}-{}", self.changes.epoch, self.seen)
    }

    /// The next notice, once there is one; `None` when the daemon stops.
    pub async fn next(&mut self) -> Option<Notice> {
        loop {
            // Marked before looking, so that a notice published right after
            // wakes the wait below.
            self.wake.borrow_and_update();
            {
                let kept = crate::scheduler::lock(&self.changes.kept);
                if kept.closed {
                    return None;
                }
                if std::mem::take(&mut self.lost) {
                    return Some(Notice::Resync);
                }
                if let Some((number, notice)) = kept.after(self.seen) {
                    self.seen = number;
                    return Some(notice);
                }
            }
            self.wake.changed().await.ok()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket(id: i64) -> Notice {
        Notice::Ticket { id }
    }

    /// The notices waiting for `reader` now.
    async fn waiting(reader: &mut Reader) -> Vec<Notice> {
        let mut all = Vec::new();
        while let Ok(Some(n)) = tokio::time::timeout(Duration::from_millis(20), reader.next()).await
        {
            all.push(n);
        }
        all
    }

    #[tokio::test]
    async fn a_reader_goes_on_where_it_stopped() {
        let changes = Arc::new(Changes::default());
        changes.publish(ticket(1));
        let mut first = changes.read(None);
        assert!(changes.watched());
        assert_eq!(waiting(&mut first).await, [ticket(1)], "a moment ago");
        let id = first.id();
        drop(first);
        assert!(!changes.watched());
        changes.publish(ticket(2));
        changes.publish(ticket(3));
        let mut again = changes.read(Some(&id));
        assert_eq!(again.id(), id);
        assert_eq!(waiting(&mut again).await, [ticket(2), ticket(3)]);
    }

    #[tokio::test]
    async fn a_waiting_reader_wakes() {
        let changes = Arc::new(Changes::default());
        let mut reader = changes.read(None);
        let waits = tokio::spawn(async move { reader.next().await });
        tokio::task::yield_now().await;
        changes.publish(ticket(1));
        assert_eq!(waits.await.unwrap(), Some(ticket(1)));
    }

    #[tokio::test]
    async fn a_reader_that_fell_behind_reads_everything_again_once() {
        let changes = Arc::new(Changes::default());
        let mut slow = changes.read(None);
        for id in 0..i64::try_from(KEPT).unwrap() {
            changes.publish(ticket(id));
        }
        let mut kept_up = changes.read(Some(&slow.id()));
        assert_eq!(kept_up.next().await, Some(ticket(0)), "all are kept");
        changes.publish(ticket(-1));
        assert_eq!(waiting(&mut slow).await, [Notice::Resync]);
        changes.publish(ticket(-2));
        assert_eq!(waiting(&mut slow).await, [ticket(-2)]);
    }

    #[tokio::test]
    async fn a_page_of_an_earlier_daemon_reads_everything_again_once() {
        let changes = Arc::new(Changes::default());
        changes.publish(ticket(1));
        for unknown in ["1-1", "nonsense", &format!("{}-9", changes.epoch)] {
            let mut reader = changes.read(Some(unknown));
            assert_eq!(waiting(&mut reader).await, [Notice::Resync], "{unknown}");
        }
    }

    #[tokio::test]
    async fn readers_end_when_the_daemon_stops() {
        let changes = Arc::new(Changes::default());
        let mut reader = changes.read(None);
        let waits = tokio::spawn(async move { reader.next().await });
        tokio::task::yield_now().await;
        changes.close();
        assert_eq!(waits.await.unwrap(), None);
    }
}
