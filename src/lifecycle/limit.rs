//! Usage limits of the accounts the agents run on.
//!
//! A limit belongs to the login, whichever runtimes, profiles and tickets
//! share it: the first turn that hits it records it for all of them. It is
//! kept in the database, so that a restart waits for the reset too. Until
//! then no turn starts on that login (`Job::run_agent`), and the scheduler
//! leaves the tickets alone whose next step needs it. Waiting is neither an
//! error nor a review round.

use super::{Job, Phase, Resolved, Services, graph, turn::Session};
use crate::{
    agent::Limit, db::UsageLimit, scheduler::lock, settings::ProjectSettings, ticket::Ticket,
};
use anyhow::Result;
use chrono::{Duration, Utc};
use serde_json::json;
use std::fmt;

/// How long to wait for a limit that does not say when it resets, before
/// a turn finds out whether it did.
const UNKNOWN_WAIT: Duration = Duration::minutes(30);

/// A turn did not run, or did not finish, because its account has no usage
/// left. Not the ticket's fault: the scheduler starts the ticket again after
/// the reset.
#[derive(Debug)]
pub struct UsageLimited {
    /// The agent the turn was for.
    pub agent: String,
    pub limit: UsageLimit,
    /// `limit.until`, in the time zone of the settings.
    pub until: String,
    /// The session the turn worked in before it hit the limit, if it got to
    /// do anything.
    pub session: Option<String>,
}

/// Why a ticket stopped at a usage limit. Its next step may not tell that it
/// waits: a plan or publish step finds out only as it runs that it needs an
/// agent. Kept in memory: after a restart the ticket starts once, and is
/// refused before the CLI starts.
#[derive(Debug)]
pub struct LimitStop {
    /// The agent that was refused.
    agent: String,
    /// `Services::agents_now` when the ticket started.
    had: Vec<String>,
}

impl fmt::Display for UsageLimited {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (until, message) = (&self.until, self.limit.said());
        let name = self.limit.logged_name();
        write!(
            f,
            "{name} hit its usage limit; work goes on at {until}: {message}"
        )
    }
}

impl std::error::Error for UsageLimited {}

impl Services {
    /// The usage limit that holds now for the login `resolved` runs with.
    pub fn limit_on(&self, resolved: &Resolved) -> Result<Option<UsageLimit>> {
        let limit = self.store.usage_limit(&resolved.login())?;
        Ok(limit.filter(UsageLimit::holds))
    }

    /// Record a limit a turn hit. One that holds longer stays: a weekly
    /// limit is not over with the 5-hour one.
    pub fn record_limit(&self, resolved: &Resolved, hit: &Limit) -> Result<UsageLimit> {
        let now = Utc::now();
        let limit = UsageLimit {
            account: resolved.login(),
            name: self.account_name(&resolved.account)?,
            message: hit.message.clone(),
            hit_at: now,
            resets_at: hit.resets_at,
            until: hit.resets_at.unwrap_or(now + UNKNOWN_WAIT),
        };
        if let Some(kept) = self.limit_on(resolved)?.filter(|k| k.until > limit.until) {
            return Ok(kept);
        }
        self.store.save_usage_limit(&limit)?;
        crate::scheduler::log(&format!(
            "{} hit its usage limit: no turn starts on it before {}",
            limit.logged_name(),
            self.settings.daemon.local_time(limit.until)
        ));
        Ok(limit)
    }

    /// The limits that hold for the agents `names`, each once.
    pub fn limits_of(&self, names: &[String]) -> Result<Vec<UsageLimit>> {
        let mut found: Vec<UsageLimit> = Vec::new();
        if !self.any_limit()? {
            return Ok(found);
        }
        for name in names {
            // One that is not defined any more fails its own turn, which
            // says why.
            let Ok(resolved) = self.resolve(name) else {
                continue;
            };
            let limit = self.limit_on(&resolved)?;
            found.extend(limit.filter(|l| found.iter().all(|f| f.account != l.account)));
        }
        Ok(found)
    }

    /// The limits that hold for the agents that work or review on `project`.
    pub fn project_limits(&self, project: &ProjectSettings) -> Result<Vec<UsageLimit>> {
        let mut names = self.project_agents(project)?;
        if project.pr_review.enabled {
            names.extend(self.new_reviewers(project)?);
        }
        self.limits_of(&names)
    }

    /// The agents a person can change to get the work on `ticket` off a limited
    /// account: its own and its reviewer.
    fn agents_now(&self, ticket: &Ticket) -> Result<Vec<String>> {
        let Some(project) = self.settings.project(&ticket.repo) else {
            return Ok(Vec::new());
        };
        Ok(vec![
            self.ticket_agent(project, ticket)?,
            self.phase_agent(project, ticket, Phase::Review)?,
        ])
    }

    /// Forget what stopped `ticket`, which starts now; its `agents_now`.
    pub fn forget_stop(&self, ticket: &Ticket) -> Result<Vec<String>> {
        lock(&self.limit_stops).remove(&ticket.id);
        self.agents_now(ticket)
    }

    /// Remember that `limited` stopped the ticket, whose agents were `had` when
    /// it started.
    pub fn stop_at_limit(&self, ticket: i64, limited: &UsageLimited, had: Vec<String>) {
        let agent = limited.agent.clone();
        lock(&self.limit_stops).insert(ticket, LimitStop { agent, had });
    }

    /// The limit that stopped `ticket`, while it still does: not once the
    /// ticket has another agent, or the agent another account.
    fn stopped_at(&self, ticket: &Ticket) -> Result<Option<UsageLimit>> {
        let stop = lock(&self.limit_stops)
            .get(&ticket.id)
            .map(|s| (s.agent.clone(), s.had.clone()));
        match stop {
            Some((agent, had)) if had == self.agents_now(ticket)? => self.limit_for(ticket, &agent),
            _ => Ok(None),
        }
    }

