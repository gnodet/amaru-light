//! The workflow a new database starts with: the daemon's own pipeline,
//! drawn as a graph so a project can copy it and change it.

use super::{
    model::{
        AgentStep, Contract, Edge, EdgeOn, Field, Graph, HumanKind, HumanStep, Node, NodeKind,
        Position, SessionMode, SystemAction, SystemStep, TerminalResult, TerminalStep,
    },
    predicate::{Op, Predicate, Test},
};
use serde_json::json;

mod builds;
pub use builds::{
    FIX_BUILD, FIX_BUILD_ID, REPORT_AND_FIX_BUILD, REPORT_AND_FIX_BUILD_ID, REPORT_BUILD,
    REPORT_BUILD_ID, fix_build_graph, report_and_fix_build_graph, report_build_graph,
};

pub const DEFAULT_ID: &str = "default";
const DEFAULT_NAME: &str = "Default";
const DEFAULT_DESCRIPTION: &str = "Implement the issue, run the checks, open a pull request and follow its review: what Amaru runs for an issue that no label maps to another workflow.";
/// Its id, name and description.
pub const DEFAULT: (&str, &str, &str) = (DEFAULT_ID, DEFAULT_NAME, DEFAULT_DESCRIPTION);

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
        agent: String::new(),
        labels: Vec::new(),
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
    is("await_review.result", value)
}

