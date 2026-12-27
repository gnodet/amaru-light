//! The workflow a new database starts with: the daemon's own pipeline,
//! drawn as a graph so a project can copy it and change it.

use super::{
    model::{
        AgentStep, Contract, Edge, EdgeOn, Field, Graph, HumanKind, HumanStep, Node, NodeKind,
        Position, SystemAction, SystemStep, TerminalResult, TerminalStep,
    },
    predicate::{Op, Predicate, Test},
};
use serde_json::json;

pub const DEFAULT_ID: &str = "default";
pub const DEFAULT_NAME: &str = "Default";
pub const DEFAULT_DESCRIPTION: &str = "Implement the issue, run the checks, open a pull request and follow its review: the pipeline Amaru runs without a workflow.";

fn node(id: &str, name: &str, kind: NodeKind) -> Node {
    Node {
        id: id.into(),
        name: name.into(),
        description: String::new(),
        position: place(id),
        kind,
    }
}

const fn system(action: SystemAction, max_visits: Option<u32>) -> NodeKind {
    NodeKind::System(SystemStep { action, max_visits })
}

fn edge(from: &str, to: &str, when: Option<Predicate>) -> Edge {
    Edge {
        id: format!("{from}-{to}"),
        from: from.into(),
        to: to.into(),
        on: EdgeOn::Completed,
        when,
        cel: None,
        label: String::new(),
    }
}

fn review_is(value: &str) -> Option<Predicate> {
    Some(Predicate::Test(Test {
        path: "await_review.result".into(),
        op: Op::Eq,
        value: json!(value),
    }))
}

fn implement() -> NodeKind {
    NodeKind::Agent(Box::new(AgentStep {
        contract: Contract {
            objective: "Implement the issue, with tests, so it can be merged.".into(),
            scope: "The change the issue asks for, and the code it needs to touch.".into(),
            criteria: vec![
                "The issue is resolved.".into(),
                "Tests cover the change and pass.".into(),
            ],
            artifacts: vec!["Commits on the ticket's branch.".into()],
            ..Contract::default()
        },
        ..AgentStep::default()
    }))
}

/// The steps after implementing, in order.
const fn pipeline() -> [(&'static str, &'static str, NodeKind); 6] {
    use SystemAction::{AddressReview, AwaitReview, Publish, RunChecks, SelfReview};
    [
        ("run_checks", "Run checks", system(RunChecks, None)),
        ("self_review", "Self review", system(SelfReview, None)),
        ("publish", "Publish", system(Publish, None)),
        ("await_review", "Await review", system(AwaitReview, None)),
        ("review_result", "Review result", NodeKind::Condition),
        (
            "address_review",
            "Address review",
            system(AddressReview, Some(50)),
        ),
    ]
}

/// Where the designer draws each step: the plan and the pipeline left to
/// right, the review's outcomes stacked after its condition.
fn place(id: &str) -> Position {
    let (x, y) = match id {
        "plan" => (0.0, 0.0),
        "implement" => (300.0, 0.0),
        "run_checks" => (600.0, 0.0),
        "self_review" => (900.0, 0.0),
        "publish" => (1200.0, 0.0),
        "await_review" => (1500.0, 0.0),
        "review_result" => (1800.0, 0.0),
        "merged" => (2100.0, -130.0),
        "closed" => (2100.0, 0.0),
        _ => (2100.0, 130.0),
    };
    Position { x, y }
}

fn nodes() -> Vec<Node> {
    let end = |result| NodeKind::Terminal(TerminalStep { result });
    let mut nodes = vec![
        node("plan", "Plan", system(SystemAction::Plan, None)),
        node("implement", "Implement", implement()),
    ];
    for (id, name, kind) in pipeline() {
        nodes.push(node(id, name, kind));
    }
    nodes.push(node("merged", "Merged", end(TerminalResult::Success)));
    nodes.push(node("closed", "Closed", end(TerminalResult::Cancelled)));
    nodes
}

/// The built-in Default workflow.
pub fn default_graph() -> Graph {
    Graph {
        start: "plan".into(),
        nodes: nodes(),
        edges: edges(),
    }
}

fn edges() -> Vec<Edge> {
    let line = [
        ("plan", "implement"),
        ("implement", "run_checks"),
        ("run_checks", "self_review"),
        ("self_review", "publish"),
        ("publish", "await_review"),
        ("await_review", "review_result"),
    ];
    let mut edges: Vec<Edge> = line.iter().map(|(a, b)| edge(a, b, None)).collect();
    edges.extend([
        edge("review_result", "address_review", review_is("changes")),
        edge("review_result", "closed", review_is("closed")),
        edge("review_result", "merged", None),
        edge("address_review", "run_checks", None),
    ]);
    edges
}

