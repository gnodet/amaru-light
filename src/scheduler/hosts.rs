//! Remote hosts: where a ticket runs, and the calls the main loop makes to
//! them. Everything here asks a host with a short wait
//! ([`MAINTAIN_BOUND`]) and asks the hosts at the same time, so a host that
//! stops answering, such as a sleeping laptop, holds up only its own tickets.

use super::{Scheduler, lock, log, log_err, sign_in_key};
use crate::{
    cleanup::{self, Sweep},
    lifecycle::Services,
    site::HostGone,
    ticket::Ticket,
    worktree::Workspace,
};
use anyhow::Result;
use std::{future::Future, sync::Arc, time::Duration};
use tokio::task::JoinSet;

/// The longest a step of the main loop for one host ticket takes (reading
/// its pull request, finishing it) before the host counts as gone. A step
/// makes several calls, so it is longer than one call's 30 seconds.
const MAINTAIN_BOUND: Duration = Duration::from_secs(60);

/// Where a ticket runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// The daemon's machine.
    Local,
    /// The ticket's own host.
    Host(String),
    /// Any free host: the ticket has not started yet.
    Any,
}

impl Scheduler {
    /// No hub means local. A ticket with a host means that host. A ticket
    /// with a worktree but no host started before hosts existed, and
    /// finishes locally. Otherwise it takes any free host.
    pub(super) fn place(&self, ticket: &Ticket) -> Place {
        if self.svc().hub.is_none() {
            return Place::Local;
        }
        match (&ticket.host, &ticket.worktree) {
            (Some(host), _) => Place::Host(host.clone()),
            (None, Some(_)) => Place::Local,
            (None, None) => Place::Any,
        }
    }

    /// Whether every agent in `agents` is signed in on `host`.
    pub(super) fn ready_on(&self, host: &str, agents: &[String]) -> bool {
        let sign_ins = Arc::clone(&self.svc().sign_ins);
        let signed = |a: &String| sign_ins.ready(&sign_in_key(Some(host), a));
        agents.iter().all(signed)
    }

    /// The names of the hosts that are online now.
    pub(super) fn online_hosts(&self) -> Vec<String> {
        let Some(hub) = self.svc().hub.clone() else {
            return Vec::new();
        };
        let hosts = hub.hosts();
        hosts
            .into_iter()
            .filter(|h| h.online)
            .map(|h| h.name)
            .collect()
    }

    /// Run `call` for the main loop. On a host, one that does not finish in
    /// [`MAINTAIN_BOUND`] is dropped, which cancels it on the host, and the
    /// host counts as gone.
    pub(super) async fn quick<T>(
        &self,
        ticket: &Ticket,
        call: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let host = ticket.host.as_deref().filter(|_| self.svc().hub.is_some());
        let Some(host) = host else {
            return call.await;
        };
        match tokio::time::timeout(MAINTAIN_BOUND, call).await {
            Ok(result) => result,
            Err(_) => Err(HostGone(format!("{host}: no answer in time")).into()),
        }
    }

    /// Services for `ticket` on the maintain path: a host gets the short
    /// wait (30 s), so a sleeping laptop never holds up the other tickets.
    /// An offline or unknown host gets a site that fails each call with
    /// `HostGone`, so the main loop can still look after the ticket.
    pub(super) fn svc_for(&self, ticket: &Ticket) -> Arc<Services> {
        self.svc().for_ticket_maintain(ticket)
    }

    /// The workspace where the ticket's worktree is, or none when its host is
    /// not online.
    pub(super) fn workspace_of(&self, ticket: &Ticket) -> Option<Workspace> {
        match (&ticket.host, self.svc().hub.is_some()) {
            (Some(host), true) => self.host_workspace(host),
            _ => Some(self.svc().workspace.clone()),
        }
    }

    /// The workspace on `host`, or none when the host is not online.
    pub(super) fn host_workspace(&self, host: &str) -> Option<Workspace> {
        let svc = self.svc();
        let hub = svc.hub.as_ref()?;
        let root = hub.root(host)?;
        if !hub.online(host) {
            return None;
        }
        let site: Arc<dyn crate::site::Site> = Arc::new(crate::host::RemoteSite::new(
            Arc::clone(hub),
            host,
            crate::lifecycle::QUICK_WAIT,
        ));
        Some(svc.workspace.on_host(site, &root))
    }

    /// Delete the worktrees no unfinished ticket uses, build output and all,
    /// on the daemon's machine and on every online host at the same time.
    /// The first poll after a start also catches what older versions left.
    pub(super) async fn sweep(self: &Arc<Self>) -> Result<()> {
        let running: Vec<i64> = lock(&self.running).keys().copied().collect();
        let options = Sweep {
            running,
            ..Default::default()
        };
        let mut set = JoinSet::new();
        for host in self.online_hosts() {
            let (me, options) = (Arc::clone(self), options.clone());
            set.spawn(async move { me.sweep_host(&host, &options).await });
        }
        let local = report(&self.svc(), None, &options).await;
        while let Some(done) = set.join_next().await {
            log_err(done.map_err(Into::into), "worktree cleanup task");
        }
        self.sweep_context(&options.running).await;
        local
    }

    async fn sweep_host(&self, host: &str, options: &Sweep) {
        let Some(workspace) = self.host_workspace(host) else {
            return;
        };
        let mut svc = (*self.svc()).clone();
        svc.workspace = workspace;
        log_err(
            report(&svc, Some(host), options).await,
            &format!("worktree cleanup on host {host} failed"),
        );
    }

    /// Delete the context directory of each ticket that is finished: the
    /// issue and review text a host's turns read, kept on the server.
    async fn sweep_context(&self, running: &[i64]) {
        let svc = self.svc();
        if svc.hub.is_none() {
            return;
        }
        let dir = svc.settings.state_dir().join("host-context");
        let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
            // No directory means no ticket ran on a host yet.
            return;
        };
        let open = match svc.store.unfinished() {
            Ok(tickets) => tickets.iter().map(|t| t.id).collect::<Vec<_>>(),
            Err(e) => return log(&format!("cannot read the unfinished tickets: {e:#}")),
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let id = entry.file_name().to_string_lossy().parse::<i64>();
            if id.is_ok_and(|id| !open.contains(&id) && !running.contains(&id)) {
                let gone = tokio::fs::remove_dir_all(entry.path()).await;
                log_err(gone.map_err(Into::into), "cannot delete a host context");
            }
        }
    }
}

/// Sweep, and log each worktree removed or kept by an error.
async fn report(svc: &Services, host: Option<&str>, options: &Sweep) -> Result<()> {
    let at = host.map_or_else(String::new, |h| format!(" on host {h}"));
    for gone in cleanup::sweep(svc, options).await? {
        let path = gone.path.display();
        match gone.error {
            Some(e) => log(&format!("cannot remove the worktree {path}{at}: {e}")),
            None => log(&format!(
                "removed the worktree {path}{at} ({})",
                amaru_support::disk::human(gone.bytes)
            )),
        }
    }
    Ok(())
}
