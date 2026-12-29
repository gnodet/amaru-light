//! The ticket lifecycle: from a claimed issue to a pull request that a
//! human merges, with review feedback handled in the same agent session.

mod analyze;
mod branch;
pub(crate) mod context;
mod escalate;
mod graph;
mod guide;
mod history;
mod item;
mod mcp;
mod opinion;
mod plan;
mod profile;
mod promote;
mod resolve;
mod review;
mod risk;
mod scope;
mod screen;
mod settle;
mod stack;
mod steps;
mod turn;

use crate::{
    db::{AgentScope, Conflict, Store, now},
    forge::{Forge, ForkError, PullRequest, Target, TicketSource},
    host::{Hub, RemoteSite},
    login::SignIns,
    process::Cancel,
    prompts::Prompts,
    settings::{ProjectSettings, SelfReview, Settings},
    site::{GoneSite, HostGone, Site},
    ticket::{State, Ticket},
    worktree::Workspace,
};
use anyhow::{Context, Result};
use serde_json::json;
use std::{
    collections::HashSet,
    fmt,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

pub use branch::delete_owed;
pub use graph::{
    answer, promotion_blocked, publish_stopped, request_promotion, run_graph, start as start_run,
    sync_run, waits_on_page,
};
pub use item::comment_on;
use item::{add_label_on, remove_label_on};
pub use mcp::McpChoice;
pub use plan::PLAN_FILE;
pub use promote::parent_not_done;
pub use resolve::Resolved;
use review::release;
pub use review::{end_with_pull, ended_pull, finish, poll_review, poll_review_with};
pub use stack::{
    delete_owed_integrations, drop_integration, drop_unused_integration, stack_conflict_holds,
};
pub use steps::waiting_for;

/// How long a remote host may stay silent during a call.
pub(crate) const HOST_WAIT: Duration = Duration::from_secs(600);
/// The same, for the scheduler's main loop.
pub(crate) const QUICK_WAIT: Duration = Duration::from_secs(30);

/// Marks an issue the daemon is working on.
pub const WORKING_LABEL: &str = "amaru:working";
/// Marks an issue the daemon stopped on; removing it resumes the ticket.
pub const BLOCKED_LABEL: &str = "amaru:blocked";

/// Everything a ticket needs to make progress.
#[derive(Clone)]
pub struct Services {
    pub settings: Arc<Settings>,
    pub store: Arc<Store>,
    pub source: Arc<dyn TicketSource>,
    pub forge: Arc<dyn Forge>,
    pub workspace: Workspace,
    pub prompts: Prompts,
    /// The built-in prompt guard loaded in memory, when the guard is on and
    /// uses the built-in `amaru-guard`. `None` falls back to the subprocess:
    /// the guard is off, uses a custom command, or its model failed to load.
    pub classifier: Option<Arc<crate::guard::Loaded>>,
    /// Whether each agent is signed in, as the scheduler last checked.
    pub sign_ins: Arc<SignIns>,
    /// Ticket ids whose error backoff should be cleared by the scheduler.
    pub retries: Arc<Mutex<HashSet<i64>>>,
    /// Ticket ids whose build output is being freed: the scheduler starts no
    /// job on them until it is done (see [`crate::cleanup::free_build`]).
    pub cleaning: Arc<Mutex<HashSet<i64>>>,
    /// Wakes the scheduler loop when a ticket needs attention now.
    pub wake: Arc<Notify>,
    /// Ticket ids that need `maintain()` now, pushed by actions.
    pub wake_ids: Arc<Mutex<Vec<i64>>>,
    /// The hub that tracks connected remote hosts, when hosts are enabled.
    pub hub: Option<Arc<Hub>>,
}

impl fmt::Debug for Services {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Services").finish_non_exhaustive()
    }
}

impl Services {
    /// Push a ticket id for immediate `maintain()` and wake the scheduler.
    pub fn queue_wake(&self, id: i64) {
        crate::scheduler::lock(&self.wake_ids).push(id);
        self.wake.notify_one();
    }

    /// A `Services` whose workspace routes through the host, when the ticket
    /// has one. With hosts enabled, an offline or unknown host is `HostGone`,
    /// never the server: a job that starts on the server would recreate the
    /// worktree there. Without a host the ticket has not been assigned yet,
    /// and the base services are returned.
    pub fn for_ticket(self: &Arc<Self>, ticket: &Ticket, wait: Duration) -> Result<Arc<Self>> {
        match ticket.host.as_deref() {
            Some(host) if self.hub.is_some() => self.on_host(host, wait),
            _ => Ok(Arc::clone(self)),
        }
    }

    /// A `Services` whose workspace is on `host`; `HostGone` when the host is
    /// unknown or offline. `wait` is how long it may stay silent in a call.
    pub fn on_host(self: &Arc<Self>, host: &str, wait: Duration) -> Result<Arc<Self>> {
        let hub = self.hub.as_ref().context("hosts are not enabled")?;
        let root = hub
            .root(host)
            .ok_or_else(|| HostGone(format!("{host}: unknown")))?;
        if !hub.online(host) {
            return Err(HostGone(format!("{host}: offline")).into());
        }
        let site: Arc<dyn Site> = Arc::new(RemoteSite::new(Arc::clone(hub), host, wait));
        let mut copy = (**self).clone();
        copy.workspace = self.workspace.on_host(site, &root);
        Ok(Arc::new(copy))
    }

