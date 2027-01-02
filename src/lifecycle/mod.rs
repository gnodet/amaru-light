//! The ticket lifecycle: from a claimed issue to a pull request that a
//! human merges, with review feedback handled in the same agent session.

mod analyze;
mod approval;
mod attribution;
mod backport;
mod branch;
mod build;
pub(crate) mod context;
mod description;
mod escalate;
mod graph;
mod guide;
mod history;
mod item;
mod limit;
mod mcp;
mod notice;
mod opinion;
mod plan;
mod pr_base;
mod pr_review;
mod profile;
mod promote;
mod quiet;
mod read_only;
mod rerun;
mod resolve;
mod review;
mod reviewer;
mod risk;
mod scope;
mod screen;
pub(crate) mod secrets;
mod settle;
mod stack;
mod steps;
mod turn;

use crate::{
    access::KnownRights,
    db::{AgentScope, Conflict, Note, Store, now},
    forge::{Forge, ForkError, Issue, PullRequest, Target, TicketSource},
    host::{Hub, RemoteSite},
    login::SignIns,
    process::Cancel,
    prompts::Prompts,
    scheduler::Slots,
    settings::{Level, ProjectSettings, SelfReview, Settings},
    site::{GoneSite, HostGone, Site},
    ticket::{EffortSource, ForgeItem, Goal, State, Ticket},
    workflow::{model::SystemAction, records::Intervention},
    worktree::Workspace,
};
use anyhow::{Context, Result};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    fmt,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

pub use approval::{keep_last_notes, refresh_decision};
pub use branch::delete_owed;
pub(crate) use build::{describe as describe_build, poll as poll_build};
#[cfg(test)]
pub use graph::disagreement;
pub use graph::{
    ReviewEnd, Taken, answer, deliver_guidance, end_retry, end_review, give_runs, go_on,
    promotion_blocked, request_promotion, resume_run, run_graph, start as start_run, stopped_in,
    take_stopped, waits_on_page,
};
pub use item::comment_on;
use item::{add_label_on, remove_label_on};
pub use limit::{LimitStop, UsageLimited};
pub use mcp::McpChoice;
pub use notice::is_bot_notice;
pub use plan::PLAN_FILE;
pub use pr_review::{PostedRound, asked_again, last_findings, posted_rounds};
pub use promote::parent_not_done;
pub use resolve::{Resolved, default_account, login_of};
use review::release;
pub use review::{
    end_with_pull, ended_pull, finish, new_reviews, poll_review, poll_review_with,
    waits_for_reviewers,
};
pub use reviewer::Reviewer;
pub use stack::{
    delete_owed_integrations, drop_integration, drop_unused_integration, parent_ticket,
    stack_conflict_holds,
};
pub use steps::{is_pull, waiting_for};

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
    /// The pull requests of the projects, which are on GitHub whatever tracker
    /// holds their issues.
    pub pulls: Arc<dyn TicketSource>,
    pub forge: Arc<dyn Forge>,
    /// The second account that posts the reviews of pull requests, when the
    /// daemon has one (`review_token_env`). Set at the start.
    pub reviewer: Option<Arc<Reviewer>>,
    pub workspace: Workspace,
    pub prompts: Prompts,
    /// The built-in prompt guard loaded in memory, when the guard is on and
    /// uses the built-in `amaru-guard`. `None` falls back to the subprocess:
    /// the guard is off, uses a custom command, or its model failed to load.
    pub classifier: Option<Arc<crate::guard::Loaded>>,
    /// The program that runs plugins (`plugins::host`): the daemon's own.
    pub plugin_host: PathBuf,
    /// Whether each agent is signed in, as the scheduler last checked.
    pub sign_ins: Arc<SignIns>,
    /// What the account may do on each repository, as last learned.
    pub rights: Arc<KnownRights>,
    /// Ticket ids whose error backoff should be cleared by the scheduler.
    pub retries: Arc<Mutex<HashSet<i64>>>,
    /// The errors in a row of each ticket, and its rest after them, by id.
    pub errors: Arc<Mutex<HashMap<i64, crate::scheduler::Errors>>>,
    /// The tickets a usage limit stopped, by id.
    pub limit_stops: Arc<Mutex<HashMap<i64, LimitStop>>>,
    /// Ticket ids whose build output is being freed: the scheduler starts no
    /// job on them, and a waiting job that gets its slot waits, until it is
    /// done (see [`crate::cleanup::free_build`]).
    pub cleaning: Arc<Mutex<HashSet<i64>>>,
    /// Wakes the scheduler loop when a ticket needs attention now.
    pub wake: Arc<Notify>,
    /// Ticket ids that need `maintain()` now, pushed by actions.
    pub wake_ids: Arc<Mutex<Vec<i64>>>,
    /// The worker slots the scheduler hands out, and who waits for one.
    pub(crate) slots: Arc<Slots>,
    /// The hub that tracks connected remote hosts, when hosts are enabled.
    pub hub: Option<Arc<Hub>>,
}