    /// The limit that holds for a turn of `agent` on `ticket`. None for an agent
    /// that is not defined any more: it fails its own turn, which says why.
    fn limit_for(&self, ticket: &Ticket, agent: &str) -> Result<Option<UsageLimit>> {
        let own = ticket.session_agent.as_deref() == Some(agent);
        let pin = ticket.session_pin.as_deref().filter(|_| own);
        match self.resolve_pinned(agent, pin) {
            Ok(resolved) => self.limit_on(&resolved),
            Err(_) => Ok(None),
        }
    }

    /// The limit `ticket` waits for: the one that stopped it, else the first to
    /// end, when none of the agents its next step could start with has usage
    /// left. A step that needs no agent, such as the checks or a push, waits for
    /// none.
    pub fn waits_for_limit(
        &self,
        project: &ProjectSettings,
        ticket: &Ticket,
    ) -> Result<Option<UsageLimit>> {
        if !ticket.state.needs_slot() || !self.any_limit()? {
            return Ok(None);
        }
        if let Some(limit) = self.stopped_at(ticket)? {
            return Ok(Some(limit));
        }
        let mut first: Option<UsageLimit> = None;
        for agent in graph::next_agents(self, project, ticket)? {
            let Some(limit) = self.limit_for(ticket, &agent)? else {
                return Ok(None);
            };
            if first.as_ref().is_none_or(|f| limit.until < f.until) {
                first = Some(limit);
            }
        }
        Ok(first)
    }

    /// Whether any limit holds: asked first, as most of the time none does.
    fn any_limit(&self) -> Result<bool> {
        Ok(self.store.usage_limits()?.iter().any(UsageLimit::holds))
    }
}

impl Job<'_> {
    /// Refuse a turn on a login that has no usage left.
    pub(super) fn within_limit(&self, agent: &str, resolved: &Resolved) -> Result<()> {
        let Some(limit) = self.svc.limit_on(resolved)? else {
            return Ok(());
        };
        self.limited(agent, limit, None, false)
    }

    /// The error of a turn that hit `hit`, recorded for every ticket on the
    /// same login.
    pub(super) fn hit_limit(
        &self,
        agent: &str,
        resolved: &Resolved,
        hit: &Limit,
        session: Option<String>,
    ) -> Result<()> {
        let limit = self.svc.record_limit(resolved, hit)?;
        self.limited(agent, limit, session, true)
    }

    fn limited(
        &self,
        agent: &str,
        limit: UsageLimit,
        session: Option<String>,
        started: bool,
    ) -> Result<()> {
        self.event(
            "AGENT_LIMITED",
            &json!({ "agent": agent, "account": limit.logged_name(), "resets_at": limit.resets_at,
                     "until": limit.until, "message": limit.message, "started": started }),
        )?;
        let agent = agent.to_owned();
        let until = self.svc.settings.daemon.local_time(limit.until);
        Err(UsageLimited {
            agent,
            limit,
            until,
            session,
        }
        .into())
    }

    /// Keep what a turn that hit a limit leaves behind. The session it
    /// worked in is the one to resume; one it only opened is not. Without a
    /// session to resume, the guidance in the turn's prompt is lost with it,
    /// and waits for the next turn instead.
    pub(super) fn keep_after_limit(
        &mut self,
        agent: &str,
        mode: Session,
        limited: &UsageLimited,
    ) -> Result<()> {
        if mode == Session::Ticket
            && let Some(session) = &limited.session
        {
            return self.keep_session(agent, session);
        }
        self.take_back_guidance()
    }

    /// Guidance that a turn had in its prompt when the daemon stopped waits for
    /// the next turn: nobody knows whether the agent got to it. Also when the
    /// session of that turn is kept, as it may not resume.
    pub(super) fn regain_guidance(&mut self) -> Result<()> {
        self.delivered = self.svc.store.interrupted_guidance(self.ticket.id)?;
        self.take_back_guidance()
    }

    /// Guidance in the prompt of a turn that failed without a session that has
    /// it, or before the agent did anything, waits for the next turn.
    pub(super) fn take_back_guidance(&mut self) -> Result<()> {
        let ids = std::mem::take(&mut self.delivered);
        if ids.is_empty() {
            return Ok(());
        }
        self.svc.store.take_back_guidance(&ids)?;
        self.event("GUIDANCE_TAKEN_BACK", &json!({ "ids": ids }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The log says the reset once, in the chosen zone, and still which limit.
    #[test]
    fn the_log_says_the_reset_once_and_which_limit() {
        let at = Utc::now();
        let limited = |message: &str, resets_at| UsageLimited {
            agent: "claude".into(),
            limit: UsageLimit {
                account: "claude".into(),
                name: "Work".into(),
                message: message.into(),
                hit_at: at,
                resets_at,
                until: at,
            },
            until: "2026-12-16 02:10 (Asia/Kolkata)".into(),
            session: None,
        };
        let told = limited(
            "You've hit your 5-hour limit · resets 8:40pm (UTC)",
            Some(at),
        )
        .to_string();
        assert_eq!(
            told,
            "Work hit its usage limit; work goes on at 2026-12-16 02:10 (Asia/Kolkata): \
             You've hit your 5-hour limit"
        );
        // A reset that was not read stays in the message: it is all there is.
        let told = limited("You've hit your limit · resets soon", None).to_string();
        assert!(
            told.ends_with(": You've hit your limit · resets soon"),
            "{told}"
        );
    }
}