    /// Like [`for_ticket`](Self::for_ticket) but for the main loop, which
    /// must look after a ticket even when its host is away: a merged pull
    /// request must still end the ticket, and a closed issue must cancel it.
    /// The returned services have a site that fails each call with
    /// `HostGone`, so `present_worktree` and `release` handle it gracefully.
    pub fn for_ticket_maintain(self: &Arc<Self>, ticket: &Ticket) -> Arc<Self> {
        let Some(hub) = &self.hub else {
            return Arc::clone(self);
        };
        let Some(host) = ticket.host.as_deref() else {
            return Arc::clone(self);
        };
        if let Some(root) = hub.root(host).filter(|_| hub.online(host)) {
            let site: Arc<dyn Site> = Arc::new(RemoteSite::new(Arc::clone(hub), host, QUICK_WAIT));
            let mut copy = (**self).clone();
            copy.workspace = self.workspace.on_host(site, &root);
            return Arc::new(copy);
        }
        let site: Arc<dyn Site> = Arc::new(GoneSite(host.to_owned()));
        let root = hub.root(host).unwrap_or_default();
        let mut copy = (**self).clone();
        copy.workspace = self.workspace.on_host(site, &root);
        Arc::new(copy)
    }

    /// The agent new tickets of `project` get: the one chosen on the web
    /// page or the command line, else the one in the project file.
    pub fn default_agent(&self, project: &ProjectSettings) -> Result<String> {
        let chosen = self
            .store
            .chosen_agent(&AgentScope::Project(project.repo.clone()))?;
        Ok(self
            .defined(chosen)?
            .unwrap_or_else(|| project.agent.clone()))
    }

    /// The agent that works on `ticket`: the one chosen for it, else the
    /// one whose session it has, else the project's default.
    pub fn ticket_agent(&self, project: &ProjectSettings, ticket: &Ticket) -> Result<String> {
        let chosen = self.store.chosen_agent(&AgentScope::Ticket(ticket.id))?;
        if let Some(agent) = self.defined(chosen)? {
            return Ok(agent);
        }
        if ticket.session_id.is_some() {
            // A session from before agents could change is the configured one's.
            let owner = ticket.session_agent.clone();
            return Ok(self
                .defined(owner)?
                .unwrap_or_else(|| project.agent.clone()));
        }
        self.default_agent(project)
    }

    /// The agents new work for `project` needs: its default and its
    /// independent reviewer.
    pub fn project_agents(&self, project: &ProjectSettings) -> Result<Vec<String>> {
        Ok(with_reviewer(project, self.default_agent(project)?))
    }

    /// The agents whose account `project` needs: those new work gets, and
    /// `project.agent`, which tickets with a session from before agents
    /// could change fall back to.
    pub fn account_agents(&self, project: &ProjectSettings) -> Result<Vec<String>> {
        let mut names = self.project_agents(project)?;
        if !names.contains(&project.agent) {
            names.push(project.agent.clone());
        }
        Ok(names)
    }

    /// The agents `ticket` needs: its own and its project's independent reviewer.
    pub fn ticket_agents(&self, project: &ProjectSettings, ticket: &Ticket) -> Result<Vec<String>> {
        Ok(with_reviewer(project, self.ticket_agent(project, ticket)?))
    }

    /// `name` when the daemon file still defines it, or the profile still
    /// exists: a choice stored before it was removed is ignored.
    fn defined(&self, name: Option<String>) -> Result<Option<String>> {
        Ok(match name {
            Some(n) if self.knows_agent(&n)? => Some(n),
            _ => None,
        })
    }

    /// The agent for `phase` of `ticket`: a person's choice for the ticket
    /// (implement only), else `effort.agents.<phase>[level]`, else today's
    /// agent for that phase.
    pub fn phase_agent(
        &self,
        project: &ProjectSettings,
        ticket: &Ticket,
        phase: Phase,
    ) -> Result<String> {
        let level = ticket.effort_level(project);
        let map = match phase {
            Phase::Plan => &project.effort.agents.plan,
            Phase::Implement => &project.effort.agents.implement,
            Phase::Review => &project.effort.agents.review,
        };
        let mapped = map.get(&level).cloned();
        match phase {
            Phase::Implement => self.implement_agent(project, ticket, mapped),
            Phase::Review => match mapped {
                Some(agent) => Ok(agent),
                None => self.review_agent(project, ticket),
            },
            Phase::Plan => mapped.map_or_else(|| self.ticket_agent(project, ticket), Ok),
        }
    }

    /// The implement agent: a person's choice for the ticket wins, then a
    /// running session keeps its agent so a profile change does not break
    /// `--resume`; only an escalation (#31) starts a new session.
    fn implement_agent(
        &self,
        project: &ProjectSettings,
        ticket: &Ticket,
        mapped: Option<String>,
    ) -> Result<String> {
        let chosen = self.store.chosen_agent(&AgentScope::Ticket(ticket.id))?;
        if let Some(agent) = self.defined(chosen)? {
            return Ok(agent);
        }
        if ticket.session_id.is_some() {
            let owner = ticket.session_agent.clone();
            return Ok(self
                .defined(owner)?
                .unwrap_or_else(|| project.agent.clone()));
        }
        mapped.map_or_else(|| self.default_agent(project), Ok)
    }