impl fmt::Debug for Services {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Services").finish_non_exhaustive()
    }
}

impl Services {
    /// The tracker that holds a ticket's `item`: where its comments and
    /// labels go.
    pub(crate) fn items(&self, item: &ForgeItem) -> &dyn TicketSource {
        if item.pull {
            self.pulls.as_ref()
        } else {
            self.source.as_ref()
        }
    }

    /// Take any known secret out of text Amaru is about to post for `ticket`,
    /// and note on the ticket that it did. `where_` names what is being posted,
    /// for the log and the event.
    pub(crate) fn redact_outgoing(
        &self,
        ticket: &Ticket,
        where_: &str,
        text: &str,
    ) -> Result<String> {
        let (out, removed) = self.redact_secrets(text)?;
        if !removed.is_empty() {
            crate::scheduler::log(&format!(
                "{}: held a secret out of a {where_} before posting it: {}",
                ticket.reference(),
                removed.join(", ")
            ));
            if let Err(e) = self.store.event(
                ticket.id,
                "SECRET_REDACTED",
                &serde_json::json!({ "where": where_, "secrets": removed }),
            ) {
                crate::scheduler::log(&format!(
                    "{}: cannot record the SECRET_REDACTED event: {e:#}",
                    ticket.reference()
                ));
            }
        }
        Ok(out)
    }

    /// The issue `ticket` works on, as it is now. For a failed build that no
    /// issue reports, what the ticket knows of the build.
    pub(crate) async fn issue_of(&self, ticket: &Ticket) -> Result<Issue> {
        if let Some(item) = ticket.forge_item() {
            return self.source.issue(&item.repo, item.number).await;
        }
        Ok(Issue {
            number: ticket.number,
            title: ticket.title.clone(),
            body: ticket.body.clone(),
            open: true,
            ..Issue::default()
        })
    }

    /// Tell the open web pages that an agent signed in or out.
    pub(crate) fn tell_sign_ins(&self) {
        let what = crate::changes::Config::Accounts;
        let notice = crate::changes::Notice::Config { what };
        self.store.changes().publish(notice);
    }

