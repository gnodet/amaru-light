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
pub const DEFAULT_DESCRIPTION: &str = "Implement the issue, run the checks, open a pull request and follow its review: what Amaru runs for an issue that no label maps to another workflow.";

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
    NodeKind::System(SystemStep {
        action,
        max_visits,
        contract: None,
    })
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

/// The steps up to the end of the review, in order.
const fn pipeline() -> [(&'static str, &'static str, NodeKind); 7] {
    use SystemAction::{AddressReview, AwaitReview, Implement, Publish, RunChecks, SelfReview};
    [
        ("implement", "Implement", system(Implement, None)),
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
    let mut nodes = vec![node("plan", "Plan", system(SystemAction::Plan, None))];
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

/// Not a slug, so that no workflow a person already named "Analysis" has it.
pub const ANALYSIS_ID: &str = "builtin_analysis";
pub const ANALYSIS_NAME: &str = "Analysis";
pub const ANALYSIS_DESCRIPTION: &str =
    "Analyze the issue and post the analysis on it. No code changes and no pull request.";

/// The built-in Analysis workflow: one agent turn whose analysis is posted on
/// the issue, as for an issue claimed for analysis.
pub fn analysis_graph() -> Graph {
    let done = NodeKind::Terminal(TerminalStep {
        result: TerminalResult::Success,
    });
    let mut analyze = node("analyze", "Analyze", system(SystemAction::Analyze, None));
    let mut done = node("done", "Done", done);
    analyze.position = Position { x: 0.0, y: 0.0 };
    done.position = Position { x: 300.0, y: 0.0 };
    Graph {
        start: "analyze".into(),
        nodes: vec![analyze, done],
        edges: vec![edge("analyze", "done", None)],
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
        prompt: "Approve the upstream pull request description below: approving opens the \
                 pull request upstream, in public. Reject it with a comment to send the work \
                 back to the fork with your reasons."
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

    /// The builds that know the implement step but not its contract can read
    /// it, and nobody gets a new version of it.
    #[test]
    fn the_default_implement_step_is_stored_without_a_contract() {
        let graph = serde_json::to_value(default_graph()).unwrap();
        // The plan step (#29) comes first, so find implement by its action.
        let step = graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["action"] == "implement")
            .unwrap();
        assert!(step.get("contract").is_none(), "{step}");
    }

    #[test]
    fn the_analysis_workflow_is_valid() {
        assert_eq!(validate(&analysis_graph(), &|_| true), vec![]);
        assert!(analysis_graph().only_analyzes());
        assert!(!default_graph().only_analyzes());
        assert!(!adopt_graph().only_analyzes());
    }

    #[test]
    fn the_contributor_workflow_is_valid() {
        let graph = contributor_graph();
        assert_eq!(validate(&graph, &|_| true), vec![]);
        assert!(graph.promotes() && !default_graph().promotes());
    }

    /// Whether the review result `value` has a branch of its own in `graph`.
    fn reviewed(graph: &Graph, value: &str) -> bool {
        crate::workflow::plan::branches_on(graph, "await_review", "result", &json!(value))
    }

    #[test]
    fn only_the_contributor_workflow_branches_on_promote() {
        let graph = contributor_graph();
        assert!(reviewed(&graph, "promote") && reviewed(&graph, "changes"));
        assert!(!reviewed(&graph, "other"));
        assert!(!reviewed(&default_graph(), "promote"));
    }

    #[test]
    fn a_promote_step_needs_a_branch_for_promote_by_predicate_or_cel() {
        let mut cut = contributor_graph();
        let to_drafts = cut.edges.iter().position(|e| e.to == "prepare_upstream");
        let mut edge = cut.edges.remove(to_drafts.unwrap());
        assert!(
            cut.promotes() && !reviewed(&cut, "promote"),
            "a Promote step alone"
        );
        edge.when = None;
        edge.cel = Some("await_review.result == \"promote\"".into());
        cut.edges.push(edge);
        assert!(
            reviewed(&cut, "promote") && !reviewed(&cut, "other"),
            "a CEL branch"
        );
    }

    #[test]
    fn the_adopt_workflow_is_valid() {
        assert_eq!(validate(&adopt_graph(), &|_| true), vec![]);
    }
}