    /// The review agent when the effort map names none: the independent
    /// reviewer for `other_agent`, else the ticket's own agent.
    fn review_agent(&self, project: &ProjectSettings, ticket: &Ticket) -> Result<String> {
        if project.review.self_review == SelfReview::OtherAgent
            && let Some(reviewer) = &project.review.reviewer_agent
        {
            return Ok(reviewer.clone());
        }
        self.ticket_agent(project, ticket)
    }
}

/// A phase of a ticket's work that can run under its own agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Plan,
    Implement,
    Review,
}

/// The payload of an `EFFORT_ASSESSED` event: the effort a `phase` runs with
/// and why. It records what the engine applied, not what was recommended:
/// the `source` names who decided (a default, a user, and later a rule, the
/// triage role or another provider), `reasons` carries the rationale, and
/// `ceiling_applied` says project policy trimmed a higher request. A later
/// provider extends this payload (e.g. confidence, an input fingerprint)
/// without changing how a level is applied; see `docs/architecture.md`.
pub fn effort_assessed(
    phase: &str,
    effort: &crate::ticket::Effort,
    ceiling_applied: bool,
) -> serde_json::Value {
    json!({
        "phase": phase,
        "level": effort.level,
        "plan_needed": effort.plan_needed,
        "source": effort.source,
        "reasons": effort.reasons,
        "ceiling_applied": ceiling_applied,
    })
}

/// `agent` and, when the project reviews with another agent, its reviewer.
pub(crate) fn with_reviewer(project: &ProjectSettings, agent: String) -> Vec<String> {
    let mut names = vec![agent];
    if project.review.self_review == SelfReview::OtherAgent
        && let Some(reviewer) = &project.review.reviewer_agent
        && !names.contains(reviewer)
    {
        names.push(reviewer.clone());
    }
    // The effort agents may run any phase of the ticket, so the account and
    // sign-in checks must cover them too.
    for extra in project.effort_agents() {
        if !names.iter().any(|n| n == extra) {
            names.push(extra.to_owned());
        }
    }
    names
}

/// A step stopped the ticket for a reason a human has to look at.
#[derive(Debug)]
pub struct Blocked(pub String);

impl fmt::Display for Blocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Blocked {}

/// A ticket's implementation struggled in a way a stronger agent might get
/// past — a turn ran out of time, for instance. When the project lets a ticket
/// escalate (#31) and a higher level is still in reach, the ticket redoes the
/// implementation at that level; otherwise it blocks with the carried reason,
/// exactly as it did before escalation existed.
#[derive(Debug)]
pub struct Struggle(pub String);

impl fmt::Display for Struggle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Struggle {}

/// A turn-level failure a stronger agent might get past, for [`Struggle`].
pub fn struggle(reason: impl Into<String>) -> anyhow::Error {
    Struggle(reason.into()).into()
}

/// The ticket was cancelled, or its pull request merged or was closed, while a
/// step ran: `Job::halt` ends it.
#[derive(Debug)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// Someone pushed to the branch between the catch-up and the push. The push
/// is held off so the next round takes their commits in, rather than force
/// over them.
#[derive(Debug)]
pub struct ContributorMoved;

impl fmt::Display for ContributorMoved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("someone pushed to the branch again")
    }
}

impl std::error::Error for ContributorMoved {}

/// How a step that both engines run ended. The step does its work and
/// says what came of it; it never picks the next state. The classic
/// lifecycle turns this into the ticket's next state (`Job::next_state`),
/// and the workflow engine into the outcome of the system step that ran it
/// (`graph/system.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepEnd {
    /// The checks passed, or the operator skipped them.
    ChecksPassed,
    /// The independent review found nothing to change.
    ReviewPassed,
    /// The agent changed the branch: it goes through the checks again.
    Changed,
    /// A check failed, and the agent fixes it once the ticket holds a
    /// worker slot.
    NeedsFix,
    /// The branch is pushed and this pull request is open.
    Published(u64),
    /// There was no feedback left to address: the pull request waits for
    /// its review.
    NoFeedback,
}

/// Stop the ticket with a reason for the human.
pub fn blocked(reason: impl Into<String>) -> anyhow::Error {
    Blocked(reason.into()).into()
}

/// Whether a ticket in a given state should give its worker slot to a
/// waiting job that outranks it: asked at each state change of a job that
/// holds a slot.
pub type Outranked = Arc<dyn Fn(State) -> bool + Send + Sync>;

/// The error of setting the git remotes. A host that went away says nothing
/// about the ticket, so it passes through for the scheduler to wait on; any
/// other failure blocks the ticket.
fn remotes_error(e: anyhow::Error, upstream: &str) -> anyhow::Error {
    if e.is::<HostGone>() {
        return e;
    }
    blocked(format!("cannot set the git remotes of {upstream}: {e:#}"))
}