    /// Tell the open web pages of a change of ticket `id` that its row does not
    /// hold, once it can be read.
    pub(crate) fn tell_ticket(&self, id: i64) {
        let notice = crate::changes::Notice::Ticket { id };
        self.store.changes().publish(notice);
    }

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
        match ticket.host().filter(|_| self.hub.is_some()) {
            Some(host) => self.on_host(host, wait),
            None => Ok(Arc::clone(self)),
        }
    }

    /// Like [`for_ticket`](Self::for_ticket) but for the main loop, which
    /// must look after a ticket even when its host is away: a merged pull
    /// request must still end the ticket, and a closed issue must cancel it.
    /// For an away host, the returned services have a site that fails each
    /// call with `HostGone`, so `present_worktree` and `release` handle it
    /// gracefully.
    pub fn for_ticket_maintain(self: &Arc<Self>, ticket: &Ticket) -> Arc<Self> {
        let Some(hub) = &self.hub else {
            return Arc::clone(self);
        };
        let Some(host) = ticket.host() else {
            return Arc::clone(self);
        };
        if let Ok(svc) = self.on_host(host, QUICK_WAIT) {
            return svc;
        }
        // The host is away: `on_host` said `HostGone`, and nothing else.
        let site: Arc<dyn Site> = Arc::new(GoneSite(host.to_owned()));
        let root = hub.root(host).unwrap_or_default();
        let mut copy = (**self).clone();
        copy.workspace = self.workspace.on_host(site, &root);
        Arc::new(copy)
    }

    /// The services whose workspace and site are those of `host`, whose
    /// calls wait up to `wait`: the one place a host's site is made, for a
    /// ticket's job, the main loop, the sign-in checks and the cleanup alike.
    /// An offline or unknown host is `HostGone`; without hosts it is an
    /// error.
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

    /// The agent new tickets of `project` get: the one chosen on the web
    /// page or the command line, else the project's own.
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

    /// The agents whose account `project` needs: those new work gets, those
    /// that review pull requests, and `project.agent`, which tickets with a
    /// session from before agents could change fall back to.
    pub fn account_agents(&self, project: &ProjectSettings) -> Result<Vec<String>> {
        let mut names = self.project_agents(project)?;
        if !names.contains(&project.agent) {
            names.push(project.agent.clone());
        }
        Ok(with_pr_reviewers(project, names))
    }

    /// The agents `ticket` needs: its own and its project's independent
    /// reviewer, or those that review its pull request.
    pub fn ticket_agents(&self, project: &ProjectSettings, ticket: &Ticket) -> Result<Vec<String>> {
        if ticket.goal() == Goal::Review {
            return self.run_reviewers(project, ticket);
        }
        Ok(with_reviewer(project, self.ticket_agent(project, ticket)?))
    }

    /// Every agent a job of `ticket` may run: those it needs, the project's
    /// fallback and pull request reviewers, and those of its workflow.
    pub fn job_agents(&self, project: &ProjectSettings, ticket: &Ticket) -> Result<Vec<String>> {
        let mut names = with_pr_reviewers(project, self.ticket_agents(project, ticket)?);
        names.push(project.agent.clone());
        names.extend(project.effort_agents().into_iter().map(str::to_owned));
        names.extend(graph::workflow_agents(self, project, ticket)?);
        names.sort();
        names.dedup();
        Ok(names)
    }

    /// Who reviews in the workflow run of `ticket`: the agents its review steps
    /// name, and its reviewers when one names none or no run started yet.
    fn run_reviewers(&self, project: &ProjectSettings, ticket: &Ticket) -> Result<Vec<String>> {
        let Some(run) = self.store.active_run(ticket.id)? else {
            return self.reviewers(project, ticket);
        };
        let mut names: Vec<String> = Vec::new();
        for node in &run_graph(self, &run)?.nodes {
            if node.kind.action() != Some(SystemAction::Review) {
                continue;
            }
            let step = self.step_reviewers(project, ticket, node.kind.named_agent())?;
            names.extend(step);
        }
        names.sort();
        names.dedup();
        Ok(names)
    }

    /// Who reviews in a review step: the agent it names, else the ticket's
    /// reviewers.
    fn step_reviewers(
        &self,
        project: &ProjectSettings,
        ticket: &Ticket,
        named: Option<&str>,
    ) -> Result<Vec<String>> {
        match named {
            Some(agent) => Ok(vec![agent.to_owned()]),
            None => self.reviewers(project, ticket),
        }
    }

    /// Who reviews the pull request of `ticket` where its workflow names nobody,
    /// in order: the agent a person chose for it, else those of
    /// `pr_review.agents`, else the project's review agent.
    pub fn reviewers(&self, project: &ProjectSettings, ticket: &Ticket) -> Result<Vec<String>> {
        let chosen = self.store.chosen_agent(&AgentScope::Ticket(ticket.id))?;
        if let Some(agent) = self.defined(chosen)? {
            return Ok(vec![agent]);
        }
        if !project.pr_review.agents.is_empty() {
            return Ok(project.pr_review.agents.clone());
        }
        Ok(vec![self.phase_agent(project, ticket, Phase::Review)?])
    }

    /// Who reviews a pull request of `project` that has no ticket yet.
    pub fn new_reviewers(&self, project: &ProjectSettings) -> Result<Vec<String>> {
        let origin = crate::ticket::Origin::Autonomous;
        let mut ticket = Box::new(Ticket::new(
            0,
            project.repo.clone(),
            0,
            String::new(),
            origin,
        ));
        ticket.data = crate::ticket::TicketData::Review(Box::default());
        self.reviewers(project, &ticket)
    }

    /// `name` when that runtime or profile is there: a session may name one
    /// that was removed since.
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
        let agents = &project.effort.agents;
        match phase {
            Phase::Implement => self.implement_agent(project, ticket),
            Phase::Review => match agents.review.get(&level).cloned() {
                Some(agent) => Ok(agent),
                None => self.review_agent(project, ticket),
            },
            Phase::Plan => agents
                .plan
                .get(&level)
                .cloned()
                .map_or_else(|| self.ticket_agent(project, ticket), Ok),
        }
    }

    /// The implement agent: a person's choice for the ticket wins, then a
    /// running session keeps its agent so a profile change does not break
    /// `--resume`; only an escalation (#31) starts a new session.
    fn implement_agent(&self, project: &ProjectSettings, ticket: &Ticket) -> Result<String> {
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
        self.level_agent(project, ticket.effort_level(project))
    }

    /// The agent a fresh implement session gets at `level`:
    /// `effort.agents.implement[level]`, else the project's default.
    pub fn level_agent(&self, project: &ProjectSettings, level: Level) -> Result<String> {
        let mapped = project.effort.agents.implement.get(&level).cloned();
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
/// without changing how a level is applied; see `amaru-docs/08 Engineering/amaru-light/architecture.md`.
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

/// Add the agents that review pull requests to `names`. Not among those new
/// issues need: a signed-out one must not stop their work.
pub(crate) fn with_pr_reviewers(project: &ProjectSettings, mut names: Vec<String>) -> Vec<String> {
    for reviewer in &project.pr_review.agents {
        if !names.contains(reviewer) {
            names.push(reviewer.clone());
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

/// What a workflow adds to the implement prompt.
#[derive(Debug)]
struct Brief {
    /// Other steps ran, or this one completed, since it last stopped: it
    /// starts from the issue rather than continuing from a stop.
    first: bool,
    /// The step's own scope, constraints and criteria, what earlier steps
    /// reported or handed over, and what people answered.
    notes: String,
}

/// How a built-in step ended. The step does its work and says what came of
/// it; it never picks what follows. The workflow engine turns this into the
/// outcome of the system step that ran it (`graph/system.rs`).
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

/// Whether a ticket, at the step it is at now, should give its worker slot
/// up, and why: asked at each state change of a job that holds a slot.
pub type Outranked = Arc<dyn Fn(&Ticket) -> Option<Yield> + Send + Sync>;

/// Why a job gives its worker slot up at a state change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Yield {
    /// A waiting job outranks the ticket's new step.
    Outranked,
    /// The daemon is paused: no step starts until it is resumed.
    Paused,
}

impl Yield {
    /// What the job's log says when it stops.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Outranked => "gives its worker slot to a ticket nearer done",
            Self::Paused => "gives its worker slot up: the daemon is paused",
        }
    }
}

/// The error of setting the git remotes. A host that went away says nothing
/// about the ticket, so it passes through for the scheduler to wait on; so
/// does a network that cannot be reached, as changed remotes are fetched.
/// Any other failure blocks the ticket.
fn remotes_error(e: anyhow::Error, upstream: &str) -> anyhow::Error {
    if e.is::<HostGone>() {
        return e;
    }
    let what = format!("cannot set the git remotes of {upstream}");
    if crate::process::is_unreachable(&e) {
        return e.context(what);
    }
    blocked(format!("{what}: {e:#}"))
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
    /// The guidance in the prompt of the next turn, until the ticket's session
    /// has it.
    delivered: Vec<i64>,
    /// Files written to `.amaru/context/` by the last `prepare_agent_input()`.
    context_files: Vec<String>,
    /// Where the agent's turn runs instead of the ticket's worktree: the
    /// temporary worktree of a merge of the ticket's parents (`turn_in`).
    turn_dir: Option<PathBuf>,
    /// The guidance the guidance turn under way follows: an escalation gives
    /// it back to the stronger agent (#31).
    guiding: Vec<i64>,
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
            delivered: Vec::new(),
            context_files: Vec::new(),
            turn_dir: None,
            guiding: Vec::new(),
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

    /// Whether the job should give its slot up now that the ticket is in
    /// its current state, and why: a waiting job nearer done should have it,
    /// or the daemon is paused.
    fn yields(&self) -> Option<Yield> {
        if self.worker != Some(true) {
            return None;
        }
        self.outranked
            .as_ref()
            .and_then(|outranked| outranked(&self.ticket))
    }

    /// Whether the job gives its slot up now (see [`Self::yields`]), with
    /// why in its log.
    fn gives_slot_up(&self) -> bool {
        let why = self.yields();
        if let Some(why) = why {
            self.log(why.reason());
        }
        why.is_some()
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

    /// The agent that works on the ticket's branch in its session: the
    /// implement agent, so that a turn without a session, as right after an
    /// escalation (#31), runs the level's agent and not the project's default.
    fn worker(&self) -> Result<String> {
        self.phase_agent(Phase::Implement)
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

    /// Whether the ticket ever pushes a branch: a review of another person's
    /// pull request and a discussion never do, so they need no fork and make
    /// no GitHub call for one.
    fn pushes(&self) -> bool {
        self.ticket.goal() != Goal::Review && !self.ticket.is_discussion()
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
        if !self.pushes() {
            // It pushes nothing, so it needs no fork; `sync` set the remotes.
            return Ok(());
        }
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

    /// Where the issue and review context is written: the turn's folder
    /// itself on the daemon's machine (the worktree, unless `turn_in` runs
    /// the turn elsewhere); for a remote host a directory on the server,
    /// which `turn_reading` then copies to the turn's folder.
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
        self.ticket
            .base_ref(&self.project.base_branch)
            .context("ticket has no base")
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
        self.transition_with(next, |_| Ok(()))
    }

    /// Move the ticket on, with the store calls in `also`: all is saved or
    /// nothing is (`Store::save_with`).
    fn transition_with(
        &mut self,
        next: State,
        also: impl FnOnce(&Ticket) -> Result<()>,
    ) -> Result<()> {
        let from = self.ticket.state;
        if from != next {
            self.log(&format!("{from} -> {next}"));
        }
        self.ticket.state = next;
        let run = self.step.map(|(run, step)| (run, Some(step)));
        let payload = json!({ "from": from, "to": next });
        let note = Note {
            run,
            ..Note::of("STATE", &payload)
        };
        self.svc
            .store
            .save_with(&mut self.ticket, Some(&note), also)
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| *c.borrow())
    }

    /// Run steps until the ticket waits for a review, a human, or is done.
    pub async fn drive(&mut self) -> Result<()> {
        match Box::pin(self.run_steps()).await {
            Err(e) if e.is::<Conflict>() => Box::pin(self.give_way(&format!("{e:#}"))).await,
            other => other,
        }
    }

    /// Someone else saved the ticket while the job held it. Only an operator
    /// changes a ticket a job holds: they cancelled it, and maybe retried it
    /// since, or answered what it had just stopped for, or set its effort on
    /// the page while it was preparing or planning, or switched a ticket that
    /// had not started between the fork and upstream
    /// (`actions::set_fork_first`). Their change stands, but the job's copy
    /// keeps what the job did that the stored one lacks, such as a pull
    /// request it opened or an agent session. The job then ends; the
    /// scheduler starts it again if the ticket still needs work.
    async fn give_way(&mut self, why: &str) -> Result<()> {
        self.log(&format!("{why}; stopping to let that change stand"));
        let stored = self
            .svc
            .store
            .get(self.ticket.id)?
            .context("ticket vanished")?;
        if stored.state == State::Cancelled {
            return Box::pin(self.end_cancelled()).await;
        }
        self.keep_fork_switch(&stored);
        self.ticket.version = stored.version;
        self.ticket.state = stored.state;
        self.ticket.reason = stored.reason;
        self.ticket.blocked_from = stored.blocked_from;
        self.ticket.blocked_at = stored.blocked_at;
        // A person may have set the effort on the page (set_effort) while the
        // job held the ticket; keep their choice over the job's older copy, so
        // the level and plan they chose are not lost when the job saves.
        if stored
            .effort
            .as_ref()
            .is_some_and(|e| e.source == EffortSource::User)
        {
            self.ticket.effort = stored.effort;
        }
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
        let svc = self.svc;
        self.transition_with(State::Cancelled, |t| end_review(svc, t, ReviewEnd::Closed))?;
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
    /// last one seen) that a waiting ticket nearer done outranks, or the
    /// daemon is paused.
    fn hands_back(&self, at: &mut State) -> bool {
        if !self.slot_fits() {
            return true;
        }
        if self.ticket.state != *at {
            if self.gives_slot_up() {
                return true;
            }
            *at = self.ticket.state;
        }
        false
    }

    /// Prepare a new ticket, then drive its workflow run.
    async fn run_steps(&mut self) -> Result<()> {
        // A person may have started the ticket again after the merge, and the
        // scheduler starts it before it reads the pull request. When the read
        // fails the ticket rests and tries again: nothing is known of its work.
        if let Some(pr) = ended_pull(self.svc, &self.ticket).await? {
            return Box::pin(self.end_with(&pr)).await;
        }
        self.regain_guidance()?;
        let mut at = self.ticket.state;
        while self.ticket.state.needs_slot() {
            if self.hands_back(&mut at) {
                return Ok(());
            }
            if self.is_cancelled() {
                return Box::pin(self.halt()).await;
            }
            let next = match self.ticket.state {
                State::Queued => Box::pin(self.prepare()).await,
                State::Preparing => Box::pin(self.create_worktree()).await,
                _ => return Box::pin(self.drive_workflow()).await,
            };
            match next {
                Ok(next) => self.transition(next)?,
                Err(_) if self.is_cancelled() => return Box::pin(self.halt()).await,
                Err(e) => self.stop(e).await?,
            }
        }
        Ok(())
    }

    async fn drive_workflow(&mut self) -> Result<()> {
        let run = self.graph_run()?;
        match Box::pin(self.drive_graph(run)).await {
            Ok(()) => {}
            Err(_) if self.is_cancelled() => Box::pin(self.halt()).await?,
            Err(e) => self.stop(e).await?,
        }
        Ok(())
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
        if stored.is_resolved() {
            // A person resolved the discussion during the turn: their save,
            // which ended the run, stands, and nothing starts it again.
            return Box::pin(self.give_way("the discussion was resolved")).await;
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
        let present = worktree_present(self.site(), self.ticket.worktree.as_deref()).await?;
        if !present {
            self.create_worktree().await?;
            self.save()?;
        }
        Ok(())
    }

    /// Turn a step error into a blocked or cancelled ticket; pass others on.
    async fn stop(&mut self, error: anyhow::Error) -> Result<()> {
        if error.is::<Cancelled>() {
            return Box::pin(self.halt()).await;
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
        self.block_for(&Why::anywhere(reason)).await
    }

    fn save_blocked(&mut self, why: &Why<'_>) -> Result<()> {
        let run = self.step.map(|(run, step)| (run, Some(step)));
        save_blocked(self.svc, &mut self.ticket, why, run)
    }

    async fn block_for(&mut self, why: &Why<'_>) -> Result<()> {
        let run = self.step.map(|(run, step)| (run, Some(step)));
        block(self.svc, self.project, &mut self.ticket, why, run).await
    }
}

/// Why a ticket stops, and where a person can answer it.
pub(crate) struct Why<'a> {
    pub reason: &'a str,
    pub answer: Answer,
    /// The request its workflow run waits for: the run is suspended with it.
    pub request: Option<&'a Intervention>,
}

impl<'a> Why<'a> {
    /// A stop that unblocking the ticket in any way lets go on.
    pub(crate) const fn anywhere(reason: &'a str) -> Self {
        Self {
            reason,
            answer: Answer::Anywhere,
            request: None,
        }
    }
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

/// Stop a ticket with a reason for the human: record where it stopped, then
/// tell people ([`say_why`]). `run` attaches the state event to a workflow step
/// when one drives the ticket; the maintain path (`poll_review`) passes `None`,
/// as it does for its other events.
pub(crate) async fn block(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &mut Ticket,
    why: &Why<'_>,
    run: Option<(i64, Option<i64>)>,
) -> Result<()> {
    save_blocked(svc, ticket, why, run)?;
    say_why(svc, project, ticket, why.answer).await
}

/// Save a ticket that stops, with its run suspended when it stops for a request.
fn save_blocked(
    svc: &Services,
    ticket: &mut Ticket,
    why: &Why<'_>,
    run: Option<(i64, Option<i64>)>,
) -> Result<()> {
    let from = ticket.state;
    ticket.blocked_from = Some(from);
    ticket.blocked_at = Some(now());
    ticket.reason = Some(why.reason.to_owned());
    if from != State::Blocked {
        crate::scheduler::log(&format!(
            "{}: {from} -> {}",
            ticket.reference(),
            State::Blocked
        ));
    }
    ticket.state = State::Blocked;
    let payload = json!({ "from": from, "to": State::Blocked, "reason": why.reason });
    let note = Note {
        run,
        ..Note::of("STATE", &payload)
    };
    svc.store.save_with(ticket, Some(&note), |_| {
        why.request.map_or(Ok(()), |i| graph::suspend_for(svc, i))
    })
}

/// Tell people that a ticket saved as blocked stopped: label its issue, say why
/// there, and drop the working label. What a review waits for on the web page
/// is not said on the pull request: its author would read about a review that
/// nobody approved yet.
async fn say_why(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &mut Ticket,
    answer: Answer,
) -> Result<()> {
    if label_blocked(svc, ticket).await? {
        let private = ticket.goal() == Goal::Review && answer == Answer::OnPage;
        if !private && let Err(e) = comment_blocked(svc, project, ticket, answer).await {
            // Passed on, an outage would read as if the ticket went on by
            // itself; the reason is on its page.
            if !crate::process::is_unreachable(&e) && !crate::process::is_out_of_time(&e) {
                return Err(e);
            }
            crate::scheduler::log(&format!(
                "{}: cannot say on the issue why it is blocked: {e:#}",
                ticket.reference()
            ));
        }
    } else if ticket.state != State::Blocked {
        return Ok(());
    }
    // The ticket is saved as blocked already: failing here would count an
    // error and block it a second time, with a second comment.
    drop_working_label(svc, ticket).await;
    Ok(())
}

/// Take the working label off what `ticket` worked on. A review never puts it
/// on: a pull request that has it got it from someone else.
async fn drop_working_label(svc: &Services, ticket: &Ticket) {
    if ticket.goal() != Goal::Review {
        try_unlabel(svc, ticket, WORKING_LABEL).await;
    }
}

/// Label the issue of a ticket saved as blocked. False when a person let the
/// ticket go on meanwhile, or rejected what it waits for: `ticket` is then as
/// they left it, since the caller saved all it had, and the label stays only on
/// a ticket that is still blocked. A cancel is for the job to settle
/// (`Conflict`).
pub(crate) async fn label_blocked(svc: &Services, ticket: &mut Ticket) -> Result<bool> {
    let known = ticket.labels.len();
    try_label(svc, ticket, BLOCKED_LABEL).await;
    let added = ticket.labels.len() > known;
    let stored = svc.store.get(ticket.id)?.context("ticket vanished")?;
    if stored.version == ticket.version {
        if added {
            svc.store.save(ticket)?;
        }
        return Ok(true);
    }
    if added && stored.state != State::Blocked {
        try_unlabel(svc, &stored, BLOCKED_LABEL).await;
    }
    if stored.state.is_terminal() {
        return Err(crate::db::Conflict { id: ticket.id }.into());
    }
    *ticket = stored;
    if added && ticket.state == State::Blocked {
        ticket.labels.push(BLOCKED_LABEL.to_owned());
        svc.store.save(ticket)?;
    }
    Ok(false)
}

/// Say on the issue why a ticket blocked for an answer stays blocked after a
/// person rejected it, in the same words `block` uses. The author of a pull
/// request does not hear that its review was rejected.
pub(crate) async fn say_blocked(svc: &Services, ticket: &Ticket) -> Result<()> {
    if ticket.goal() == Goal::Review {
        return Ok(());
    }
    let project = svc
        .settings
        .project(&ticket.repo)
        .with_context(|| format!("{} is not a configured project", ticket.repo))?;
    // The run ended: unblocking, guidance or a reviewer's comment starts a
    // new one, so any of them lets the ticket go on.
    comment_blocked(svc, project, ticket, Answer::Anywhere).await
}

async fn comment_blocked(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    answer: Answer,
) -> Result<()> {
    // `labels` holds the labels Amaru put on the issue itself.
    let labelled = ticket.labels.iter().any(|l| l == BLOCKED_LABEL);
    let reason = ticket.reason.as_deref().unwrap_or_default();
    let mut body = block_comment(project, ticket, reason, labelled, answer);
    if ticket.goal() == Goal::Review && svc.secret_in(&body)?.is_some() {
        let reason =
            "The reason holds a secret of this installation, so it is on Amaru's web page only.";
        body = block_comment(project, ticket, reason, labelled, answer);
    }
    comment_on(svc, ticket, body.trim_end()).await
}

/// The comment a blocked ticket posts: the reason, how to let it continue, and
/// whether a reviewer can answer on the issue to resume it.
///
/// It says what happens, never what to do, and so must every `reason` a ticket
/// stops with: a sentence in the imperative reads to the prompt guard like an
/// injection ("Remove the label" scores 98.7%, "Removing the label" 0.9%). On an
/// issue Amaru's own notices are left out before the guard runs
/// (`forge::notice`), but the comments of a pull request are all screened.
/// `assert_indicative` in the tests keeps to it.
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
    let reviewers = project.provider().reads_answers() && !project.review.reviewers.is_empty();
    let answer = if answer == Answer::OnPage && reviewers {
        "A comment here from one of the project's reviewers is kept as directions for the next agent step; the request itself is answered on the web page."
    } else if choosing || !reviewers {
        ""
    } else {
        " A comment here from one of the project's reviewers also resumes it, and becomes the directions for the agent."
    };
    let backport = ticket
        .backport_to()
        .map(|onto| format!(", its backport to `{onto}`"))
        .unwrap_or_default();
    format!(
        "{}{backport}:\n\n> {reason}\n\n{next}{answer}",
        crate::forge::notice::STOPPED
    )
}

/// Take a label off the ticket's issue, after the ticket's new state is
/// decided. A failure (a bot without triage rights, GitHub down) is logged:
/// failing the job then would act on a ticket that has already moved on,
/// and the label only tells people what Amaru is doing. Not tried when the
/// account is known not to be allowed to label.
pub async fn try_unlabel(svc: &Services, ticket: &Ticket, label: &str) {
    let Some(item) = ticket.forge_item() else {
        return;
    };
    if svc.cannot_label(ticket).await {
        return;
    }
    if let Err(e) = remove_label_on(svc, Some(&item), label).await {
        svc.doubt_label_rights(ticket);
        crate::scheduler::log(&format!(
            "{}: cannot remove the {label} label: {e:#}",
            ticket.reference()
        ));
    }
}

/// Add a label to the ticket's issue and remember it; true when it is on the
/// issue.
///
/// Labelling needs triage access to the repository, which a bot that
/// contributes through a fork often lacks. Known to lack it, it makes no
/// call: the project's access check says so, once (`access::check`). Any
/// other failure is logged and recorded as an event, and the ticket goes on.
pub async fn try_label(svc: &Services, ticket: &mut Ticket, label: &str) -> bool {
    let Some(item) = ticket.forge_item() else {
        return false;
    };
    if svc.cannot_label(ticket).await {
        return false;
    }
    match add_label_on(svc, Some(&item), label).await {
        Ok(false) => false,
        Ok(true) => {
            if !ticket.labels.iter().any(|l| l == label) {
                ticket.labels.push(label.to_owned());
            }
            true
        }
        Err(e) => {
            svc.doubt_label_rights(ticket);
            note_label_skipped(svc, ticket, label, &e);
            false
        }
    }
}

/// Log and record that `label` could not be added.
fn note_label_skipped(svc: &Services, ticket: &Ticket, label: &str, error: &anyhow::Error) {
    let item = ticket.reference();
    // Offline: the blocked label is tried again (`label_cut_short`).
    let offline = crate::process::is_unreachable(error);
    let error = format!("{error:#}");
    crate::scheduler::log(&format!("{item}: cannot add the {label} label: {error}"));
    let payload = json!({ "label": label, "error": error, "offline": offline });
    // Losing this event only loses the note; the ticket goes on.
    crate::scheduler::log_err(
        svc.store.event(ticket.id, "LABEL_SKIPPED", &payload),
        &format!("{item}: cannot record LABEL_SKIPPED"),
    );
}

/// The event of `ticket`, still blocked, that `by` lets go on: with the
/// reviewer's feedback this lets past the guard, if it stopped on one.
pub(crate) fn unblocked_event(ticket: &Ticket, by: &str) -> (&'static str, serde_json::Value) {
    let mut payload = json!({ "by": by });
    if let Some(held) = &ticket.guard_held {
        payload["let_through"] = json!({ "feedback": held.id, "author": held.author });
    }
    ("UNBLOCKED", payload)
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
    // Forget the base a rebase was given up on, too: a conflict round stops
    // on it (`require_rebase_left`), and a stacked ticket waits for its
    // parent to move past it.
    ticket.rebase_given_up_at = None;
    ticket.second_opinion = None;
    // It asks again if there is still something to choose. A block for another
    // reason must not look as if a choice of mode settled it.
    if let Some(d) = ticket.impl_data_mut() {
        d.awaiting_mode = None;
    }
    // Checks run afresh: the person may have fixed what made them fail.
    ticket.checks = None;
    // A human looked at the ticket: the text the guard stopped may pass.
    ticket.guard_held = None;
    if let Some(fingerprint) = ticket.guard_rejected.take()
        && !ticket.guard_allowed.contains(&fingerprint)
    {
        ticket.guard_allowed.push(fingerprint);
    }
    ticket.addressing_feedback.clear();
    ticket.review_quiet.wait = None;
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
pub(crate) mod tests;
