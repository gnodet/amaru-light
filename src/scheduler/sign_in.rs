//! Taking work only for agents that are signed in.
//!
//! A signed-out agent CLI fails every turn, so a ticket claimed for it only
//! collects errors until it is blocked. Each poll asks every agent the
//! projects and tickets use whether it is signed in; while one is not, no
//! issue is claimed for the projects whose default it is, and no ticket that
//! uses it is started.

use super::{Scheduler, hosts::Place, log, sign_in_key};
use crate::{
    login::Readiness,
    settings::ProjectSettings,
    site::{HostGone, Site},
    ticket::Ticket,
};
use anyhow::{Context, Result};
use std::{collections::BTreeSet, sync::Arc};

impl Scheduler {
    /// Check the sign-in of every agent a project or an unfinished ticket uses.
    ///
    /// With hosts, each online host is asked as well, all at the same time,
    /// and its answers are recorded as `<host>/<agent>`.
    pub(super) async fn check_agents(self: &Arc<Self>) {
        let names = self.agent_names();
        let mut set = tokio::task::JoinSet::new();
        for host in self.online_hosts() {
            let (me, names) = (Arc::clone(self), names.clone());
            set.spawn(async move { me.check_host(&host, &names).await });
        }
        for name in &names {
            self.check_agent(name).await;
        }
        while let Some(done) = set.join_next().await {
            super::log_err(done.map_err(Into::into), "sign-in check task");
        }
    }

    /// Check the online hosts whose agents were never checked, such as a
    /// host that just said hello, so that a wake can give them work at once:
    /// until then they take none (`ready_on`). Hosts already checked wait
    /// for the next poll, and cost no call here.
    pub(super) async fn check_new_hosts(self: &Arc<Self>) {
        let names = self.agent_names();
        let sign_ins = Arc::clone(&self.svc().sign_ins);
        let mut set = tokio::task::JoinSet::new();
        for host in self.online_hosts() {
            let unchecked = names
                .iter()
                .any(|name| sign_ins.found(&sign_in_key(Some(&host), name)).is_none());
            if unchecked {
                let (me, names) = (Arc::clone(self), names.clone());
                set.spawn(async move { me.check_host(&host, &names).await });
            }
        }
        while let Some(done) = set.join_next().await {
            super::log_err(done.map_err(Into::into), "sign-in check task");
        }
    }

    /// The agents the projects and the unfinished tickets use.
    fn agent_names(&self) -> BTreeSet<String> {
        let settings = &self.svc().settings;
        let mut names: BTreeSet<String> = settings
            .projects
            .iter()
            .flat_map(|p| self.agents_of(p, None))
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
        names
    }

    /// Check the agents on one host, until it stops answering.
    pub(super) async fn check_host(&self, host: &str, names: &BTreeSet<String>) {
        let svc = self.svc();
        let Some(hub) = &svc.hub else { return };
        if !hub.online(host) {
            return;
        }
        let site: Box<dyn Site> = Box::new(crate::host::RemoteSite::new(
            Arc::clone(hub),
            host,
            crate::lifecycle::QUICK_WAIT,
        ));
        for name in names {
            let key = sign_in_key(Some(host), name);
            if let Err(e) = self.check_agent_at(&*site, &key, name).await {
                log(&format!("host {host}: cannot check {name}: {e:#}"));
                return;
            }
        }
    }

    /// Check one agent again; true when it can take work.
    async fn check_agent(&self, name: &str) -> bool {
        // Loading the settings already checked that every agent is defined.
        let Ok(resolved) = self.svc().resolve(name) else {
            return true;
        };
        let found = crate::login::readiness(&resolved.settings).await;
        self.record(name, name, found)
    }

    /// Check one agent again on `site`, and record it under `key`. Only a
    /// host that went away is an error: it says nothing about the agent.
    async fn check_agent_at(&self, site: &dyn Site, key: &str, name: &str) -> Result<bool> {
        let Ok(resolved) = self.svc().resolve_at(name, site.host()) else {
            return Ok(true);
        };
        let found = crate::login::readiness_at(site, &resolved.settings).await?;
        Ok(self.record(key, key, found))
    }

    /// Keep a check, and log when it changes what the agent can do.
    fn record(&self, key: &str, name: &str, found: Readiness) -> bool {
        let ready = found.ready;
        let detail = found.detail.lines().next().unwrap_or_default().to_owned();
        if self.svc().sign_ins.record(key, found) {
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
    pub(super) fn agents_of(
        &self,
        project: &ProjectSettings,
        ticket: Option<&Ticket>,
    ) -> Vec<String> {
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
    /// the last check, in any place: the daemon's machine, or an online
    /// host. A host that is asleep or has no CLI does not stop an issue
    /// being claimed; the ticket waits in the queue and runs where it can.
    pub(super) fn can_work(&self, project: &ProjectSettings) -> bool {
        let agents = self.agents_of(project, None);
        self.ready_somewhere(&agents)
    }

    /// Whether every agent `ticket` needs could take work at the last check:
    /// on its own host, which must be online, or in any place while it has
    /// none yet.
    pub(super) fn can_run(&self, project: &ProjectSettings, ticket: &Ticket) -> bool {
        let agents = self.agents_of(project, Some(ticket));
        match self.place(ticket) {
            Place::Local => self.ready_here(&agents),
            Place::Host(host) => {
                self.online_hosts().contains(&host) && self.ready_on(&host, &agents)
            }
            Place::Any => self.ready_somewhere(&agents),
        }
    }

    /// Check the agents of a ticket again, after a failed run, where it ran.
    /// A host that went away is an error, which says nothing about them.
    pub(super) async fn still_signed_in(&self, ticket: &Ticket) -> Result<bool> {
        let svc = self.svc();
        let Some(project) = svc.settings.project(&ticket.repo) else {
            return Ok(true);
        };
        let mut ready = true;
        for name in self.agents_of(project, Some(ticket)) {
            ready &= match self.place(ticket) {
                Place::Host(host) => {
                    let hub = svc.hub.as_ref().context("hosts are not enabled")?;
                    if !hub.online(&host) {
                        return Err(HostGone(format!("{host}: offline")).into());
                    }
                    let site: Box<dyn Site> = Box::new(crate::host::RemoteSite::new(
                        Arc::clone(hub),
                        &host,
                        crate::lifecycle::QUICK_WAIT,
                    ));
                    let key = sign_in_key(Some(&host), &name);
                    self.check_agent_at(&*site, &key, &name).await?
                }
                _ => self.check_agent(&name).await,
            };
        }
        Ok(ready)
    }
}