/// The built-in Default workflow as it was before the plan step (#29), frozen
/// so the migration can tell an unedited Default from one a project changed.
/// Never edit this: it must match exactly what older databases stored.
pub fn default_graph_v1() -> Graph {
    Graph {
        start: "implement".into(),
        nodes: v1_nodes(),
        edges: v1_edges(),
    }
}

#[allow(clippy::too_many_lines)] // A frozen literal snapshot; it must not change.
fn v1_nodes() -> Vec<Node> {
    use SystemAction::{AddressReview, AwaitReview, Publish, RunChecks, SelfReview};
    let at = |id: &str, name: &str, kind: NodeKind, x: f64, y: f64| Node {
        id: id.into(),
        name: name.into(),
        description: String::new(),
        position: Position { x, y },
        kind,
    };
    let end = |result| NodeKind::Terminal(TerminalStep { result });
    vec![
        at("implement", "Implement", implement(), 0.0, 0.0),
        at(
            "run_checks",
            "Run checks",
            system(RunChecks, None),
            300.0,
            0.0,
        ),
        at(
            "self_review",
            "Self review",
            system(SelfReview, None),
            600.0,
            0.0,
        ),
        at("publish", "Publish", system(Publish, None), 900.0, 0.0),
        at(
            "await_review",
            "Await review",
            system(AwaitReview, None),
            1200.0,
            0.0,
        ),
        at(
            "review_result",
            "Review result",
            NodeKind::Condition,
            1500.0,
            0.0,
        ),
        at(
            "address_review",
            "Address review",
            system(AddressReview, Some(50)),
            1800.0,
            130.0,
        ),
        at(
            "merged",
            "Merged",
            end(TerminalResult::Success),
            1800.0,
            -130.0,
        ),
        at(
            "closed",
            "Closed",
            end(TerminalResult::Cancelled),
            1800.0,
            0.0,
        ),
    ]
}

fn v1_edges() -> Vec<Edge> {
    let line = [
        ("implement", "run_checks"),
        ("run_checks", "self_review"),
        ("self_review", "publish"),
        ("publish", "await_review"),
        ("await_review", "review_result"),
    ];
    let mut edges: Vec<Edge> = line.iter().map(|(a, b)| edge(a, b, None)).collect();
    edges.extend([
        edge("review_result", "address_review", review_is("changes")),
        edge("review_result", "closed", review_is("closed")),
        edge("review_result", "merged", None),
        edge("address_review", "run_checks", None),
    ]);
    edges
}

pub const ADOPT_ID: &str = "adopt";
pub const ADOPT_NAME: &str = "Adopt";
pub const ADOPT_DESCRIPTION: &str = "Take ownership of an existing pull request and shepherd it through checks and review to merge.";

/// Where the designer draws each step of the adopt workflow.
fn adopt_place(id: &str) -> Position {
    let (x, y) = match id {
        "run_checks" => (0.0, 0.0),
        "publish" => (300.0, 0.0),
        "await_review" => (600.0, 0.0),
        "review_result" => (900.0, 0.0),
        "merged" => (1200.0, -130.0),
        "closed" => (1200.0, 0.0),
        _ => (1200.0, 130.0),
    };
    Position { x, y }
}

fn adopt_node(id: &str, name: &str, kind: NodeKind) -> Node {
    Node {
        id: id.into(),
        name: name.into(),
        description: String::new(),
        position: adopt_place(id),
        kind,
    }
}

/// The built-in Adopt workflow: checks, publish, review loop — no implement step.
pub fn adopt_graph() -> Graph {
    use SystemAction::{AddressReview, AwaitReview, Publish, RunChecks};

    let end = |result| NodeKind::Terminal(TerminalStep { result });
    let nodes = vec![
        adopt_node("run_checks", "Run checks", system(RunChecks, None)),
        adopt_node("publish", "Publish", system(Publish, None)),
        adopt_node("await_review", "Await review", system(AwaitReview, None)),
        adopt_node("review_result", "Review result", NodeKind::Condition),
        adopt_node(
            "address_review",
            "Address review",
            system(AddressReview, Some(50)),
        ),
        adopt_node("merged", "Merged", end(TerminalResult::Success)),
        adopt_node("closed", "Closed", end(TerminalResult::Cancelled)),
    ];

    let edges = vec![
        edge("run_checks", "publish", None),
        edge("publish", "await_review", None),
        edge("await_review", "review_result", None),
        edge("review_result", "address_review", review_is("changes")),
        edge("review_result", "closed", review_is("closed")),
        edge("review_result", "merged", None),
        edge("address_review", "run_checks", None),
    ];

    Graph {
        start: "run_checks".into(),
        nodes,
        edges,
    }
}

pub const CONTRIBUTOR_ID: &str = "contributor";
pub const CONTRIBUTOR_NAME: &str = "Contributor";
pub const CONTRIBUTOR_DESCRIPTION: &str = "Work on the issue in a pull request inside the project's fork, follow its review there, and open the upstream pull request once you press Promote and approve the drafts.";