/// Where the context is written: the worktree on the daemon's machine, a
/// directory of the server for a remote host.
fn context_root_at(
    site: &dyn Site,
    state_dir: &std::path::Path,
    ticket_id: i64,
    worktree: PathBuf,
) -> PathBuf {
    if site.host().is_none() {
        return worktree;
    }
    state_dir.join("host-context").join(ticket_id.to_string())
}

/// Whether the ticket's worktree exists on `site`; a ticket with none has
/// none to find.
async fn worktree_present(site: &dyn Site, worktree: Option<&std::path::Path>) -> Result<bool> {
    match worktree {
        Some(path) => site.exists(path).await,
        None => Ok(false),
    }
}

/// One ticket being moved through its states.
pub struct Job<'a> {
    svc: &'a Services,
    project: &'a ProjectSettings,
    ticket: Ticket,
    cancel: Option<Cancel>,
    /// Whether the job holds a worker slot, when the scheduler runs it. It
    /// stops where the ticket starts or stops needing one.
    worker: Option<bool>,
    /// Asked at each state change while the job holds a slot: when it says
    /// yes, the job stops so that the scheduler serves a waiting ticket
    /// nearer done first, and starts this one again at its new step.
    outranked: Option<Outranked>,
    /// The role text and resource versions the last turn of a new profile
    /// session used, for the session's pin.
    profile_used: Option<Box<ProfileUsed>>,
    /// The workflow run and step being worked on: their events carry them.
    step: Option<(i64, i64)>,
    /// A workflow step's own limit for one agent turn.
    timeout: Option<std::time::Duration>,
    /// Files written to `.amaru/context/` by the last `prepare_agent_input()`.
    context_files: Vec<String>,
    /// Where the agent's turn runs instead of the ticket's worktree: the
    /// temporary worktree of a merge of the ticket's parents (`turn_in`).
    turn_dir: Option<PathBuf>,
}

/// The role text and resource versions a profile's turn used.
struct ProfileUsed {
    role: String,
    resources: Vec<crate::ticket::PinnedResource>,
}

impl<'a> Job<'a> {
    pub fn new(svc: &'a Services, ticket: Ticket, cancel: Option<Cancel>) -> Result<Self> {
        let project = svc
            .settings
            .project(&ticket.repo)
            .with_context(|| format!("{} is not a configured project", ticket.repo))?;
        Ok(Self {
            svc,
            project,
            ticket,
            cancel,
            worker: None,
            outranked: None,
            profile_used: None,
            step: None,
            timeout: None,
            context_files: Vec::new(),
            turn_dir: None,
        })
    }

    /// Run as the scheduler does: with a worker slot or without one.
    #[must_use]
    pub const fn on_worker(mut self, held: bool) -> Self {
        self.worker = Some(held);
        self
    }

    /// Give the slot back at a state change when `outranked` says so.
    #[must_use]
    pub fn yield_to(mut self, outranked: Outranked) -> Self {
        self.outranked = Some(outranked);
        self
    }

    /// Whether the job holds a slot that a waiting job nearer done should
    /// have instead, now that the ticket is in its current state.
    fn outranked(&self) -> bool {
        self.worker == Some(true)
            && self
                .outranked
                .as_ref()
                .is_some_and(|outranked| outranked(self.ticket.state))
    }

    pub fn into_ticket(self) -> Ticket {
        self.ticket
    }

    /// The ticket as the job has it, saved or not.
    pub const fn ticket(&self) -> &Ticket {
        &self.ticket
    }

    /// The agent that works on this ticket now.
    fn agent(&self) -> Result<String> {
        self.svc.ticket_agent(self.project, &self.ticket)
    }

    /// The agent for `phase` of this ticket.
    fn phase_agent(&self, phase: Phase) -> Result<String> {
        self.svc.phase_agent(self.project, &self.ticket, phase)
    }

    fn target(&self) -> Target {
        let upstream = self.project.repo.clone();
        let fork = match &self.ticket.push_to {
            // Babysitting a branch on the upstream itself (a maintainer's PR):
            // push there, not to a fork. `push_target` stores the upstream here
            // when the PR's head is on it; reading it as `fork: None` keeps
            // `ensure_fork` a no-op and sends the branch to the upstream, where
            // the pull request's head lives. Repairs tickets already stored
            // with `push_to = <upstream>`, so no migration is needed.
            Some(r) if r.eq_ignore_ascii_case(&upstream) => None,
            Some(r) => Some(r.clone()),
            None => self.project.fork.clone(),
        };
        Target { upstream, fork }
    }

    /// Where the ticket's pull request is opened: inside the fork, from a
    /// branch of the fork, for a fork-first ticket not promoted yet;
    /// otherwise [`Job::target`]. `target` itself stays the real upstream:
    /// the remotes and `freshen` rebase on upstream's base either way.
    fn pr_target(&self) -> Target {
        match self.ticket.fork() {
            Some(fork) if self.ticket.fork_first_unpromoted() => Target {
                upstream: fork.to_owned(),
                fork: None,
            },
            _ => self.target(),
        }
    }

    /// Whether the ticket's pull request is the one inside the fork.
    fn pr_in_fork(&self) -> bool {
        self.pr_target() != self.target()
    }

