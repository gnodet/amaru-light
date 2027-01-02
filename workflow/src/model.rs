//! The shape of a workflow: nodes, the edges between them and what each
//! node asks of the engine.
//!
//! A graph is data. It is stored as JSON in a workflow version, edited in
//! the web designer and walked by the lifecycle engine, which alone decides
//! which node runs next.

use super::predicate::Predicate;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A workflow definition at one version.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Graph {
    /// The node a run starts at.
    pub start: String,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

impl Graph {
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// The edges that leave a node, in the order they were drawn.
    pub fn outgoing<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Edge> + 'a {
        self.edges.iter().filter(move |e| e.from == id)
    }

    /// Whether a run of the graph can promote fork-first work upstream.
    pub fn promotes(&self) -> bool {
        self.nodes
            .iter()
            .any(|n| matches!(&n.kind, NodeKind::System(s) if s.action == SystemAction::Promote))
    }

    /// The edges that enter a node.
    pub fn incoming<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Edge> + 'a {
        self.edges.iter().filter(move |e| e.to == id)
    }
}

/// What a workflow runs on, as a project's rows tell it apart.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Item {
    /// An issue to work on, whatever tracker holds it.
    Issue,
    /// A pull request to review. One that Amaru adopts is not assigned: it
    /// runs the built-in Adopt workflow.
    PullRequest,
    /// A merged pull request to put on another branch.
    Backport,
    /// A failed build of the base branch. Its rows go by the name of the CI
    /// workflow instead of a label.
    BrokenBuild,
}

impl Item {
    /// What a workflow runs on.
    pub fn run_by(graph: &Graph) -> Self {
        if graph.runs_on_builds() {
            Self::BrokenBuild
        } else if graph.only_reviews() {
            Self::PullRequest
        } else if graph.backports() {
            Self::Backport
        } else {
            Self::Issue
        }
    }

    /// Why a workflow that runs on something else cannot run on this.
    pub const fn unsuited(self) -> &'static str {
        match self {
            Self::Issue => "is for pull requests or broken builds, and does not run on an issue",
            Self::BrokenBuild => "does not retry or report a build, and cannot run on a broken one",
            Self::PullRequest => "does not only review, and cannot run on a pull request to review",
            Self::Backport => "has no cherry-pick step, and cannot run on a backport",
        }
    }
}

/// Where the designer draws a node; the engine ignores it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Position {
    pub x: f64,
    pub y: f64,
}

/// One node of a workflow. Unknown fields are refused by the kind's own
/// struct: serde cannot deny them on a struct with a flattened field.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Node {
    /// Unique within the graph; conditions name a node's outputs by it.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub position: Position,
    #[serde(flatten)]
    pub kind: NodeKind,
}

/// What a node does.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeKind {
    /// An agent owns a piece of work and reports a structured outcome.
    Agent(Box<AgentStep>),
    /// A person approves or answers; the run waits for them.
    Human(HumanStep),
    /// Something the daemon does itself: checks, the pull request, reviews.
    System(SystemStep),
    /// Runs an installed plugin, a WebAssembly module.
    Plugin(Box<PluginStep>),
    /// Takes the first outgoing edge whose condition holds.
    Condition,
    /// Starts every outgoing branch.
    Fork,
    /// Waits for the branches of a fork.
    Join(JoinStep),
    /// Ends the run.
    Terminal(TerminalStep),
}

impl Graph {
    /// Whether all the work of the workflow is analyzing the issue: it changes
    /// no code, so its tickets are analysis tickets.
    pub fn only_analyzes(&self) -> bool {
        self.does_only(SystemAction::Analyze, &[SystemAction::Analyze])
    }

    /// Whether all the work of the workflow is reviewing a pull request: it
    /// leaves the branch as its author made it. Only such a workflow runs on the
    /// tickets that review, and only on them.
    pub fn only_reviews(&self) -> bool {
        self.does_only(SystemAction::Review, REVIEW_ACTIONS)
    }

    /// Whether the workflow puts a merged pull request on another branch. Only
    /// such a workflow runs on the tickets that backport, and only on them.
    pub fn backports(&self) -> bool {
        let picks = |n: &Node| n.kind.action() == Some(SystemAction::CherryPick);
        self.nodes.iter().any(picks)
    }

