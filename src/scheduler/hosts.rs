//! Remote hosts: where a ticket runs, and the calls the main loop makes to
//! them. Everything here asks a host with a short wait
//! ([`MAINTAIN_BOUND`]) and asks the hosts at the same time, so a host that
//! stops answering, such as a sleeping laptop, holds up only its own tickets.
//! One exception is bounded apart: the cleanup measures each left-over
//! worktree it deletes on a host with `du`, one after the other, up to 15
//! seconds each (`cleanup::SWEEP_MEASURE_TIMEOUT`), and past it logs the size
//! as unknown and deletes the worktree anyway.

use super::{Scheduler, lock, log, log_err, sign_in_key};
use crate::{
    cleanup::{self, Sweep},
    lifecycle::Services,
    site::HostGone,
    ticket::Ticket,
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
    /// with a worktree but no host is tied to the daemon's machine
    /// ([`tied_here`]) and finishes there. A ticket never moves: a machine at
    /// 0 slots keeps running the tickets tied to it. A ticket that has not
    /// started yet takes any free host; it runs on the daemon's machine only
    /// when that machine takes new tickets (`max_parallel` above 0) and no
    /// host could take it, so with 0 the ticket waits for a host.
    pub(super) fn place(&self, ticket: &Ticket) -> Place {
        if self.svc().hub.is_none() {
            return Place::Local;
        }
        if let Some(host) = ticket.host() {
            return Place::Host(host.to_owned());
        }
        if self.tied_here(ticket) {
            return Place::Local;
        }
        if self.hosted_somewhere(ticket) || !self.takes_new_here() {
            return Place::Any;
        }
        Place::Local
    }

    /// Whether `ticket` is tied to the daemon's machine (see [`tied_here`]).
    pub(super) fn tied_here(&self, ticket: &Ticket) -> bool {
        tied_here(ticket, self.svc().hub.is_some())
    }

    /// Whether the daemon's own machine takes new tickets. At a
    /// `max_parallel` of 0 it still polls, talks to the forge, serves the
    /// web page and finishes the tickets tied to it, but every new ticket
    /// runs on a host.
    pub(super) fn takes_new_here(&self) -> bool {
        self.svc().settings.daemon.max_parallel > 0
    }

    /// Whether an online host could take `ticket`: it is connected, takes
    /// new tickets (its `slots` is above 0) and the ticket's agents are
    /// signed in there. A busy one counts, so a ticket waits for a host that
    /// is working rather than starting here.
    fn hosted_somewhere(&self, ticket: &Ticket) -> bool {
        self.open_hosts()
            .iter()
            .any(|host| self.usable_by(ticket, host))
    }

    /// The online hosts that take new tickets: their `slots` is above 0.
    fn open_hosts(&self) -> Vec<String> {
        let svc = self.svc();
        let hosts = &svc.settings.daemon.hosts;
        let mut open = self.online_hosts();
        open.retain(|host| hosts.slots(host) > 0);
        open
    }

    /// Whether the agents of `ticket` are signed in on `host`.
    pub(super) fn usable_by(&self, ticket: &Ticket, host: &str) -> bool {
        let svc = self.svc();
        let Some(project) = svc.settings.project(&ticket.repo) else {
            return false;
        };
        let agents = self.agents_of(project, Some(ticket));
        self.ready_on(host, &agents)
    }

    /// Whether every agent in `agents` is signed in on `host`. A host whose
    /// agent was never checked is not: a host that just said hello may have
    /// no CLI or no sign-in, and a ticket placed there stays there.
    pub(super) fn ready_on(&self, host: &str, agents: &[String]) -> bool {
        let sign_ins = Arc::clone(&self.svc().sign_ins);
        let signed = |a: &String| {
            sign_ins
                .found(&sign_in_key(Some(host), a))
                .is_some_and(|r| r.ready)
        };
        agents.iter().all(signed)
    }

    /// Whether every agent in `agents` is signed in on the daemon's own
    /// machine.
    pub(super) fn ready_here(&self, agents: &[String]) -> bool {
        let sign_ins = Arc::clone(&self.svc().sign_ins);
        agents.iter().all(|a| sign_ins.ready(a))
    }

    /// Whether any place could take new work that needs `agents`: the
    /// daemon's machine when it takes new tickets (`max_parallel` above 0),
    /// or an online host that does (`slots` above 0). A machine at 0 only
    /// finishes the tickets tied to it, so it does not answer here.
    pub(super) fn ready_somewhere(&self, agents: &[String]) -> bool {
        (self.takes_new_here() && self.ready_here(agents))
            || self
                .open_hosts()
                .iter()
                .any(|host| self.ready_on(host, agents))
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
        let host = ticket.host().filter(|_| self.svc().hub.is_some());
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

    /// The services on `host` for the main loop (the short wait), or none
    /// when the host is not online.
    pub(super) fn host_svc(&self, host: &str) -> Option<Arc<Services>> {
        self.svc().on_host(host, crate::lifecycle::QUICK_WAIT).ok()
    }

    /// Delete the worktrees no unfinished ticket on the same machine uses,
    /// build output and all, on the daemon's machine and on every online
    /// host at the same time. A host's sweep takes up to 15 seconds more per
    /// worktree it deletes, for `du` to measure it.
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
        let Some(svc) = self.host_svc(host) else {
            return;
        };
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

/// Whether `ticket` is tied to the daemon's machine, with `hosts` on: it
/// has a worktree there and no host. It finishes there, even when the
/// machine takes no new ticket (`max_parallel: 0`). Without hosts every
/// ticket runs there anyway.
pub(crate) fn tied_here(ticket: &Ticket, hosts: bool) -> bool {
    !hosts || (ticket.host().is_none() && ticket.worktree.is_some())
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
                cleanup::human_opt(gone.bytes)
            )),
        }
    }
    Ok(())
}