    /// Make sure the project's fork exists, creating it when it is missing.
    /// The daemon decides this, never the agent: a fork it cannot use stops
    /// the ticket with the reason.
    async fn ensure_fork(&self) -> Result<()> {
        let target = self.target();
        match self.svc.forge.ensure_fork(&target).await {
            Ok(()) => Ok(()),
            Err(e) if e.is::<ForkError>() => Err(blocked(format!("{e:#}"))),
            Err(e) => {
                let fork = target.fork.unwrap_or_default();
                Err(e.context(format!("cannot make sure the fork {fork} exists")))
            }
        }
    }

    /// Make sure the fork exists and the clone and the ticket's worktree have
    /// `origin` = where branches are pushed and `upstream` = the repository
    /// pull requests go to. Runs before every agent turn and every push, so
    /// whatever the agent did to the remotes, the work goes to the same place.
    async fn ensure_remotes(&self) -> Result<()> {
        self.ensure_fork().await?;
        let target = self.target();
        // A turn run elsewhere (`turn_in`) checks where it runs: the ticket's
        // worktree may be gone, as for a ticket back from a terminal state.
        let worktree = self.turn_dir.as_deref().or(self.ticket.worktree.as_deref());
        self.svc
            .workspace
            .ensure_remotes(&target, worktree)
            .await
            .map_err(|e| remotes_error(e, &target.upstream))
    }

    /// Where this ticket's processes and files are: the workspace's own site,
    /// set up for the ticket's host by `Services::for_ticket`.
    fn site(&self) -> &dyn Site {
        self.svc.workspace.site()
    }

    /// Where the issue and review context is written: the worktree itself
    /// on the daemon's machine; for a remote host a directory on the
    /// server, which `turn_reading` then copies to the worktree.
    fn context_root(&self) -> Result<PathBuf> {
        let state = self.svc.settings.state_dir();
        Ok(context_root_at(
            self.site(),
            &state,
            self.ticket.id,
            self.turn_cwd()?,
        ))
    }

    fn worktree(&self) -> Result<PathBuf> {
        self.ticket
            .worktree
            .clone()
            .context("ticket has no worktree")
    }

    fn base_ref(&self) -> Result<String> {
        self.ticket.base_ref().context("ticket has no base")
    }

    /// The branch name on the remote: the PR's head ref for adopted tickets,
    /// the ticket's branch otherwise.
    fn remote_branch(&self) -> Result<String> {
        self.ticket
            .head_ref
            .clone()
            .or_else(|| self.ticket.branch.clone())
            .context("ticket has no branch")
    }

    fn save(&mut self) -> Result<()> {
        self.svc.store.save(&mut self.ticket)
    }

    fn event(&self, kind: &str, payload: &serde_json::Value) -> Result<()> {
        match self.step {
            Some((run, step)) => {
                self.svc
                    .store
                    .run_event(self.ticket.id, (run, Some(step)), kind, payload)
            }
            None => self.svc.store.event(self.ticket.id, kind, payload),
        }
    }

    /// Record an event whose loss only loses the note: a failure is
    /// logged and the job goes on.
    fn note_event(&self, kind: &str, payload: &serde_json::Value) {
        if let Err(e) = self.event(kind, payload) {
            self.log(&format!("cannot record the {kind} event: {e:#}"));
        }
    }

    /// Write a progress line to the daemon log.
    fn log(&self, message: &str) {
        crate::scheduler::log(&format!("{}: {message}", self.ticket.reference()));
    }