    /// Whether the workflow waits for a person's next message, as the built-in
    /// Discuss workflow does. Only such a workflow runs on discussions, and
    /// only on them: nothing delivers a message to the step on other tickets.
    pub fn discusses(&self) -> bool {
        let waits = |n: &Node| n.kind.action() == Some(SystemAction::AwaitGuidance);
        self.nodes.iter().any(waits)
    }

    /// Whether the workflow retries or reports a failed build. Only such a
    /// workflow runs on the tickets about one, and only on them.
    pub fn runs_on_builds(&self) -> bool {
        let does = |n: &Node| n.kind.action().is_some_and(SystemAction::is_for_builds);
        self.nodes.iter().any(does)
    }

    /// Whether a step does `work`, and no step does anything but `allowed`.
    fn does_only(&self, work: SystemAction, allowed: &[SystemAction]) -> bool {
        let does = |n: &Node| n.kind.action() == Some(work);
        self.nodes.iter().any(does) && self.nodes.iter().all(|n| n.kind.keeps_to(allowed))
    }
}

/// What a workflow that reviews pull requests may do.
pub(super) const REVIEW_ACTIONS: &[SystemAction] = &[
    SystemAction::Review,
    SystemAction::PostReview,
    SystemAction::AwaitReview,
];

/// What a workflow that backports pull requests may do, besides its agent steps:
/// the others work on an issue.
pub(super) const BACKPORT_ACTIONS: &[SystemAction] = &[
    SystemAction::CherryPick,
    SystemAction::RunChecks,
    SystemAction::SelfReview,
    SystemAction::Publish,
    SystemAction::AwaitReview,
    SystemAction::AddressReview,
];

impl NodeKind {
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Agent(_) => "agent",
            Self::Human(_) => "human",
            Self::System(_) => "system",
            Self::Plugin(_) => "plugin",
            Self::Condition => "condition",
            Self::Fork => "fork",
            Self::Join(_) => "join",
            Self::Terminal(_) => "terminal",
        }
    }

    /// What a system step does; none for any other step.
    pub const fn action(&self) -> Option<SystemAction> {
        match self {
            Self::System(s) => Some(s.action),
            _ => None,
        }
    }

    /// Whether the step's work, if it has any, is one of `allowed`.
    pub(super) fn keeps_to(&self, allowed: &[SystemAction]) -> bool {
        match self {
            Self::Agent(_) => false,
            Self::System(s) => allowed.contains(&s.action),
            _ => true,
        }
    }

    /// The agent the step names; none when it leaves the choice to the ticket or
    /// the project, or has no agent.
    pub fn named_agent(&self) -> Option<&str> {
        let agent = match self {
            Self::Agent(a) => &a.agent,
            Self::System(s) => &s.agent,
            _ => return None,
        };
        Some(agent.as_str()).filter(|a| !a.is_empty())
    }

    /// An agent does the step's work and reports on it.
    pub const fn is_agent_turn(&self) -> bool {
        match self {
            Self::Agent(_) => true,
            Self::System(s) => matches!(s.action, SystemAction::Implement | SystemAction::Analyze),
            _ => false,
        }
    }

    /// Whether a later step's texts may name what the step reports.
    pub const fn has_outputs(&self) -> bool {
        matches!(self, Self::Agent(_) | Self::System(_) | Self::Plugin(_))
    }

    /// Nodes the engine settles at once, without a worker or a person.
    pub const fn is_instant(&self) -> bool {
        matches!(
            self,
            Self::Condition | Self::Fork | Self::Join(_) | Self::Terminal(_)
        )
    }

    /// How many times a run may enter the node; `None` is unlimited.
    pub const fn max_visits(&self) -> Option<u32> {
        match self {
            Self::Agent(a) => a.max_visits,
            Self::System(s) => s.max_visits,
            Self::Plugin(p) => p.max_visits,
            _ => None,
        }
    }
}

/// Which session of the agent CLI a step runs in.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    /// The ticket's session, resumed: the agent remembers earlier steps.
    #[default]
    Continue,
    /// A new session that sees only what the contract gives it.
    Fresh,
}

/// The boundaries of an agent's work: what to achieve, not how.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Contract {
    pub objective: String,
    pub scope: String,
    pub context: String,
    pub constraints: Vec<String>,
    pub artifacts: Vec<String>,
    /// When the work counts as complete.
    pub criteria: Vec<String>,
    /// When the agent should stop and report instead of going on.
    pub stop: Vec<String>,
    /// When the agent should hand the work to another step.
    pub handover: Vec<String>,
}

