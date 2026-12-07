//! Taking work only for agents that are signed in.
//!
//! A signed-out agent CLI fails every turn, so a ticket claimed for it only
//! collects errors until it is blocked. Each poll asks every agent the
//! projects and tickets use whether it is signed in; while one is not, no
//! issue is claimed for the projects whose default it is, and no ticket that
//! uses it is started.

use super::{Scheduler, log};
use crate::{settings::ProjectSettings, ticket::Ticket};
use std::collections::BTreeSet;

impl Scheduler {
    /// Check the sign-in of every agent a project or an unfinished ticket uses.
    pub(super) async fn check_agents(&self) {
        let settings = &self.svc().settings;
        let mut names: BTreeSet<String> = settings
            .projects
            .iter()
            .flat_map(|p| self.agents_of(p, None))
            .collect();
        for ticket in self.svc().store.unfinished().unwrap_or_default() {
            if let Some(project) = settings.project(&ticket.repo) {
                names.extend(self.agents_of(project, Some(&ticket)));
            }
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
        let ready = found.ready;
        let detail = found.detail.lines().next().unwrap_or_default().to_owned();
        if self.svc().sign_ins.record(name, found) {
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

    /// Whether every agent new work for `project` needs could take work at
    /// the last check.
    pub(super) fn can_work(&self, project: &ProjectSettings) -> bool {
        self.agents_of(project, None)
            .iter()
            .all(|name| self.svc().sign_ins.ready(name))
    }

    /// Whether every agent `ticket` needs could take work at the last check.
    pub(super) fn can_run(&self, project: &ProjectSettings, ticket: &Ticket) -> bool {
        self.agents_of(project, Some(ticket))
            .iter()
            .all(|name| self.svc().sign_ins.ready(name))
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