    fn transition(&mut self, next: State) -> Result<()> {
        let from = self.ticket.state;
        if from != next {
            self.log(&format!("{from} -> {next}"));
        }
        self.ticket.state = next;
        let run = self.step.map(|(run, step)| (run, Some(step)));
        let payload = json!({ "from": from, "to": next });
        self.svc
            .store
            .save_with_event(&mut self.ticket, run, "STATE", &payload)
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| *c.borrow())
    }

    /// Run steps until the ticket waits for a review, a human, or is done.
    pub async fn drive(&mut self) -> Result<()> {
        match Box::pin(self.run_steps()).await {
            Err(e) if e.is::<Conflict>() => Box::pin(self.give_way(&e)).await,
            other => other,
        }
    }

    /// Someone else saved the ticket while the job held it. Only an operator
    /// changes a ticket a job holds: they cancelled it, and maybe retried it
    /// since, or switched a ticket that had not started between the fork and
    /// upstream (`actions::set_fork_first`). Their change stands, but the
    /// job's copy keeps what the job did that the stored one lacks, such as
    /// a pull request it opened or an agent session. The job then ends; the
    /// scheduler starts it again if the ticket still needs work.
    async fn give_way(&mut self, conflict: &anyhow::Error) -> Result<()> {
        self.log(&format!("{conflict:#}; stopping to let that change stand"));
        let stored = self
            .svc
            .store
            .get(self.ticket.id)?
            .context("ticket vanished")?;
        if stored.state == State::Cancelled {
            return Box::pin(self.end_cancelled()).await;
        }
        self.keep_fork_switch(&stored);
        // Retrying a cancelled ticket sets these three; nothing else does.
        self.ticket.version = stored.version;
        self.ticket.state = stored.state;
        self.ticket.reason = stored.reason;
        self.ticket.blocked_from = stored.blocked_from;
        self.save()
    }

    /// Take the stored ticket's choice of working on the fork first, and the
    /// fork it pins, unless the job adopted a pull request meanwhile: the
    /// adopted pull request says where the work lives, whatever the switch.
    fn keep_fork_switch(&mut self, stored: &Ticket) {
        if self.ticket.origin == crate::ticket::Origin::Adopted {
            return;
        }
        let Some(fork_first) = stored.impl_data().map(|d| d.fork_first) else {
            return;
        };
        if let Some(d) = self.ticket.impl_data_mut() {
            d.fork_first = fork_first;
            self.ticket.push_to.clone_from(&stored.push_to);
        }
    }

    /// End the job on a cancelled ticket. When the operator cancelled it,
    /// their save stands at the stored version, and the job's copy, with
    /// the progress it made, is saved over it as cancelled. The job lets go
    /// of the issue and the worktree as a finished run does; the next sweep
    /// would delete the worktree of a cancelled ticket anyway.
    async fn end_cancelled(&mut self) -> Result<()> {
        let stored = self.svc.store.get(self.ticket.id)?;
        if let Some(stored) = stored.filter(|t| t.state == State::Cancelled) {
            self.ticket.version = stored.version;
        }
        self.transition(State::Cancelled)?;
        sync_run(self.svc, &self.ticket)?;
        release(self.svc, &mut self.ticket).await
    }

    /// Whether the job holds a worker slot exactly when the ticket needs one.
    /// Always so for a job that the scheduler does not run.
    fn slot_fits(&self) -> bool {
        self.worker
            .is_none_or(|held| held == self.project.ticket_uses_worker(&self.ticket))
    }

    /// Whether the job stops here and leaves the ticket to the scheduler:
    /// its need for a slot changed, or it entered a new step (`at` is the
    /// last one seen) that a waiting ticket nearer done outranks.
    fn hands_back(&self, at: &mut State) -> bool {
        if !self.slot_fits() {
            return true;
        }
        if self.ticket.state != *at {
            if self.outranked() {
                self.log("gives its worker slot to a ticket nearer done");
                return true;
            }
            *at = self.ticket.state;
        }
        false
    }

    async fn run_steps(&mut self) -> Result<()> {
        // A person may have started the ticket again after the merge, and the
        // scheduler starts it before it reads the pull request. When the read
        // fails the ticket rests and tries again: nothing is known of its work.
        if let Some(pr) = ended_pull(self.svc, &self.ticket).await? {
            return Box::pin(self.end_with(&pr)).await;
        }
        let mut at = self.ticket.state;
        while self.ticket.state.needs_slot() {
            if self.hands_back(&mut at) {
                return Ok(());
            }
            if self.is_cancelled() {
                return Box::pin(self.halt()).await;
            }
            if Box::pin(self.drive_workflow()).await? {
                return Ok(());
            }
            if let Err(e) = self.ensure_worktree().await {
                return self.stop(e).await;
            }
            // Checked outside the step, so a store error here is never
            // mistaken for a cancelled step.
            let guided = self.wants_guidance_turn()?;
            match Box::pin(self.step(guided)).await {
                Ok(next) => self.transition(next)?,
                Err(_) if self.is_cancelled() => return Box::pin(self.halt()).await,
                Err(e) => self.stop(e).await?,
            }
        }
        Ok(())
    }

    /// Drive the ticket's workflow run, when a workflow drives the ticket;
    /// false when none does and the built-in pipeline goes on.
    async fn drive_workflow(&mut self) -> Result<bool> {
        if matches!(self.ticket.state, State::Queued | State::Preparing) {
            return Ok(false);
        }
        let Some(run) = self.graph_run()? else {
            return Ok(false);
        };
        match Box::pin(self.drive_graph(run)).await {
            Ok(()) => {}
            Err(_) if self.is_cancelled() => Box::pin(self.halt()).await?,
            Err(e) => self.stop(e).await?,
        }
        Ok(true)
    }

    /// End the ticket with its pull request, which merged or was closed.
    async fn end_with(&mut self, pr: &PullRequest) -> Result<()> {
        self.log("its pull request is not open any more; stopped");
        end_with_pull(self.svc, &mut self.ticket, pr).await
    }

    /// The job was told to stop: the ticket was cancelled, its pull request
    /// merged or was closed, or new guidance came for its agent. For guidance
    /// the job ends where it is, and the scheduler starts it again on its next
    /// poll with the guidance first.
    ///
    /// Only a ticket stored as cancelled is cancelled: the stop may come
    /// after the job already used what it was for, such as skipped checks.
    async fn halt(&mut self) -> Result<()> {
        let stored = self
            .svc
            .store
            .get(self.ticket.id)?
            .context("ticket vanished")?;
        if stored.state == State::Cancelled {
            return Box::pin(self.end_cancelled()).await;
        }
        match ended_pull(self.svc, &self.ticket).await {
            Ok(Some(pr)) => return Box::pin(self.end_with(&pr)).await,
            Ok(None) => {}
            // The job ends here, and the next one reads it again.
            Err(e) => self.log(&format!("cannot read its pull request: {e:#}")),
        }
        let why = if !self.pending_guidance()?.is_empty() {
            "guidance"
        } else if self.ticket.state == State::Checking
            && self.svc.store.wants_check_skip(self.ticket.id)?
        {
            "skipped checks"
        } else {
            "a request it already handled"
        };
        self.log(&format!("stopped for {why}; the scheduler starts it again"));
        self.event("INTERRUPTED", &json!({ "for": why }))
    }

    /// Recreate a missing worktree (after cleanup or on a new machine).
    async fn ensure_worktree(&mut self) -> Result<()> {
        let needs = !matches!(self.ticket.state, State::Queued | State::Preparing);
        let present = worktree_present(self.site(), self.ticket.worktree.as_deref()).await?;
        if needs && !present {
            self.create_worktree().await?;
            self.save()?;
        }
        Ok(())
    }

    /// One step of the classic lifecycle, and the state it leads to: a
    /// guidance turn when `guided`, else the state's own step.
    async fn step(&mut self, guided: bool) -> Result<State> {
        if guided {
            let end = Box::pin(self.follow_guidance()).await?;
            return Ok(self.next_state(end));
        }
        let end = match self.ticket.state {
            State::Queued => return self.prepare().await,
            State::Preparing => return self.create_worktree().await,
            State::Analyzing => return Box::pin(self.analyze()).await,
            State::Planning => return Box::pin(self.plan()).await,
            State::Implementing => return Box::pin(self.implement()).await,
            State::Checking => Box::pin(self.check()).await?,
            State::SelfReview => Box::pin(self.self_review()).await?,
            State::Publishing => Box::pin(self.publish()).await?,
            State::AddressingReview => Box::pin(self.address_review()).await?,
            other => return Ok(other),
        };
        Ok(self.next_state(end))
    }

    /// Turn a step error into a blocked or cancelled ticket; pass others on.
    /// A ticket that struggled escalates to a stronger level when it can (#31),
    /// and blocks with the carried reason when it cannot.
    async fn stop(&mut self, error: anyhow::Error) -> Result<()> {
        if error.is::<Cancelled>() {
            return Box::pin(self.halt()).await;
        }
        if error.is::<Struggle>() {
            let Struggle(reason) = error
                .downcast::<Struggle>()
                .unwrap_or_else(|_| unreachable!("checked above"));
            if let Some(next) = Box::pin(self.escalate("a turn timed out")).await? {
                return self.transition(next);
            }
            return self.block(&reason).await;
        }
        match error.downcast::<Blocked>() {
            Ok(Blocked(reason)) => self.block(&reason).await,
            Err(other) => Err(other),
        }
    }

    /// Block the ticket because of an error the daemon could not recover from.
    pub async fn fail(&mut self, error: &anyhow::Error) -> Result<()> {
        self.block(&format!("{error:#}")).await
    }

    async fn block(&mut self, reason: &str) -> Result<()> {
        self.block_for(reason, Answer::Anywhere).await
    }

    async fn block_for(&mut self, reason: &str, answer: Answer) -> Result<()> {
        let run = self.step.map(|(run, step)| (run, Some(step)));
        let why = Why { reason, answer };
        block(self.svc, self.project, &mut self.ticket, &why, run).await
    }
}