fn is(path: &str, value: &str) -> Option<Predicate> {
    Some(Predicate::Test(Test {
        path: path.into(),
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
const ADOPT_NAME: &str = "Adopt";
const ADOPT_DESCRIPTION: &str = "Take ownership of an existing pull request and shepherd it through checks and review to merge.";
/// Its id, name and description.
pub const ADOPT: (&str, &str, &str) = (ADOPT_ID, ADOPT_NAME, ADOPT_DESCRIPTION);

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
const ANALYSIS_NAME: &str = "Analysis";
const ANALYSIS_DESCRIPTION: &str =
    "Analyze the issue and post the analysis on it. No code changes and no pull request.";
/// Its id, name and description.
pub const ANALYSIS: (&str, &str, &str) = (ANALYSIS_ID, ANALYSIS_NAME, ANALYSIS_DESCRIPTION);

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

/// Not a slug, for the reason [`ANALYSIS_ID`] is not one.
pub const REVIEW_ID: &str = "builtin_review";
const REVIEW_NAME: &str = "Review";
const REVIEW_DESCRIPTION: &str = "Review a pull request that someone opened and post the review on it, again after each push up to the project's number of rounds.";
/// Its id, name and description.
pub const REVIEW: (&str, &str, &str) = (REVIEW_ID, REVIEW_NAME, REVIEW_DESCRIPTION);

/// A loop needs a limit. The project's `pr_review.max_rounds` ends this one;
/// what is left is what `unlimited` comes to.
const MAX_REVIEW_VISITS: u32 = 1000;

/// The built-in Review workflow: the project's reviewers look at the pull
/// request, one review is posted, and while rounds are left the run waits for
/// the next push. Only the tickets of `pr_review` run it.
pub fn review_graph() -> Graph {
    let more = Predicate::Test(Test {
        path: "post_review.more".into(),
        op: Op::Eq,
        value: json!(true),
    });
    let edges = vec![
        edge("review", "post_review", None),
        edge("post_review", "rounds_left", None),
        edge("rounds_left", "await_review", Some(more)),
        edge("rounds_left", "done", None),
        edge("await_review", "review_result", None),
        edge("review_result", "review", review_is("changes")),
        edge("review_result", "closed", review_is("closed")),
        edge("review_result", "merged", None),
    ];
    Graph {
        start: "review".into(),
        nodes: review_nodes(),
        edges,
    }
}

pub const CONTRIBUTOR_ID: &str = "contributor";
pub const CONTRIBUTOR_NAME: &str = "Contributor";
pub const CONTRIBUTOR_DESCRIPTION: &str = "Work on the issue in a pull request inside the project's fork, follow its review there, and open the upstream pull request once you press Promote and approve the drafts.";
pub const CONTRIBUTOR: (&str, &str, &str) =
    (CONTRIBUTOR_ID, CONTRIBUTOR_NAME, CONTRIBUTOR_DESCRIPTION);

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

fn review_nodes() -> Vec<Node> {
    use SystemAction::{AwaitReview, PostReview, Review};

    let end = |result| NodeKind::Terminal(TerminalStep { result });
    let nodes = [
        node("review", "Review", system(Review, Some(MAX_REVIEW_VISITS))),
        node("post_review", "Post review", system(PostReview, None)),
        node("rounds_left", "Rounds left?", NodeKind::Condition),
        node("await_review", "Await changes", system(AwaitReview, None)),
        node("review_result", "What happened", NodeKind::Condition),
        node("done", "Done", end(TerminalResult::Success)),
        node("merged", "Merged", end(TerminalResult::Success)),
        node("closed", "Closed", end(TerminalResult::Cancelled)),
    ];
    let placed = |n: Node| Node {
        position: review_place(&n.id),
        ..n
    };
    nodes.into_iter().map(placed).collect()
}

fn review_place(id: &str) -> Position {
    let (x, y) = match id {
        "review" => (0.0, 0.0),
        "post_review" => (300.0, 0.0),
        "rounds_left" => (600.0, 0.0),
        "await_review" => (900.0, 0.0),
        "review_result" => (1200.0, 0.0),
        "done" => (900.0, 130.0),
        "merged" => (1500.0, -65.0),
        _ => (1500.0, 65.0),
    };
    Position { x, y }
}

/// Not a slug, for the reason [`ANALYSIS_ID`] is not one.
pub const BACKPORT_ID: &str = "builtin_backport";
const BACKPORT_NAME: &str = "Backport";
const BACKPORT_DESCRIPTION: &str = "Cherry-pick a merged pull request onto a maintenance branch, have an agent adapt it when it conflicts, and open a pull request there.";
/// Its id, name and description.
pub const BACKPORT: (&str, &str, &str) = (BACKPORT_ID, BACKPORT_NAME, BACKPORT_DESCRIPTION);

/// The built-in Backport workflow. A change that applies goes straight to the
/// checks; one that conflicts first goes to an agent, and to a self review.
pub fn backport_graph() -> Graph {
    Graph {
        start: "cherry_pick".into(),
        nodes: backport_nodes(),
        edges: backport_edges(),
    }
}

fn backport_nodes() -> Vec<Node> {
    use SystemAction::{AddressReview, AwaitReview, CherryPick, Publish, RunChecks, SelfReview};

    let end = |result| NodeKind::Terminal(TerminalStep { result });
    let nodes = [
        ("cherry_pick", "Cherry-pick", system(CherryPick, None)),
        ("picked", "Applies?", NodeKind::Condition),
        ("adapt", "Adapt", adapt()),
        ("self_review", "Self review", system(SelfReview, None)),
        ("run_checks", "Run checks", system(RunChecks, None)),
        ("publish", "Publish", system(Publish, None)),
        ("await_review", "Await review", system(AwaitReview, None)),
        ("review_result", "Review result", NodeKind::Condition),
        (
            "address_review",
            "Address review",
            system(AddressReview, Some(50)),
        ),
        ("merged", "Merged", end(TerminalResult::Success)),
        ("closed", "Closed", end(TerminalResult::Cancelled)),
        ("nothing", "Nothing to do", end(TerminalResult::Success)),
    ];
    let placed = |(id, name, kind)| Node {
        position: backport_place(id),
        ..node(id, name, kind)
    };
    nodes.into_iter().map(placed).collect()
}

fn backport_edges() -> Vec<Edge> {
    vec![
        edge("cherry_pick", "picked", None),
        edge("picked", "adapt", is("cherry_pick.result", "conflicts")),
        edge("picked", "nothing", is("cherry_pick.result", "nothing")),
        edge("picked", "run_checks", None),
        edge("adapt", "self_review", None),
        edge("self_review", "run_checks", None),
        edge("run_checks", "publish", None),
        edge("publish", "await_review", None),
        edge("await_review", "review_result", None),
        edge("review_result", "address_review", review_is("changes")),
        edge("review_result", "closed", review_is("closed")),
        edge("review_result", "merged", None),
        edge("address_review", "run_checks", None),
    ]
}

/// The step for an agent that picks a change which conflicts.
fn adapt() -> NodeKind {
    let texts = |list: &[&str]| list.iter().map(|t| (*t).to_owned()).collect();
    NodeKind::Agent(Box::new(AgentStep {
        contract: Contract {
            objective: "Put the change of the merged pull request on this branch, so that it does here what it does on the branch it merged into.".into(),
            context: "Amaru ran `{{cherry_pick.command}}` and took it back, because it conflicts in: {{cherry_pick.conflicts}}. The branch is as it was before.".into(),
            scope: "Only that change, adapted where this branch differs. Bring no other commit of the other branch, unless the change cannot work without it.".into(),
            constraints: texts(&[
                "Run that command again and resolve its conflicts, one commit at a time. Leave out a commit that changes nothing here.",
                "Keep the commits as they are picked: their authors, their messages and the line that says where each comes from.",
            ]),
            criteria: texts(&[
                "Every commit is picked or left out, no cherry-pick is under way, and no conflict marker is left.",
                "The project builds, and the tests that the change touches pass.",
                "The summary says what you had to adapt, and why.",
            ]),
            stop: texts(&[
                "This branch does not have what the change is about, so that there is nothing to backport.",
            ]),
            ..Contract::default()
        },
        ..AgentStep::default()
    }))
}

fn backport_place(id: &str) -> Position {
    let (x, y) = match id {
        "cherry_pick" => (0.0, 0.0),
        "picked" => (300.0, 0.0),
        "adapt" => (600.0, -130.0),
        "self_review" => (900.0, -130.0),
        "nothing" => (600.0, 130.0),
        "run_checks" => (1200.0, 0.0),
        "publish" => (1500.0, 0.0),
        "await_review" => (1800.0, 0.0),
        "review_result" => (2100.0, 0.0),
        "merged" => (2400.0, -130.0),
        "closed" => (2400.0, 0.0),
        _ => (2400.0, 130.0),
    };
    Position { x, y }
}

/// Not a slug, so that no workflow a person already named "Discuss" has it.
pub const DISCUSS_ID: &str = "builtin_discuss";
const DISCUSS_NAME: &str = "Discuss";
const DISCUSS_DESCRIPTION: &str = "Chat with the agent about a project topic: it replies, waits for the next message, and replies again, until the discussion is closed. No branch, no pull request.";
/// Its id, name and description.
pub const DISCUSS: (&str, &str, &str) = (DISCUSS_ID, DISCUSS_NAME, DISCUSS_DESCRIPTION);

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
    use crate::{
        model::Item,
        validate::{Known, validate},
    };

    #[test]
    fn each_workflow_runs_on_its_items() {
        for (graph, item) in [
            (default_graph(), Item::Issue),
            (analysis_graph(), Item::Issue),
            (review_graph(), Item::PullRequest),
            (backport_graph(), Item::Backport),
            (fix_build_graph(), Item::BrokenBuild),
            (report_build_graph(), Item::BrokenBuild),
            (report_and_fix_build_graph(), Item::BrokenBuild),
        ] {
            assert_eq!(Item::run_by(&graph), item);
        }
    }

    #[test]
    fn the_default_workflow_is_valid() {
        assert_eq!(
            validate(&default_graph(), &Known::agents(&|_| true)),
            vec![]
        );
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
        assert_eq!(
            validate(&analysis_graph(), &Known::agents(&|_| true)),
            vec![]
        );
        assert!(analysis_graph().only_analyzes());
        assert!(!default_graph().only_analyzes());
        assert!(!adopt_graph().only_analyzes());
    }

    #[test]
    fn the_review_workflow_is_valid() {
        assert_eq!(validate(&review_graph(), &Known::agents(&|_| true)), vec![]);
        assert!(!review_graph().only_analyzes());
        assert!(review_graph().only_reviews());
        assert!(!default_graph().only_reviews());
    }

    #[test]
    fn the_backport_workflow_is_valid() {
        let graph = backport_graph();
        assert_eq!(validate(&graph, &Known::agents(&|_| true)), vec![]);
        assert!(graph.backports() && !graph.only_reviews() && !graph.only_analyzes());
        assert!(!default_graph().backports());
    }

    #[test]
    fn the_contributor_workflow_is_valid() {
        let graph = contributor_graph();
        assert_eq!(validate(&graph, &Known::agents(&|_| true)), vec![]);
        assert!(graph.promotes() && !default_graph().promotes());
    }

    /// Whether the review result `value` has a branch of its own in `graph`.
    fn reviewed(graph: &Graph, value: &str) -> bool {
        crate::plan::branches_on(graph, "await_review", "result", &json!(value))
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
        assert_eq!(validate(&adopt_graph(), &Known::agents(&|_| true)), vec![]);
    }

    #[test]
    fn the_discuss_workflow_is_valid() {
        assert_eq!(
            validate(&discuss_graph(), &Known::agents(&|_| true)),
            vec![]
        );
    }
}
