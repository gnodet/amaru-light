//! Taking work only for agents that are signed in.
//!
//! A signed-out agent CLI fails every turn, so a ticket claimed for it only
//! collects errors until it is blocked. Each poll asks every agent the
//! projects and tickets use whether it is signed in; while one is not, no
//! issue is claimed for the projects whose default it is, and no ticket that
//! uses it is started.

use super::{Scheduler, hosts::Place, log, log_err, sign_in_key};
use crate::{
    lifecycle::Resolved,
    login::Readiness,
    settings::ProjectSettings,
    site::{HostGone, Site},
    ticket::{State, Ticket},
};
use anyhow::{Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

impl Scheduler {
    /// Check the sign-in of every agent a project or an unfinished ticket uses,
    /// and of those with an alert: only a workflow step may name such an agent.
    /// One that is used and signed out gets an alert, also when no turn runs that
    /// would find it.
    ///
    /// With hosts, each online host is asked as well, all at the same time,
    /// and its answers are recorded as `<host>/<agent>`.
    pub(super) async fn check_agents(self: &Arc<Self>) {
        let alerted = self.svc().store.sign_in_alerts().unwrap_or_else(|e| {
            // They stay open until a poll can read them.
            log(&format!("cannot read the sign-in alerts: {e:#}"));
            Vec::new()
        });
        let alerted: BTreeMap<String, Option<i64>> = alerted.into_iter().collect();
        let (used, all_known) = self.used_agents();
        let mut names = used.clone();
        names.extend(alerted.keys().cloned());
        let mut set = tokio::task::JoinSet::new();
        for host in self.online_hosts() {
            let (me, names) = (Arc::clone(self), names.clone());
            set.spawn(async move { me.check_host(&host, &names).await });
        }
        for name in &names {
            let ready = self.check_agent(name).await;
            let settled = match alerted.get(name) {
                // Only a poll found it signed out, and nothing uses it any more. For
                // an alert of a turn that proves nothing, since only a step of a
                // workflow may name the agent.
                Some(None) if all_known && !used.contains(name) => {
                    self.svc().store.resolve_sign_in(name)
                }
                Some(_) => self.settle_alert(name).await,
                None if ready => Ok(()),
                None => self.alert(name),
            };
            log_err(settled, "cannot keep a sign-in alert");
        }
        while let Some(done) = set.join_next().await {
            log_err(done.map_err(Into::into), "sign-in check task");
        }
    }

    /// Bring the alert of `agent`, just checked, in step: it is about the agent's
    /// own login first, then about one that a session of it uses, and is resolved
    /// when they are signed in or the agent is no longer defined. A turn records its
    /// agent as signed out before it alerts, so the readiness read here is never
    /// older than the alert.
    async fn settle_alert(&self, agent: &str) -> anyhow::Result<()> {
        let svc = self.svc();
        if svc.knows_agent(agent)? {
            if !svc.sign_ins.ready(agent) {
                return self.alert(agent);
            }
            if let Some(detail) = Box::pin(self.session_signed_out(agent)).await? {
                return svc.store.alert_signed_out(agent, &detail);
            }
        }
        svc.store.resolve_sign_in(agent)
    }

    /// Tell that `agent`, just checked, is signed out.
    fn alert(&self, agent: &str) -> anyhow::Result<()> {
        let svc = self.svc();
        let detail = svc.sign_ins.shown(agent).map(|(_, detail)| detail);
        let detail = detail.unwrap_or_default();
        // As much as a turn tells.
        let detail = detail.lines().next().unwrap_or_default();
        svc.store.alert_signed_out(agent, detail)
    }

    /// Check the online hosts whose agents were never checked, such as a
    /// host that just said hello, so that a wake can give them work at once:
    /// until then they take none (`ready_on`). Hosts already checked wait
    /// for the next poll, and cost no call here.
    pub(super) async fn check_new_hosts(self: &Arc<Self>) {
        let names = self.used_agents();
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
            log_err(done.map_err(Into::into), "sign-in check task");
        }
    }

    /// The agents a project or an unfinished ticket uses, without those that
    /// only a step of its workflow names, and whether the tickets could be read.
    fn used_agents(&self) -> (BTreeSet<String>, bool) {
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
            Err(e) => {
                log(&format!("cannot read the unfinished tickets: {e:#}"));
                return (names, false);
            }
        }
        (names, true)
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
        self.record(name, &resolved.login(), found)
    }

    /// Check one agent again on `site`, and record it under `key`. Only a
    /// host that went away is an error: it says nothing about the agent.
    async fn check_agent_at(&self, site: &dyn Site, key: &str, name: &str) -> Result<bool> {
        let Ok(resolved) = self.svc().resolve_at(name, site.host()) else {
            return Ok(true);
        };
        let found = crate::login::readiness_at(site, &resolved.settings).await?;
        Ok(self.record(key, &resolved.login(), found))
    }

    /// Keep a check of the agent `key`, signed in with `login`, tell the
    /// pages when it shows something new, and log when it changes what the
    /// agent can do. True when it can take work.
    fn record(&self, key: &str, login: &str, found: Readiness) -> bool {
        let svc = self.svc();
        let detail = found.detail.lines().next().unwrap_or_default().to_owned();
        let shown = svc.sign_ins.shown(key);
        let changed = svc.sign_ins.record(key, login, found);
        if changed {
            // The kept answer is about the sign-in as it was. Forgotten before
            // the pages are told, which then ask for a new one.
            svc.sign_ins.forget_account(login);
        }
        // Not on every poll: only the time of the check is new then.
        if svc.sign_ins.shown(key) != shown {
            svc.tell_sign_ins();
        }
        // Read the effective readiness after recording: a mid-run credential
        // rejection keeps an agent not-ready even when this check's presence
        // probe is happy, so the raw `found.ready` would reverse the sign-out.
        let ready = svc.sign_ins.ready(key);
        if changed {
            if ready {
                log(&format!(
                    "agent {key} is signed in; taking work for it again"
                ));
            } else {
                log(&format!(
                    "agent {key} is not signed in, so no work is claimed or started for it \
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

    /// Who reviews the next pull request of `project`. When the database cannot
    /// say, the agents in the project file.
    fn reviewers_of(&self, project: &ProjectSettings) -> Vec<String> {
        self.svc().new_reviewers(project).unwrap_or_else(|e| {
            log(&format!("{}: {e:#}", project.repo));
            project.agents().into_iter().map(str::to_owned).collect()
        })
    }

    /// Whether every agent that reviews the next pull request of `project`
    /// could take work at the last check, and has usage left.
    pub(super) fn can_review(&self, project: &ProjectSettings) -> bool {
        let names = self.reviewers_of(project);
        names.iter().all(|name| self.svc().sign_ins.ready(name)) && self.have_usage(&names)
    }

    /// Whether every agent new work for `project` needs could take work at
    /// the last check, in any place: the daemon's machine, or an online
    /// host, and has usage left. A host that is asleep or has no CLI does not
    /// stop an issue being claimed; the ticket waits in the queue and runs
    /// where it can.
    pub(super) fn can_work(&self, project: &ProjectSettings) -> bool {
        let agents = self.agents_of(project, None);
        self.ready_somewhere(&agents) && self.have_usage(&agents)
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

    /// Check the agents of a ticket again, after a failed run, where it ran:
    /// the first that cannot take work. A host that went away is an error,
    /// which says nothing about them.
    pub(super) async fn signed_out(&self, ticket: &Ticket) -> Result<Option<String>> {
        let svc = self.svc();
        let Some(project) = svc.settings.project(&ticket.repo) else {
            return Ok(None);
        };
        let mut out = None;
        for name in self.agents_of(project, Some(ticket)) {
            let ready = match self.place(ticket) {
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
            if !ready {
                out.get_or_insert(name);
            }
        }
        Ok(out)
    }

    /// What the alert says when a ticket has a session of `agent` on another login
    /// than the agent has now, which is signed out.
    async fn session_signed_out(&self, agent: &str) -> anyhow::Result<Option<String>> {
        for (login, session) in self.other_sessions(agent)? {
            let found = crate::login::readiness(&session.settings).await;
            let rejected = self.svc().sign_ins.rejection(&login, &found);
            if found.ready && rejected.is_none() {
                continue;
            }
            let detail = rejected.unwrap_or(found.detail);
            let detail = detail.lines().next().unwrap_or_default();
            return self.svc().session_detail(&session, detail).map(Some);
        }
        Ok(None)
    }

    /// The sessions of `agent` on another login, by login. A ticket that waits for a
    /// review needs no agent until then.
    fn other_sessions(&self, agent: &str) -> anyhow::Result<BTreeMap<String, Resolved>> {
        let svc = self.svc();
        let mut sessions = BTreeMap::new();
        for ticket in svc.store.unfinished()? {
            if ticket.state == State::AwaitingReview {
                continue;
            }
            match svc.other_login(agent, &ticket) {
                Ok(Some(session)) => {
                    sessions.insert(session.login(), session);
                }
                Ok(None) => {}
                // Its runtime or account is gone: nobody can sign in there, so it
                // must not keep the alert open.
                Err(e) => log(&format!(
                    "{}: cannot check the login of its session: {e:#}",
                    ticket.reference()
                )),
            }
        }
        Ok(sessions)
    }
}