/// Why a ticket stops, and where a person can answer it.
pub(crate) struct Why<'a> {
    pub reason: &'a str,
    pub answer: Answer,
}

/// Where a person can answer a blocked ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answer {
    /// Unblocking it, guidance or a reviewer's comment lets it go on.
    Anywhere,
    /// Only an answer on the web page does: a workflow approval, or a form
    /// with required fields. The reason says so.
    OnPage,
}

/// Stop a ticket with a reason for the human: record where it stopped, label
/// it, say so on the issue, and drop the working label. `run` attaches the
/// state event to a workflow step when one drives the ticket; the maintain
/// path (`poll_review`) passes `None`, as it does for its other events.
pub(crate) async fn block(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &mut Ticket,
    why: &Why<'_>,
    run: Option<(i64, Option<i64>)>,
) -> Result<()> {
    let reason = why.reason;
    let from = ticket.state;
    ticket.blocked_from = Some(from);
    ticket.blocked_at = Some(now());
    ticket.reason = Some(reason.to_owned());
    let labelled = try_label(svc, ticket, BLOCKED_LABEL).await;
    if from != State::Blocked {
        crate::scheduler::log(&format!(
            "{}: {from} -> {}",
            ticket.reference(),
            State::Blocked
        ));
    }
    ticket.state = State::Blocked;
    let payload = json!({ "from": from, "to": State::Blocked });
    svc.store.save_with_event(ticket, run, "STATE", &payload)?;
    let body = block_comment(project, ticket, reason, labelled, why.answer);
    comment_on(svc, ticket.forge_item().as_ref(), body.trim_end()).await?;
    // The ticket is saved as blocked already: failing here would count an
    // error and block it a second time, with a second comment.
    try_unlabel(svc, ticket, WORKING_LABEL).await;
    Ok(())
}

/// Say on the issue why an already blocked ticket stays blocked, in the
/// same words `block` uses.
pub(crate) async fn say_blocked(svc: &Services, ticket: &Ticket, reason: &str) -> Result<()> {
    let project = svc
        .settings
        .project(&ticket.repo)
        .with_context(|| format!("{} is not a configured project", ticket.repo))?;
    // `labels` holds the labels Amaru put on the issue itself.
    let labelled = ticket.labels.iter().any(|l| l == BLOCKED_LABEL);
    // The run ended: unblocking, guidance or a reviewer's comment starts a
    // new one, so any of them lets the ticket go on.
    let body = block_comment(project, ticket, reason, labelled, Answer::Anywhere);
    svc.source
        .comment(&ticket.repo, ticket.number, body.trim_end())
        .await
}

