//! The workflow a new database starts with: the daemon's own pipeline,
//! drawn as a graph so a project can copy it and change it.

use super::{
    model::{
        AgentStep, Contract, Edge, EdgeOn, Graph, Node, NodeKind, Position, SessionMode,
        SystemAction, SystemStep, TerminalResult, TerminalStep,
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

/// Not a slug, so that no workflow a person already named "Discuss" has it.
pub const DISCUSS_ID: &str = "builtin_discuss";
pub const DISCUSS_NAME: &str = "Discuss";
pub const DISCUSS_DESCRIPTION: &str = "Chat with the agent about a project topic: it replies, waits for the next message, and replies again, until the discussion is closed. No branch, no pull request.";

/// Where the designer draws each step of the discuss workflow.
fn discuss_place(id: &str) -> Position {
    let (x, y) = match id {
        "respond" => (0.0, 0.0),
        "await_guidance" => (300.0, 0.0),
        "guidance_result" => (600.0, 0.0),
        _ => (900.0, 0.0),
    };
    Position { x, y }
}

fn discuss_node(id: &str, name: &str, kind: NodeKind) -> Node {
    Node {
        id: id.into(),
        name: name.into(),
        description: String::new(),
        position: discuss_place(id),
        kind,
    }
}

/// The agent step of a discussion: each turn resumes the ticket's own agent
/// session, so the agent keeps the whole conversation — its earlier replies and
/// the user's earlier messages — through the CLI's own transcript, not just the
/// terse per-step summaries a fresh session would get. A workflow agent step
/// runs through `step_turn`, which never renders the implementation role
/// (`turn::with_role`), so resuming the session does not pull that role in. Its contract
/// carries the conversational role, so no separate prompt template is rendered.
fn respond() -> NodeKind {
    NodeKind::Agent(Box::new(AgentStep {
        contract: Contract {
            objective: "Help the user think a topic through: read the code as needed and reply to \
                their latest message, building on the conversation so far. Do not change code, \
                open branches or pull requests."
                .into(),
            scope: "A conversation about the project; read-only access to the code.".into(),
            criteria: vec!["The user's latest message is answered.".into()],
            ..Contract::default()
        },
        session: SessionMode::Continue,
        ..AgentStep::default()
    }))
}

/// The built-in Discuss workflow: reply, wait for the next message, reply
/// again — a loop that ends when the user closes the discussion.
pub fn discuss_graph() -> Graph {
    let end = NodeKind::Terminal(TerminalStep {
        result: TerminalResult::Success,
    });
    let nodes = vec![
        discuss_node("respond", "Respond", respond()),
        // A high visit cap keeps the loop legal without limiting real chats.
        discuss_node(
            "await_guidance",
            "Await guidance",
            system(SystemAction::AwaitGuidance, Some(1000)),
        ),
        discuss_node("guidance_result", "Guidance result", NodeKind::Condition),
        discuss_node("closed", "Closed", end),
    ];
    // Reserved edge: today a discussion ends through Resolve, which ends the
    // run directly (`actions::resolve_discussion`), so `await_guidance.result`
    // is never set to "closed" and this branch is not taken. It is kept so the
    // graph can also close itself from within the loop if a future step sets
    // that result; the Terminal keeps the graph valid meanwhile.
    let closed_when = Some(Predicate::Test(Test {
        path: "await_guidance.result".into(),
        op: Op::Eq,
        value: json!("closed"),
    }));
    let edges = vec![
        edge("respond", "await_guidance", None),
        edge("await_guidance", "guidance_result", None),
        edge("guidance_result", "closed", closed_when),
        edge("guidance_result", "respond", None),
    ];
    Graph {
        start: "respond".into(),
        nodes,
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
    fn the_adopt_workflow_is_valid() {
        assert_eq!(validate(&adopt_graph(), &|_| true), vec![]);
    }

    #[test]
    fn the_discuss_workflow_is_valid() {
        assert_eq!(validate(&discuss_graph(), &|_| true), vec![]);
    }
}
