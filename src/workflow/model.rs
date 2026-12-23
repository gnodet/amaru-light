//! The shape of a workflow: nodes, the edges between them and what each
//! node asks of the engine.
//!
//! A graph is data. It is stored as JSON in a workflow version, edited in
//! the web designer and walked by the lifecycle engine, which alone decides
//! which node runs next.

use super::predicate::Predicate;
use serde::{Deserialize, Serialize};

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

    /// Whether some condition edge is taken when `node` reports `field` as
    /// `value`, and only then: a branch for that value, not a default or a
    /// test any value passes.
    pub fn branches_on(&self, node: &str, field: &str, value: &serde_json::Value) -> bool {
        let with = |v: serde_json::Value| {
            move |n: &str, f: &str| (n == node && f == field).then(|| v.clone())
        };
        let (this, other) = (with(value.clone()), with(serde_json::json!({})));
        self.edges
            .iter()
            .filter_map(|e| e.when.as_ref())
            .any(|p| p.holds(&this) && !p.holds(&other))
    }

    /// The edges that enter a node.
    pub fn incoming<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Edge> + 'a {
        self.edges.iter().filter(move |e| e.to == id)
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
    /// Takes the first outgoing edge whose condition holds.
    Condition,
    /// Starts every outgoing branch.
    Fork,
    /// Waits for the branches of a fork.
    Join(JoinStep),
    /// Ends the run.
    Terminal(TerminalStep),
}

impl NodeKind {
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Agent(_) => "agent",
            Self::Human(_) => "human",
            Self::System(_) => "system",
            Self::Condition => "condition",
            Self::Fork => "fork",
            Self::Join(_) => "join",
            Self::Terminal(_) => "terminal",
        }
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

/// The daemon's own work, as the built-in pipeline does it.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SystemAction {
    /// Triage the effort and, when it is wanted, write a plan before the
    /// implementation (#29). Outputs `level`, `plan_needed` and `plan`.
    Plan,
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
    /// Open the upstream pull request for work done on the fork, after the
    /// user approved it. Outputs `pull_request`.
    Promote,
}

impl SystemAction {
    /// What the action reports, for conditions.
    pub const fn outputs(self) -> &'static [&'static str] {
        match self {
            Self::Plan => &["level", "plan_needed", "plan"],
            Self::RunChecks => &["passed"],
            Self::AwaitReview => &["result"],
            Self::Promote => &["pull_request"],
            _ => &[],
        }
    }

    /// Actions that touch the pull request: never on a parallel branch.
    pub const fn is_exclusive(self) -> bool {
        matches!(
            self,
            Self::Publish | Self::AwaitReview | Self::AddressReview | Self::Promote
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
