//! Leaving alone what waits for an account's usage limit to reset
//! (`crate::lifecycle::limit` records the limits).

use super::{Scheduler, log};
use crate::ticket::Ticket;
use anyhow::Result;
use chrono::{DateTime, Utc};

impl Scheduler {
    /// Forget the limits that are over at `now`, and say so.
    ///
    /// `now` is also what the rest of the poll's [`waits_for_limit`]
    /// checks use (`poll`, `dispatch`): asking both questions at the same
    /// instant keeps them from disagreeing when a reset falls between two
    /// separate reads of the clock, which would otherwise start a ticket
    /// and leave its limit in the store until the next poll.
    ///
    /// [`waits_for_limit`]: Self::waits_for_limit
    pub(super) fn lift_limits(&self, now: DateTime<Utc>) -> Result<()> {
        let store = &self.svc().store;
        for limit in store.usage_limits()? {
            if !limit.holds(now) {
                store.clear_usage_limit(&limit.account)?;
                log(&format!(
                    "the usage limit of {} is over: starting its work again",
                    limit.logged_name()
                ));
            }
        }
        Ok(())
    }

    /// Whether `ticket` must not start for want of usage at `now`, as the
    /// page shows it.
    pub(super) fn waits_for_limit(&self, ticket: &Ticket, now: DateTime<Utc>) -> bool {
        let svc = self.svc();
        let Some(project) = svc.settings.project(&ticket.repo) else {
            return false;
        };
        // Starting the ticket after a failed read is safe: a turn on a
        // limited account is refused before the CLI starts.
        svc.waits_for_limit(project, ticket, now)
            .unwrap_or_else(|e| {
                log(&format!(
                    "{}: cannot tell whether it waits for a usage limit: {e:#}",
                    ticket.reference()
                ));
                None
            })
            .is_some()
    }

    /// Whether all of the agents `names` have usage left. When the database
    /// cannot say, they are taken to: a turn is refused if not.
    pub(super) fn have_usage(&self, names: &[String]) -> bool {
        match self.svc().limits_of(names, Utc::now()) {
            Ok(limits) => limits.is_empty(),
            Err(e) => {
                log(&format!("cannot read the usage limits: {e:#}"));
                true
            }
        }
    }
}

#[cfg(test)]
mod tests;