/// The comment a blocked ticket posts: the reason, how to let it continue, and
/// whether a reviewer can answer on the issue to resume it.
///
/// Every sentence here is written in the indicative, never as an instruction
/// ("removing the label lets it continue", not "remove the label to let it
/// continue"). The comment lands on the issue, and the issue's comments are
/// untrusted input that the prompt guard screens on the next turn
/// (`screen.rs`): an imperative sentence addressed to the reader scores as a
/// prompt injection, and Amaru's own comment then blocks the work it
/// describes. The wording is covered by `block_comment_reads_as_benign`.
fn block_comment(
    project: &ProjectSettings,
    ticket: &Ticket,
    reason: &str,
    labelled: bool,
    answer: Answer,
) -> String {
    // A ticket that waits for a choice of mode, or for an answer on the web
    // page, says how to answer in its reason; unblocking it any other way
    // would only ask again.
    let choosing = ticket.awaiting_mode().is_some() || answer == Answer::OnPage;
    let next = if choosing {
        String::new()
    } else if labelled {
        format!("Removing the `{BLOCKED_LABEL}` label lets it continue.")
    } else {
        format!("Running `amaru unblock {}` lets it continue.", ticket.id)
    };
    let reviewers = project.jira.is_none() && !project.review.reviewers.is_empty();
    let answer = if answer == Answer::OnPage && reviewers {
        "A comment here from one of the project's reviewers is kept as directions for the next agent step; the request itself is answered on the web page."
    } else if choosing || !reviewers {
        ""
    } else {
        " A comment here from one of the project's reviewers also resumes it, and that comment becomes the directions for the next agent step."
    };
    format!("Amaru stopped working on this issue:\n\n> {reason}\n\n{next}{answer}")
}

/// Take a label off the ticket's issue, after the ticket's new state is
/// decided. A failure (a bot without triage rights, GitHub down) is logged:
/// failing the job then would act on a ticket that has already moved on,
/// and the label only tells people what Amaru is doing.
pub async fn try_unlabel(svc: &Services, ticket: &Ticket, label: &str) {
    if let Err(e) = remove_label_on(svc, ticket.forge_item().as_ref(), label).await {
        crate::scheduler::log(&format!(
            "{}: cannot remove the {label} label: {e:#}",
            ticket.reference()
        ));
    }
}

/// Add a label to the ticket's issue and remember it; true when it is on the
/// issue.
///
/// Labelling needs write access to the repository, which a bot that
/// contributes through a fork often lacks. Without it the ticket goes on and
/// the failure is logged and recorded as an event.
pub async fn try_label(svc: &Services, ticket: &mut Ticket, label: &str) -> bool {
    match add_label_on(svc, ticket.forge_item().as_ref(), label).await {
        Ok(false) => false,
        Ok(true) => {
            if !ticket.labels.iter().any(|l| l == label) {
                ticket.labels.push(label.to_owned());
            }
            true
        }
        Err(e) => {
            let error = format!("{e:#}");
            crate::scheduler::log(&format!(
                "{}: cannot add the {label} label: {error}",
                ticket.reference()
            ));
            let payload = json!({ "label": label, "error": error });
            // Losing this event only loses the note; the ticket goes on.
            crate::scheduler::log_err(
                svc.store.event(ticket.id, "LABEL_SKIPPED", &payload),
                &format!("{}: cannot record LABEL_SKIPPED", ticket.reference()),
            );
            false
        }
    }
}

/// Resume a blocked ticket where it stopped, with fresh fix budgets.
pub fn unblock(ticket: &mut Ticket) {
    ticket.state = ticket.blocked_from.take().unwrap_or(State::Queued);
    ticket.reason = None;
    ticket.blocked_at = None;
    ticket.labels.retain(|l| l != BLOCKED_LABEL);
    ticket.fix_rounds = 0;
    // The catch-up and base rebase turns run afresh too, so a ticket that
    // blocked because a conflict outlasted its turns gets the agent again
    // instead of hitting the same spent budget and blocking at once.
    ticket.rebase_turns = 0;
    ticket.second_opinion = None;
    // Checks run afresh: the person may have fixed what made them fail.
    ticket.checks = None;
    // A human looked at the ticket: the text the guard stopped may pass.
    if let Some(fingerprint) = ticket.guard_rejected.take()
        && !ticket.guard_allowed.contains(&fingerprint)
    {
        ticket.guard_allowed.push(fingerprint);
    }
    ticket.addressing_feedback.clear();
    // A person who unblocks the ticket starts from a clean slate: the
    // comments offered again are no longer tracked as skipped.
    ticket.unanswered_feedback.clear();
    // Whatever state it stopped in: a workflow can stop on its review rounds
    // in one step and be resumed at another.
    ticket.review_rounds = 0;
}

#[cfg(test)]
mod remote;
#[cfg(test)]
mod tests;
