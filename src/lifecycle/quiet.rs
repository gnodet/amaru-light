//! Waiting until people are done writing before acting on what they wrote.
//!
//! A person who writes single comments one after the other gets one answer to
//! all of them, not one per comment: the work starts once nothing new came for
//! a quiet period, and at the latest [`QUIET_LIMIT`] after the first one.
//! The review of the ticket's own pull request uses it (`review.quiet_period`),
//! for its reviewers, and the review of other people's pull requests
//! (`pr_review.quiet_period`), for the author's answers and pushes.

use crate::ticket::ReviewWait;
use chrono::{DateTime, Duration, Utc};

/// How long a wait lasts at most, however often people write.
pub(super) const QUIET_LIMIT: Duration = Duration::hours(1);

/// Whether to act now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Quiet {
    Now,
    /// Not before this time.
    Until(DateTime<Utc>),
}

/// When to act on what came since `since`, the newest at `last`: `period` after
/// `last`, and `limit` after `since` at the latest. A zero `period` never waits.
pub(super) fn quiet(
    since: DateTime<Utc>,
    last: DateTime<Utc>,
    period: Duration,
    limit: Duration,
    now: DateTime<Utc>,
) -> Quiet {
    if period <= Duration::zero() {
        return Quiet::Now;
    }
    let until = (last + period).min(since + limit);
    if until > now {
        Quiet::Until(until)
    } else {
        Quiet::Now
    }
}

/// [`quiet`] as a time: when the wait ends.
pub(super) fn until(since: DateTime<Utc>, last: DateTime<Utc>, period: Duration) -> DateTime<Utc> {
    (last + period).min(since + QUIET_LIMIT)
}

/// What a poll does with the items that wait.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Held {
    /// Act now.
    Now,
    /// Keep `wait` and act at `until`; `new` are the items seen for the first
    /// time, which moved it.
    Wait {
        wait: ReviewWait,
        until: DateTime<Utc>,
        new: Vec<String>,
    },
}

/// Whether to act on `pending`, the ids of what is new and still there, or to
/// go on with `wait`, what the last poll kept. A wait keeps only the items
/// still pending, and one whose items are all gone starts again with the new
/// ones. Each item moves the end of the wait once, when it is first seen
/// (`now`). A zero `period` never waits, and nothing pending never waits.
pub(super) fn hold(
    wait: Option<ReviewWait>,
    pending: &[String],
    period: Duration,
    now: DateTime<Utc>,
) -> Held {
    if period <= Duration::zero() {
        return Held::Now;
    }
    let mut wait = match wait {
        Some(mut wait) if wait.seen.iter().any(|id| pending.contains(id)) => {
            wait.seen.retain(|id| pending.contains(id));
            wait
        }
        _ => ReviewWait {
            since: now,
            last: now,
            seen: Vec::new(),
        },
    };
    let new: Vec<String> = pending
        .iter()
        .filter(|id| !wait.seen.contains(id))
        .cloned()
        .collect();
    if !new.is_empty() {
        wait.last = now;
        wait.seen.extend(new.iter().cloned());
    }
    if wait.seen.is_empty() {
        return Held::Now;
    }
    match quiet(wait.since, wait.last, period, QUIET_LIMIT, now) {
        Quiet::Now => Held::Now,
        Quiet::Until(until) => Held::Wait { wait, until, new },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::UNIX_EPOCH + Duration::minutes(minutes)
    }

    const PERIOD: Duration = Duration::minutes(10);

    #[test]
    fn each_new_item_moves_the_end_of_the_wait() {
        assert_eq!(
            quiet(at(0), at(0), PERIOD, QUIET_LIMIT, at(1)),
            Quiet::Until(at(10))
        );
        assert_eq!(
            quiet(at(0), at(8), PERIOD, QUIET_LIMIT, at(9)),
            Quiet::Until(at(18))
        );
        assert_eq!(quiet(at(0), at(8), PERIOD, QUIET_LIMIT, at(18)), Quiet::Now);
    }

    #[test]
    fn the_upper_limit_ends_a_wait_that_never_goes_quiet() {
        assert_eq!(
            quiet(at(0), at(55), PERIOD, QUIET_LIMIT, at(56)),
            Quiet::Until(at(60))
        );
        assert_eq!(
            quiet(at(0), at(59), PERIOD, QUIET_LIMIT, at(60)),
            Quiet::Now
        );
        assert_eq!(until(at(0), at(59), PERIOD), at(60));
    }

    #[test]
    fn no_period_never_waits() {
        assert_eq!(
            quiet(at(0), at(0), Duration::zero(), QUIET_LIMIT, at(0)),
            Quiet::Now
        );
    }

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|&id| id.to_owned()).collect()
    }

    /// Hold `pending` at `minute`, with what the last poll kept in `wait`.
    fn hold_at(wait: &mut Option<ReviewWait>, pending: &[&str], minute: i64) -> Option<i64> {
        match hold(wait.take(), &ids(pending), PERIOD, at(minute)) {
            Held::Now => None,
            Held::Wait {
                wait: kept, until, ..
            } => {
                *wait = Some(kept);
                Some((until - at(0)).num_minutes())
            }
        }
    }

    #[test]
    fn a_wait_keeps_its_start_and_moves_with_each_new_item() {
        let mut wait = None;
        assert_eq!(hold_at(&mut wait, &["a"], 0), Some(10));
        assert_eq!(hold_at(&mut wait, &["a"], 5), Some(10), "seen before");
        assert_eq!(hold_at(&mut wait, &["a", "b"], 6), Some(16));
        assert_eq!(hold_at(&mut wait, &["a", "b"], 16), None);
    }

    #[test]
    fn a_wait_whose_items_are_gone_starts_again() {
        let mut wait = None;
        assert_eq!(hold_at(&mut wait, &["a"], 0), Some(10));
        assert_eq!(hold_at(&mut wait, &["b"], 50), Some(60));
        assert_eq!(wait.as_ref().unwrap().seen, ids(&["b"]));
        assert_eq!(hold_at(&mut wait, &[], 51), None, "nothing to wait for");
    }

    #[test]
    fn no_period_and_nothing_pending_act_now() {
        let now = hold(None, &ids(&["a"]), Duration::zero(), at(0));
        assert_eq!(now, Held::Now);
        assert_eq!(hold(None, &[], PERIOD, at(0)), Held::Now);
    }
}
