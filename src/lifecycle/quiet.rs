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

/// `kept`, with only the items still pending, or a new wait that starts when
/// the first of `new` was written; its end moved to the latest of `new`. A
/// clock of the forge ahead of the daemon's does not wait longer.
fn kept_or_new(
    kept: Option<ReviewWait>,
    new: &[&Item],
    is_pending: &dyn Fn(&String) -> bool,
    now: DateTime<Utc>,
) -> ReviewWait {
    let times = || new.iter().map(|(_, at)| (*at).min(now));
    let mut wait = kept.map_or_else(
        || {
            let first = times().min().unwrap_or(now);
            ReviewWait {
                since: first,
                last: first,
                seen: Vec::new(),
            }
        },
        |mut wait| {
            wait.seen.retain(|id| is_pending(id));
            wait
        },
    );
    wait.last = times().fold(wait.last, DateTime::max);
    wait
}

/// Something to wait on: its id, and when it was written.
pub(super) type Item = (String, DateTime<Utc>);

/// Whether to act on `pending`, the ids of what is new and still there, each
/// with when it was written, or to go on with `wait`, what the last poll kept.
/// A wait keeps only the items still pending, and one whose items are all
/// gone starts again with the new ones. Each item moves the end of the wait
/// once, when it is first seen, to when it was written: `now` when the caller
/// cannot tell. A zero `period` never waits, and nothing pending never waits.
pub(super) fn hold(
    wait: Option<ReviewWait>,
    pending: &[Item],
    period: Duration,
    now: DateTime<Utc>,
) -> Held {
    if period <= Duration::zero() {
        return Held::Now;
    }
    let is_pending = |id: &String| pending.iter().any(|(p, _)| p == id);
    let kept = wait.filter(|w| w.seen.iter().any(is_pending));
    let new: Vec<&Item> = pending
        .iter()
        .filter(|(id, _)| !kept.as_ref().is_some_and(|w| w.seen.contains(id)))
        .collect();
    let mut wait = kept_or_new(kept, &new, &is_pending, now);
    let new: Vec<String> = new.into_iter().map(|(id, _)| id.clone()).collect();
    wait.seen.extend(new.iter().cloned());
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

    /// `ids`, each written at `minute`.
    fn written(ids: &[&str], minute: i64) -> Vec<(String, DateTime<Utc>)> {
        ids.iter().map(|&id| (id.to_owned(), at(minute))).collect()
    }

    /// Hold `pending` at `minute`, with what the last poll kept in `wait`.
    fn hold_at(wait: &mut Option<ReviewWait>, pending: &[&str], minute: i64) -> Option<i64> {
        match hold(wait.take(), &written(pending, minute), PERIOD, at(minute)) {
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
    fn a_wait_counts_from_when_each_item_was_written() {
        // Written at minute 2 and 4, first seen at minute 5.
        let pending = [("a".to_owned(), at(2)), ("b".to_owned(), at(4))];
        let held = hold(None, &pending, PERIOD, at(5));
        let Held::Wait { wait, until, .. } = held else {
            unreachable!("waits: {held:?}");
        };
        assert_eq!((wait.since, wait.last, until), (at(2), at(4), at(14)));
        // Written long before it was seen: no wait left.
        let late = [("c".to_owned(), at(0))];
        assert_eq!(hold(None, &late, PERIOD, at(30)), Held::Now);
        // A time in the future counts as now.
        let ahead = [("d".to_owned(), at(50))];
        let held = hold(None, &ahead, PERIOD, at(40));
        assert!(
            matches!(held, Held::Wait { until, .. } if until == at(50)),
            "{held:?}"
        );
    }

    #[test]
    fn no_period_and_nothing_pending_act_now() {
        let now = hold(None, &written(&["a"], 0), Duration::zero(), at(0));
        assert_eq!(now, Held::Now);
        assert_eq!(hold(None, &[], PERIOD, at(0)), Held::Now);
    }
}