/// The kind of value a step output holds.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    #[default]
    Text,
    Number,
    Boolean,
    /// One of `options`.
    Choice,
}

/// A value an agent must report, or a person must fill in.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Field {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: FieldType,
    pub description: String,
    pub required: bool,
    pub options: Vec<String>,
}

/// A step an agent works on.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentStep {
    /// A runtime name or `profile:<id>`; empty runs the ticket's agent.
    pub agent: String,
    pub contract: Contract,
    pub outputs: Vec<Field>,
    pub session: SessionMode,
    /// Attempts before the step fails; at least one.
    pub max_attempts: u32,
    /// Minutes one attempt may take; `None` keeps the project's limit.
    pub timeout_minutes: Option<u32>,
    pub max_visits: Option<u32>,
}

impl Default for AgentStep {
    fn default() -> Self {
        Self {
            agent: String::new(),
            contract: Contract::default(),
            outputs: Vec::new(),
            session: SessionMode::default(),
            max_attempts: 1,
            timeout_minutes: None,
            max_visits: None,
        }
    }
}

/// A step a plugin does. It names one version of the plugin and the digest of
/// its file, so that a published workflow keeps running the same code.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PluginStep {
    /// The id of the plugin.
    pub plugin: String,
    pub version: String,
    /// `sha256:<hex>` of the plugin's file.
    pub digest: String,
    /// The plugin's settings by name, as text. A `{{step.output}}` or
    /// `{{ticket.title}}` in one is filled in when the step runs.
    pub config: BTreeMap<String, String>,
    /// What the plugin reports, as that version declares it.
    pub outputs: Vec<Field>,
    /// Seconds one run may take.
    pub timeout_seconds: u32,
    pub max_visits: Option<u32>,
}

impl PluginStep {
    /// The longest a plugin may run.
    pub const MAX_SECONDS: u32 = 600;
}

impl Default for PluginStep {
    fn default() -> Self {
        Self {
            plugin: String::new(),
            version: String::new(),
            digest: String::new(),
            config: BTreeMap::new(),
            outputs: Vec::new(),
            timeout_seconds: 60,
            max_visits: None,
        }
    }
}

/// What a person is asked for.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HumanKind {
    /// Approve or reject; rejecting takes the `failed` edge.
    #[default]
    Approval,
    /// Fill in a form.
    Input,
}

/// A step a person completes.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct HumanStep {
    #[serde(rename = "request")]
    pub ask: HumanKind,
    /// What the person is asked, shown on the page and the issue.
    pub prompt: String,
    pub fields: Vec<Field>,
    /// Outputs of earlier steps to show the person, read-only, as
    /// `node.output` paths: the request carries them under `shown`.
    pub show: Vec<String>,
}

/// The daemon's own work.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SystemAction {
    /// Triage the effort and, when it is wanted, write a plan before the
    /// implementation (#29). Outputs `level`, `plan_needed` and `plan`.
    Plan,
    /// Have the ticket's agent implement the issue (or write its tests, for a
    /// tests repository), with the built-in prompts.
    Implement,
    /// Run the project's checks; the agent of the last agent step fixes
    /// failures. Outputs `passed`.
    RunChecks,
    /// A second look at the change, as `review.self` is set.
    SelfReview,
    /// Push the branch and open or update the pull request.
    Publish,
    /// Wait for review feedback, a merge or a close. Outputs `result`:
    /// `changes`, `merged`, `closed`, or `promote` when a person pressed
    /// Promote on a fork-first ticket.
    AwaitReview,
    /// Answer the review feedback in the ticket's session.
    AddressReview,
    /// Post the agent's analysis on the issue.
    PostAnalysis,
    /// Have the ticket's agent analyze the issue without changing code, and
    /// post what it wrote on the issue, as an analysis ticket does.
    Analyze,
    /// Have the agent the step names, else each reviewer of the project
    /// (`pr_review.agents`), review the pull request of a review ticket.
    Review,
    /// Post what the reviewers wrote as one review on the pull request.
    /// Outputs `verdict`, `round` and `more`: whether a new push gets another
    /// round.
    PostReview,
    /// Put the change of the merged pull request that the ticket backports on its
    /// branch. Outputs `result`: `clean`, `nothing` when the branch has the change
    /// already, or `conflicts` with the branch as it was; and then the `command`
    /// that picks the change and the files in `conflicts`.
    CherryPick,
    /// Run the failed jobs of a failed build once more and wait for them.
    /// Outputs `passed`: whether the build, or a newer one of its CI workflow,
    /// passed.
    RetryBuild,
    /// Open an issue about a failed build, with the step's `labels`, and say
    /// why the step before could not fix it. Outputs `issue`.
    ReportBuild,
    /// Wait for the user's next message, as a discussion does between turns.
    /// Only discussions run a workflow with this step (`Graph::discusses`).
    /// The run rests until `/api/tickets/{id}/guide` delivers one, then takes
    /// the edge back to the agent step. Outputs `result`: `message` or
    /// `closed`.
    AwaitGuidance,
    /// Open the upstream pull request for work done on the fork, after the
    /// user approved it. Outputs `pull_request`.
    Promote,
}

