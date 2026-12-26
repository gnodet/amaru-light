//! Taking work only for agents that are signed in.
//!
//! A signed-out agent CLI fails every turn, so a ticket claimed for it only
//! collects errors until it is blocked. Each poll asks every agent the
//! projects and tickets use whether it is signed in; while one is not, no
//! issue is claimed for the projects whose default it is, and no ticket that
//! uses it is started.
//!
//! An agent whose sign-in hit its usage limit is held back the same way
//! until the limit resets. The limit is kept in the store, by sign-in, so
//! every runtime and profile on that sign-in waits, and a restart too.

use super::{Scheduler, log};
use crate::{
    settings::ProjectSettings,
    ticket::{SessionPin, Ticket},
};
use std::collections::BTreeSet;

impl Scheduler {
    /// Check the sign-in of every agent a project or an unfinished ticket uses.
    pub(super) async fn check_agents(&self) {
        let settings = &self.svc().settings;
        let reviewers = settings
            .projects
            .iter()
            .filter(|p| p.pr_review.enabled)
            .flat_map(|p| self.reviewers_of(p));
        let mut names: BTreeSet<String> = settings
            .projects
            .iter()
            .flat_map(|p| self.agents_of(p, None))
            .chain(reviewers)
            .collect();
        // Without the tickets, the projects' agents are still checked; the
        // poll that follows reads the tickets again and reports the error.
        match self.svc().store.unfinished() {
            Ok(tickets) => {
                for ticket in tickets {
                    if let Some(project) = settings.project(&ticket.repo) {
                        names.extend(self.agents_of(project, Some(&ticket)));
                    }
                }
            }
            Err(e) => log(&format!("cannot read the unfinished tickets: {e:#}")),
        }
        for name in names {
            self.check_agent(&name).await;
        }
    }

    /// Check one agent again; true when it can take work.
    async fn check_agent(&self, name: &str) -> bool {
        // Loading the settings already checked that every agent is defined.
        let Ok(resolved) = self.svc().resolve(name) else {
            return true;
        };
        let found = crate::login::readiness(&resolved.settings).await;
        let detail = found.detail.lines().next().unwrap_or_default().to_owned();
        let changed = self.svc().sign_ins.record(name, found);
        // Read the effective readiness after recording: a mid-run credential
        // rejection keeps an agent not-ready even when this check's presence
        // probe is happy, so the raw `found.ready` would reverse the sign-out.
        let ready = self.svc().sign_ins.ready(name);
        if changed {
            if ready {
                log(&format!(
                    "agent {name} is signed in; taking work for it again"
                ));
            } else {
                log(&format!(
                    "agent {name} is not signed in, so no work is claimed or started for it \
                     until it is: {detail}"
                ));
            }
        }
        ready
    }

    /// The agents new work for `project`, or `ticket`, needs. When the
    /// database cannot say, the ones in the project file.
    fn agents_of(&self, project: &ProjectSettings, ticket: Option<&Ticket>) -> Vec<String> {
        let found = match ticket {
            Some(ticket) => self.svc().ticket_agents(project, ticket),
            None => self.svc().project_agents(project),
        };
        found.unwrap_or_else(|e| {
            log(&format!("{}: {e:#}", project.repo));
            project.agents().into_iter().map(str::to_owned).collect()
        })
    }

    /// Who reviews the next pull request of `project`. When the database cannot
    /// say, the agents in the project file.
    fn reviewers_of(&self, project: &ProjectSettings) -> Vec<String> {
        self.svc().new_reviewers(project).unwrap_or_else(|e| {
            log(&format!("{}: {e:#}", project.repo));
            project.agents().into_iter().map(str::to_owned).collect()
        })
    }

    /// Whether every agent that reviews the next pull request of `project`
    /// could take work at the last check.
    pub(super) fn can_review(&self, project: &ProjectSettings) -> bool {
        self.reviewers_of(project)
            .iter()
            .all(|name| self.can_take(name, None))
    }

    /// Whether every agent new work for `project` needs could take work at
    /// the last check.
    pub(super) fn can_work(&self, project: &ProjectSettings) -> bool {
        self.agents_of(project, None)
            .iter()
            .all(|name| self.can_take(name, None))
    }

    /// Whether every agent `ticket` needs could take work at the last check.
    /// The agent of the ticket's session runs where the session lives.
    pub(super) fn can_run(&self, project: &ProjectSettings, ticket: &Ticket) -> bool {
        self.agents_of(project, Some(ticket)).iter().all(|name| {
            let own = ticket.session_agent.as_deref() == Some(name.as_str());
            let pin = ticket.session_pin.as_deref().filter(|_| own);
            self.can_take(name, pin)
        })
    }

    /// Whether `name` can take work: it was signed in at the last check, and
    /// its sign-in is not waiting for a usage limit to reset.
    fn can_take(&self, name: &str, pin: Option<&SessionPin>) -> bool {
        self.svc().sign_ins.ready(name) && !self.limited(name, pin)
    }

    /// Whether the sign-in `name` runs on (where `pin` says, for a session)
    /// waits for its usage limit to reset. When the store cannot say, it does
    /// not: a turn that hits the limit records it again.
    fn limited(&self, name: &str, pin: Option<&SessionPin>) -> bool {
        let svc = self.svc();
        // The turn resolves the agent again and reports what fails there.
        let resolved = match svc.resolve_pinned(name, pin) {
            Ok(resolved) => resolved,
            Err(e) => {
                log(&format!("cannot tell the sign-in of agent {name}: {e:#}"));
                return false;
            }
        };
        let login = crate::agent::login_key(&resolved.settings);
        match svc.store.usage_limit(&login) {
            Ok(limit) => limit.is_some(),
            Err(e) => {
                log(&format!("cannot read the usage limit of {login}: {e:#}"));
                false
            }
        }
    }

    /// Check the agents of a ticket again, after a failed run.
    pub(super) async fn still_signed_in(&self, ticket: &Ticket) -> bool {
        let svc = self.svc();
        let Some(project) = svc.settings.project(&ticket.repo) else {
            return true;
        };
        let mut ready = true;
        for name in self.agents_of(project, Some(ticket)) {
            ready &= self.check_agent(&name).await;
        }
        ready
    }
}