/// The placeholder the Prepare upstream step's objective holds: the job
/// fills it with the `promote` prompt, the fork pull request's conversation
/// included (`Job::promotion_brief`).
pub const PROMOTION_PLACEHOLDER: &str = "{{promotion}}";

/// Where the designer draws each step of the Contributor workflow: the
/// Default pipeline, with the promotion below the review.
fn contributor_place(id: &str) -> Position {
    let (x, y) = match id {
        "prepare_upstream" => (1500.0, 300.0),
        "approve_promotion" => (1200.0, 300.0),
        "promote" => (900.0, 300.0),
        other => return place(other),
    };
    Position { x, y }
}

fn output(name: &str, description: &str, required: bool) -> Field {
    Field {
        name: name.into(),
        description: description.into(),
        required,
        ..Field::default()
    }
}

/// The agent step that drafts the upstream texts.
fn prepare_upstream() -> NodeKind {
    NodeKind::Agent(Box::new(AgentStep {
        contract: Contract {
            objective: PROMOTION_PLACEHOLDER.into(),
            scope: "The texts of the upstream pull request (and issue); not the code.".into(),
            criteria: vec!["`pr_body` describes the change for the upstream reviewers.".into()],
            ..Contract::default()
        },
        outputs: vec![
            output(
                "upstream_title",
                "the upstream issue's title, for a fork issue only",
                false,
            ),
            output(
                "upstream_body",
                "the upstream issue's body, for a fork issue only",
                false,
            ),
            output(
                "pr_body",
                "the upstream pull request's description, in Markdown",
                true,
            ),
        ],
        max_visits: Some(20),
        ..AgentStep::default()
    }))
}

/// The person's approval of the drafts, before anything is public.
fn approve_promotion() -> NodeKind {
    NodeKind::Human(HumanStep {
        ask: HumanKind::Approval,
        // Indicative, not imperative: this prompt is quoted in the comment the
        // blocked ticket posts on the issue, and the guard screens that issue's
        // comments on the next turn (`lifecycle::screen`). An instruction
        // addressed to the reader scores as a prompt injection there.
        prompt: "The upstream pull request description is below. Approving it opens the \
                 pull request upstream, in public; rejecting it with a comment sends the \
                 work back to the fork with those reasons."
            .into(),
        fields: Vec::new(),
        show: ["pr_body", "upstream_title", "upstream_body"]
            .iter()
            .map(|o| format!("prepare_upstream.{o}"))
            .collect(),
    })
}

fn contributor_nodes() -> Vec<Node> {
    let mut nodes = nodes();
    nodes.extend([
        node("prepare_upstream", "Prepare upstream", prepare_upstream()),
        node(
            "approve_promotion",
            "Approve promotion",
            approve_promotion(),
        ),
        node("promote", "Promote", system(SystemAction::Promote, None)),
    ]);
    for n in &mut nodes {
        n.position = contributor_place(&n.id);
    }
    nodes
}

/// The built-in Contributor workflow: the Default pipeline inside the fork,
/// and from its review a promotion upstream. One review loop serves both:
/// `Ticket::pr_repo` says which pull request it watches.
pub fn contributor_graph() -> Graph {
    let mut edges = edges();
    edges.extend([
        edge("review_result", "prepare_upstream", review_is("promote")),
        edge("prepare_upstream", "approve_promotion", None),
        edge("approve_promotion", "promote", None),
        Edge {
            on: EdgeOn::Failed,
            ..edge("approve_promotion", "address_review", None)
        },
        edge("promote", "await_review", None),
    ]);
    Graph {
        start: "plan".into(),
        nodes: contributor_nodes(),
        edges,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::validate::validate;

    #[test]
    fn the_default_workflow_is_valid() {
        assert_eq!(validate(&default_graph(), &|_| true), vec![]);
    }

    #[test]
    fn the_contributor_workflow_is_valid() {
        let graph = contributor_graph();
        assert_eq!(validate(&graph, &|_| true), vec![]);
        assert!(graph.promotes() && !default_graph().promotes());
    }

    #[test]
    fn only_the_contributor_workflow_branches_on_promote() {
        let promote = json!("promote");
        let graph = contributor_graph();
        assert!(graph.branches_on("await_review", "result", &promote));
        assert!(graph.branches_on("await_review", "result", &json!("changes")));
        assert!(!graph.branches_on("await_review", "result", &json!("other")));
        assert!(!default_graph().branches_on("await_review", "result", &promote));
        // A Promote step alone is not enough: the review result must lead to it.
        let mut cut = contributor_graph();
        cut.edges.retain(|e| e.to != "prepare_upstream");
        assert!(cut.promotes());
        assert!(!cut.branches_on("await_review", "result", &promote));
    }

    #[test]
    fn the_adopt_workflow_is_valid() {
        assert_eq!(validate(&adopt_graph(), &|_| true), vec![]);
    }
}