impl SystemAction {
    /// What the action reports, for conditions.
    pub const fn outputs(self) -> &'static [&'static str] {
        match self {
            Self::Plan => &["level", "plan_needed", "plan"],
            Self::RunChecks | Self::RetryBuild => &["passed"],
            Self::AwaitReview | Self::AwaitGuidance => &["result"],
            Self::PostReview => &["verdict", "round", "more"],
            Self::CherryPick => &["result", "command", "conflicts"],
            Self::ReportBuild => &["issue"],
            Self::Promote => &["pull_request"],
            _ => &[],
        }
    }

    /// Actions that only a ticket about a failed build has something for.
    pub const fn is_for_builds(self) -> bool {
        matches!(self, Self::RetryBuild | Self::ReportBuild)
    }

    /// Actions that touch the pull request or the build, or start the branch:
    /// never on a parallel branch of the workflow.
    pub const fn is_exclusive(self) -> bool {
        matches!(
            self,
            Self::Publish
                | Self::AwaitReview
                | Self::AddressReview
                | Self::Review
                | Self::PostReview
                | Self::CherryPick
                | Self::RetryBuild
                | Self::ReportBuild
                | Self::Promote
        )
    }
}

/// A step the daemon runs.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SystemStep {
    pub action: SystemAction,
    #[serde(default)]
    pub max_visits: Option<u32>,
    /// What an implement step adds to the built-in prompt. Left out when it
    /// says nothing, so that builds without the field still read the graph.
    #[serde(default, skip_serializing_if = "says_nothing")]
    pub contract: Option<Box<ImplementContract>>,
    /// Who reviews in a review step: a runtime or a profile. Empty: the
    /// project's reviewers. Left out then, as `contract` is.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent: String,
    /// The labels that a report build step puts on its issue. Left out when
    /// there are none, as `contract` is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
}

/// The project's own boundaries for an implement step. The objective is the
/// issue, so there is none here.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ImplementContract {
    pub scope: String,
    pub constraints: Vec<String>,
    /// When the work counts as complete.
    pub criteria: Vec<String>,
}

/// Whether there is no contract, or only blank fields.
pub(super) fn says_nothing(contract: &Option<Box<ImplementContract>>) -> bool {
    contract.as_ref().is_none_or(|c| {
        let mut texts = c.constraints.iter().chain(&c.criteria);
        c.scope.trim().is_empty() && texts.all(|t| t.trim().is_empty())
    })
}

/// How many branches a join waits for.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JoinPolicy {
    #[default]
    All,
    /// The first branch to arrive wins; the others are cancelled.
    Any,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct JoinStep {
    pub policy: JoinPolicy,
}

/// How a run ends.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TerminalResult {
    #[default]
    Success,
    Failure,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct TerminalStep {
    pub result: TerminalResult,
}

/// Which outcome of its source an edge follows.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum EdgeOn {
    #[default]
    Completed,
    Failed,
    Blocked,
    NeedsInput,
    /// The agent hands the work to the edge's target, an agent step.
    Handover,
}

/// A transition between two nodes.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Edge {
    pub id: String,
    pub from: String,
    pub to: String,
    pub on: EdgeOn,
    /// On the edges of a condition node: when the edge is taken. The one
    /// edge without `when` or `cel` is the default.
    pub when: Option<Predicate>,
    /// A CEL expression, alternative to `when`. At most one of `when` and
    /// `cel` may be set; validation rejects an edge that has both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cel: Option<String>,
    pub label: String,
}
