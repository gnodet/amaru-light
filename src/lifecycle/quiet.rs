//! Waiting until people are done writing before acting on what they wrote.
//!
//! A person who writes single comments one after the other gets one answer to
//! all of them, not one per comment: the work starts once nothing new came for
//! a quiet period, and at the latest [`QUIET_LIMIT`] after the first one.
//! The review of the ticket's own pull request uses it (`review.quiet_period`),
//! and so will the reviews of other people's pull requests.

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
}
