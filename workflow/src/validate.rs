//! Whether a graph can run: every problem the designer shows and that
//! stops a version from being published.

use super::model::{
    AgentStep, BACKPORT_ACTIONS, EdgeOn, Field, FieldType, Graph, Node, NodeKind, PluginStep,
    REVIEW_ACTIONS, SystemAction, SystemStep, says_nothing,
};
use cel::common::ast::{EntryExpr, Expr, IdedEntryExpr, IdedExpr, LiteralValue};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

/// The longest text of a node field.
const MAX_TEXT: usize = 64 * 1024;
/// The most nodes a graph may have.
pub const MAX_NODES: usize = 200;

/// One problem, on a node, an edge or the whole graph.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Issue {
    pub node: Option<String>,
    pub edge: Option<String>,
    pub message: String,
}

impl Issue {
    fn graph(message: impl Into<String>) -> Self {
        Self {
            node: None,
            edge: None,
            message: message.into(),
        }
    }

    fn node(id: &str, message: impl Into<String>) -> Self {
        Self {
            node: Some(id.to_owned()),
            edge: None,
            message: message.into(),
        }
    }

    fn edge(id: &str, message: impl Into<String>) -> Self {
        Self {
            node: None,
            edge: Some(id.to_owned()),
            message: message.into(),
        }
    }
}

/// Whether an id is safe in a path: letters, digits, `-` and `_`.
pub fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// What the steps of a graph may name.
#[derive(Clone, Copy)]
pub struct Known<'a> {
    /// Whether an agent key names a runtime or a profile.
    pub agent: &'a dyn Fn(&str) -> bool,
    /// What keeps the plugin of a step from running it.
    pub plugin: &'a dyn Fn(&PluginStep) -> Vec<String>,
}

impl<'a> Known<'a> {
    /// Agents, and no plugins.
    pub const fn agents(agent: &'a dyn Fn(&str) -> bool) -> Self {
        Self {
            agent,
            plugin: &|p| vec![format!("No plugin {}.", p.plugin)],
        }
    }
}

impl std::fmt::Debug for Known<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Known").finish_non_exhaustive()
    }
}

/// Every problem of the graph; empty when it can run.
pub fn validate(graph: &Graph, known: &Known<'_>) -> Vec<Issue> {
    let mut issues = structure(graph);
    if !issues.is_empty() {
        return issues;
    }
    for node in &graph.nodes {
        issues.extend(node_fields(node, known));
        issues.extend(node_edges(graph, node));
    }
    issues.extend(reachability(graph));
    issues.extend(cycles(graph));
    issues.extend(forks(graph));
    issues.extend(conditions(graph));
    issues.extend(placeholders(graph));
    issues.extend(reviews(graph));
    issues.extend(backports(graph));
    issues.extend(builds(graph));
    issues.extend(cel_node_ids(graph));
    issues.extend(shown(graph));
    issues
}

/// Ids, the start node and the ends of every edge.
fn structure(graph: &Graph) -> Vec<Issue> {
    let mut issues = Vec::new();
    if graph.nodes.is_empty() {
        return vec![Issue::graph("The workflow has no steps.")];
    }
    if graph.nodes.len() > MAX_NODES {
        issues.push(Issue::graph(format!("At most {MAX_NODES} steps.")));
    }
    let mut seen = HashSet::new();
    for n in &graph.nodes {
        if !is_id(&n.id) {
            issues.push(Issue::node(
                &n.id,
                "A step id uses letters, digits, - and _.",
            ));
        } else if !seen.insert(n.id.as_str()) {
            issues.push(Issue::node(
                &n.id,
                format!("Two steps have the id {}.", n.id),
            ));
        }
    }
    if graph.node(&graph.start).is_none() {
        issues.push(Issue::graph("Choose the step the workflow starts at."));
    }
    issues.extend(edge_ends(graph));
    issues
}

fn edge_ends(graph: &Graph) -> Vec<Issue> {
    let mut issues = Vec::new();
    let mut seen = HashSet::new();
    for e in &graph.edges {
        if !is_id(&e.id) || !seen.insert(e.id.as_str()) {
            issues.push(Issue::edge(&e.id, "Every connection needs its own id."));
        }
        if graph.node(&e.from).is_none() || graph.node(&e.to).is_none() {
            issues.push(Issue::edge(
                &e.id,
                "The connection points to a missing step.",
            ));
        }
    }
    issues
}

fn node_fields(node: &Node, known: &Known<'_>) -> Vec<Issue> {
    let mut messages = Vec::new();
    if node.name.trim().is_empty() {
        messages.push("Name the step.".to_owned());
    }
    if node.description.len() > MAX_TEXT {
        messages.push("The description is too long.".to_owned());
    }
    match &node.kind {
        NodeKind::Agent(a) => messages.extend(agent_fields(a, known.agent)),
        NodeKind::Human(h) => {
            if h.prompt.trim().is_empty() {
                messages.push("Say what the person is asked.".to_owned());
            }
            messages.extend(fields(&h.fields, "field"));
        }
        NodeKind::System(s) => messages.extend(system_fields(s, known.agent)),
        NodeKind::Plugin(p) => messages.extend(plugin_fields(p, known)),
        _ => {}
    }
    messages
        .into_iter()
        .map(|m| Issue::node(&node.id, m))
        .collect()
}

fn system_fields(s: &SystemStep, agent_known: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut out = Vec::new();
    if s.action != SystemAction::Implement && !says_nothing(&s.contract) {
        out.push("Only an implement step has a scope, constraints and criteria.".to_owned());
    }
    if s.action != SystemAction::ReportBuild && !s.labels.is_empty() {
        out.push("Only a report build step has labels.".into());
    }
    if s.labels.iter().any(|l| l.trim().is_empty()) {
        out.push("A label needs a name.".into());
    }
    if s.agent.is_empty() {
        return out;
    }
    if s.action != SystemAction::Review {
        out.push("Only a review step names its reviewer.".to_owned());
    } else if !agent_known(&s.agent) {
        out.push(format!("No runtime or profile {}.", s.agent));
    }
    out
}

fn plugin_fields(p: &PluginStep, known: &Known<'_>) -> Vec<String> {
    if p.plugin.is_empty() {
        return vec!["Choose the plugin.".to_owned()];
    }
    let mut out = (known.plugin)(p);
    if !(1..=PluginStep::MAX_SECONDS).contains(&p.timeout_seconds) {
        out.push(format!(
            "Allow the plugin 1 to {} seconds.",
            PluginStep::MAX_SECONDS
        ));
    }
    if p.max_visits == Some(0) {
        out.push("Allow at least one visit.".to_owned());
    }
    out.extend(fields(&p.outputs, "output"));
    out
}

fn agent_fields(a: &AgentStep, agent_known: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut out = Vec::new();
    if a.contract.objective.trim().is_empty() {
        out.push("Say what the agent must achieve: the objective.".to_owned());
    }
    if !a.agent.is_empty() && !agent_known(&a.agent) {
        out.push(format!("No runtime or profile {}.", a.agent));
    }
    if a.max_attempts == 0 || a.max_attempts > 10 {
        out.push("Allow 1 to 10 attempts.".to_owned());
    }
    if a.max_visits == Some(0) {
        out.push("Allow at least one visit.".to_owned());
    }
    out.extend(fields(&a.outputs, "output"));
    out
}

/// What is wrong with a list of fields; `what` names one of them.
pub fn fields(list: &[Field], what: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for f in list {
        if !is_id(&f.name) || f.name == "outcome" || f.name == "approved" {
            out.push(format!("The {what} name {:?} is not allowed.", f.name));
        } else if !seen.insert(f.name.as_str()) {
            out.push(format!("Two {what}s are named {}.", f.name));
        }
        if f.kind == FieldType::Choice && f.options.is_empty() {
            out.push(format!("Give the {what} {} its choices.", f.name));
        }
    }
    out
}

/// The edges each kind of node may have.
fn node_edges(graph: &Graph, node: &Node) -> Vec<Issue> {
    let out: Vec<_> = graph.outgoing(&node.id).collect();
    let count = |on: EdgeOn| out.iter().filter(|e| e.on == on).count();
    let mut issues = Vec::new();
    let mut add = |m: &str| issues.push(Issue::node(&node.id, m));
    let allowed: &[EdgeOn] = match &node.kind {
        NodeKind::Agent(_) => &[
            EdgeOn::Completed,
            EdgeOn::Failed,
            EdgeOn::Blocked,
            EdgeOn::NeedsInput,
            EdgeOn::Handover,
        ],
        NodeKind::System(_) | NodeKind::Plugin(_) => {
            &[EdgeOn::Completed, EdgeOn::Failed, EdgeOn::Blocked]
        }
        NodeKind::Human(_) => &[EdgeOn::Completed, EdgeOn::Failed],
        _ => &[EdgeOn::Completed],
    };
    if out.iter().any(|e| !allowed.contains(&e.on)) {
        add("This step cannot have a connection of that kind.");
    }
    for on in [EdgeOn::Failed, EdgeOn::Blocked, EdgeOn::NeedsInput] {
        if count(on) > 1 {
            add("Only one connection per outcome.");
        }
    }
    issues.extend(kind_edges(graph, node, out.len(), count(EdgeOn::Completed)));
    issues
}

fn kind_edges(graph: &Graph, node: &Node, all: usize, completed: usize) -> Vec<Issue> {
    let msg = match &node.kind {
        NodeKind::Terminal(_) if all > 0 => Some("An end step has no way out."),
        NodeKind::Fork if completed < 2 => Some("A parallel split starts two branches or more."),
        NodeKind::Join(_) if graph.incoming(&node.id).count() < 2 => {
            Some("A join waits for two branches or more.")
        }
        NodeKind::Join(_)
        | NodeKind::Agent(_)
        | NodeKind::System(_)
        | NodeKind::Plugin(_)
        | NodeKind::Human(_)
            if completed != 1 =>
        {
            Some("Connect the step to the one that comes after it.")
        }
        NodeKind::Condition if completed == 0 => Some("A condition needs its branches."),
        _ => None,
    };
    let mut issues: Vec<_> = msg.map(|m| Issue::node(&node.id, m)).into_iter().collect();
    issues.extend(edge_kinds(graph, node));
    issues
}

/// Handovers go to steps that take an agent turn; only conditions have conditions.
fn edge_kinds(graph: &Graph, node: &Node) -> Vec<Issue> {
    let mut issues = Vec::new();
    for e in graph.outgoing(&node.id) {
        let to_agent = graph.node(&e.to).is_some_and(|n| n.kind.is_agent_turn());
        if e.on == EdgeOn::Handover && !to_agent {
            issues.push(Issue::edge(
                &e.id,
                "Work can only be handed to an agent, implement or analyze step.",
            ));
        }
        if has_condition(e) && !matches!(node.kind, NodeKind::Condition) {
            issues.push(Issue::edge(
                &e.id,
                "Only a condition's branches have conditions.",
            ));
        }
        if e.when.is_some() && e.cel.is_some() {
            issues.push(Issue::edge(
                &e.id,
                "Use either a predicate or a CEL expression, not both.",
            ));
        }
    }
    issues
}

/// Each node's successors, or its predecessors when `reversed`.
fn neighbours(graph: &Graph, reversed: bool) -> HashMap<&str, Vec<&str>> {
    let mut map: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in &graph.edges {
        let (from, to) = if reversed {
            (&e.to, &e.from)
        } else {
            (&e.from, &e.to)
        };
        map.entry(from.as_str()).or_default().push(to.as_str());
    }
    map
}

fn reach<'a>(from: &[&'a str], next: &HashMap<&'a str, Vec<&'a str>>) -> HashSet<&'a str> {
    let mut seen: HashSet<&str> = from.iter().copied().collect();
    let mut queue: VecDeque<&str> = from.iter().copied().collect();
    while let Some(n) = queue.pop_front() {
        for &m in next.get(n).into_iter().flatten() {
            if seen.insert(m) {
                queue.push_back(m);
            }
        }
    }
    seen
}

/// Every step is reachable from the start and can reach an end.
fn reachability(graph: &Graph) -> Vec<Issue> {
    let forward = neighbours(graph, false);
    let backward = neighbours(graph, true);
    let reached = reach(&[graph.start.as_str()], &forward);
    let ends: Vec<&str> = graph
        .nodes
        .iter()
        .filter(|n| matches!(n.kind, NodeKind::Terminal(_)))
        .map(|n| n.id.as_str())
        .collect();
    let ending = reach(&ends, &backward);
    let mut issues = Vec::new();
    if ends.is_empty() {
        issues.push(Issue::graph("Add an end step."));
    }
    for n in &graph.nodes {
        if !reached.contains(n.id.as_str()) {
            issues.push(Issue::node(
                &n.id,
                "No path from the start reaches this step.",
            ));
        } else if !ends.is_empty() && !ending.contains(n.id.as_str()) {
            issues.push(Issue::node(&n.id, "No path from this step reaches an end."));
        }
    }
    issues
}

/// A loop must pass a step that limits its visits, or it could run forever.
fn cycles(graph: &Graph) -> Vec<Issue> {
    let limited: HashSet<&str> = graph
        .nodes
        .iter()
        .filter(|n| n.kind.max_visits().is_some())
        .map(|n| n.id.as_str())
        .collect();
    let free: Vec<&str> = graph
        .nodes
        .iter()
        .map(|n| n.id.as_str())
        .filter(|n| !limited.contains(n))
        .collect();
    let edges: Vec<(&str, &str)> = graph
        .edges
        .iter()
        .map(|e| (e.from.as_str(), e.to.as_str()))
        .filter(|(f, t)| !limited.contains(f) && !limited.contains(t))
        .collect();
    if is_acyclic(&free, &edges) {
        return Vec::new();
    }
    vec![Issue::graph(
        "A loop needs a step with a visit limit, so it cannot run forever.",
    )]
}

/// Kahn's algorithm: whether every node can be ordered.
fn is_acyclic(nodes: &[&str], edges: &[(&str, &str)]) -> bool {
    let mut indegree: HashMap<&str, usize> = nodes.iter().map(|n| (*n, 0)).collect();
    for (_, to) in edges {
        *indegree.entry(to).or_default() += 1;
    }
    let mut queue: VecDeque<&str> = indegree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(n, _)| *n)
        .collect();
    let mut left = indegree.len();
    while let Some(n) = queue.pop_front() {
        left -= 1;
        for (_, to) in edges.iter().filter(|(from, _)| *from == n) {
            if let Some(d) = indegree.get_mut(to) {
                *d -= 1;
                if *d == 0 {
                    queue.push_back(to);
                }
            }
        }
    }
    left == 0
}

/// The steps between a fork and its join, and that join; `None` when the
/// branches do not meet at exactly one join.
pub fn fork_region<'a>(graph: &'a Graph, fork: &'a str) -> Option<(HashSet<&'a str>, &'a str)> {
    let mut seen = HashSet::new();
    let mut joins = HashSet::new();
    let mut queue: VecDeque<&str> = graph.outgoing(fork).map(|e| e.to.as_str()).collect();
    while let Some(n) = queue.pop_front() {
        let node = graph.node(n)?;
        if matches!(node.kind, NodeKind::Join(_)) {
            joins.insert(n);
            continue;
        }
        if n == fork || !seen.insert(n) {
            continue;
        }
        queue.extend(graph.outgoing(n).map(|e| e.to.as_str()));
    }
    let mut joins = joins.into_iter();
    match (joins.next(), joins.next()) {
        (Some(join), None) => Some((seen, join)),
        _ => None,
    }
}

/// Parallel branches meet at one join and keep away from what only one
/// branch may do at a time.
fn forks(graph: &Graph) -> Vec<Issue> {
    let mut issues = Vec::new();
    for fork in graph
        .nodes
        .iter()
        .filter(|n| matches!(n.kind, NodeKind::Fork))
    {
        let Some((region, _)) = fork_region(graph, &fork.id) else {
            issues.push(Issue::node(&fork.id, "The branches must meet at one join."));
            continue;
        };
        for id in region {
            let bad = match graph.node(id).map(|n| &n.kind) {
                Some(NodeKind::Fork) => Some("A parallel split inside a branch is not supported."),
                Some(NodeKind::Terminal(_)) => Some("A branch cannot end the workflow."),
                Some(NodeKind::System(s)) if s.action.is_exclusive() => {
                    Some("Pull request steps cannot run on a parallel branch.")
                }
                _ => None,
            };
            if let Some(m) = bad {
                issues.push(Issue::node(id, m));
            }
        }
    }
    issues
}

/// A workflow that reviews pull requests does nothing else, and posts only what
/// a step reviewed since the last post or wait for new commits.
fn reviews(graph: &Graph) -> Vec<Issue> {
    let posts = |n: &&Node| n.kind.action() == Some(SystemAction::PostReview);
    let reviews = |n: &Node| n.kind.action() == Some(SystemAction::Review);
    if !graph.nodes.iter().any(|n| reviews(n) || posts(&n)) {
        return Vec::new();
    }
    let other = graph
        .nodes
        .iter()
        .filter(|n| !n.kind.keeps_to(REVIEW_ACTIONS))
        .map(|n| {
            let message = "A workflow that reviews pull requests cannot have this step.";
            Issue::node(&n.id, message)
        });
    let unreviewed = unreviewed(graph);
    let early = graph
        .nodes
        .iter()
        .filter(posts)
        .filter(|n| unreviewed.contains(n.id.as_str()))
        .map(|n| Issue::node(&n.id, "Put a review step on every way to this one."));
    other.chain(early).collect()
}

/// A workflow that backports a pull request has no issue to work on.
fn backports(graph: &Graph) -> Vec<Issue> {
    if !graph.backports() {
        return Vec::new();
    }
    let other = graph.nodes.iter().filter(|n| {
        let action = n.kind.action();
        action.is_some_and(|a| !BACKPORT_ACTIONS.contains(&a))
    });
    other
        .map(|n| {
            let message = "A workflow that backports pull requests cannot have this step.";
            Issue::node(&n.id, message)
        })
        .collect()
}

/// A workflow for failed builds has no issue to analyze.
fn builds(graph: &Graph) -> Vec<Issue> {
    if !graph.runs_on_builds() {
        return Vec::new();
    }
    let analyzes = [SystemAction::Analyze, SystemAction::PostAnalysis];
    let does = |n: &&Node| n.kind.action().is_some_and(|a| analyzes.contains(&a));
    let message = "A workflow for failed builds cannot have this step.";
    let nodes = graph.nodes.iter().filter(does);
    nodes.map(|n| Issue::node(&n.id, message)).collect()
}

/// The steps that a run can come to with nothing reviewed since it started, or
/// since the last post or wait.
fn unreviewed(graph: &Graph) -> HashSet<&str> {
    let action = |id: &str| graph.node(id).and_then(|n| n.kind.action());
    let mut next: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut from = vec![graph.start.as_str()];
    for e in &graph.edges {
        match action(&e.from) {
            Some(SystemAction::Review) if e.on == EdgeOn::Completed => continue,
            Some(SystemAction::PostReview | SystemAction::AwaitReview) => from.push(&e.to),
            _ => {}
        }
        next.entry(&e.from).or_default().push(&e.to);
    }
    reach(&from, &next)
}

/// What a condition may read from a node.
fn readable(node: &Node) -> Vec<String> {
    let mut out = vec!["outcome".to_owned()];
    match &node.kind {
        NodeKind::Agent(a) => out.extend(a.outputs.iter().map(|f| f.name.clone())),
        NodeKind::Human(h) => {
            out.push("approved".into());
            out.extend(h.fields.iter().map(|f| f.name.clone()));
        }
        NodeKind::Plugin(p) => out.extend(p.outputs.iter().map(|f| f.name.clone())),
        NodeKind::System(s) => out.extend(s.action.outputs().iter().map(|&o| o.to_owned())),
        _ => {}
    }
    out
}

/// The name a plugin's settings read the ticket by, next to the ids of the steps.
pub const TICKET: &str = "ticket";
/// What a plugin's settings may read of the ticket.
pub const TICKET_FIELDS: &[&str] = &["repo", "number", "title", "url", "pull_request", "summary"];

/// The names in the `{{name}}` placeholders of a text, in order.
pub fn placeholders_in(text: &str) -> Vec<&str> {
    text.split("{{")
        .skip(1)
        .filter_map(|rest| rest.split_once("}}"))
        .map(|(name, _)| name)
        .collect()
}

/// Why a plugin's setting cannot be filled in from `name`.
fn unreadable(graph: &Graph, name: &str) -> Option<String> {
    let known = name.split_once('.').is_some_and(|(from, field)| {
        (from == TICKET && TICKET_FIELDS.contains(&field))
            || graph.node(from).is_some_and(|n| {
                n.kind.has_outputs() && field != "outcome" && readable(n).iter().any(|r| r == field)
            })
    });
    (!known)
        .then(|| format!("{{{{{name}}}}} names no output of a step, and nothing of the ticket."))
}

/// Why the step that `name` reads may have reported nothing when `id` runs.
fn not_yet(graph: &Graph, name: &str, id: &str) -> Option<String> {
    let (from, _) = name.split_once('.')?;
    if from == TICKET {
        return graph.node(TICKET).map(|_| {
            format!("{{{{{name}}}}} is about the ticket, and a step has the id {TICKET} too.")
        });
    }
    let before = super::entry::always_before(graph);
    let ran = before.get(id).is_some_and(|b| b.contains(from));
    (!ran).then(|| format!("{{{{{name}}}}} reads a step that does not always run before this one."))
}

/// The settings of a plugin read only values that exist.
fn placeholders(graph: &Graph) -> Vec<Issue> {
    let mut issues = Vec::new();
    for node in &graph.nodes {
        let NodeKind::Plugin(p) = &node.kind else {
            continue;
        };
        for name in p.config.values().flat_map(|text| placeholders_in(text)) {
            let why = unreadable(graph, name).or_else(|| not_yet(graph, name, &node.id));
            issues.extend(why.map(|why| Issue::node(&node.id, why)));
        }
    }
    issues
}

/// Whether an edge has a condition (predicate or CEL).
pub const fn has_condition(e: &super::model::Edge) -> bool {
    e.when.is_some() || e.cel.is_some()
}

/// A human step shows outputs that some step reports.
fn shown(graph: &Graph) -> Vec<Issue> {
    let mut issues = Vec::new();
    for node in &graph.nodes {
        let NodeKind::Human(h) = &node.kind else {
            continue;
        };
        for path in &h.show {
            let known = path.split_once('.').is_some_and(|(n, f)| {
                graph
                    .node(n)
                    .is_some_and(|n| readable(n).iter().any(|r| r == f))
            });
            if !known {
                issues.push(Issue::node(&node.id, format!("Nothing reports {path}.")));
            }
        }
    }
    issues
}

/// A condition has one default branch and reads values that exist.
fn conditions(graph: &Graph) -> Vec<Issue> {
    let mut issues = Vec::new();
    for node in graph
        .nodes
        .iter()
        .filter(|n| matches!(n.kind, NodeKind::Condition))
    {
        let out: Vec<_> = graph.outgoing(&node.id).collect();
        if out.iter().filter(|e| !has_condition(e)).count() != 1 {
            issues.push(Issue::node(
                &node.id,
                "A condition needs exactly one default branch.",
            ));
        }
        for e in &out {
            issues.extend(predicate_issues(graph, e));
            issues.extend(cel_issues(graph, e));
        }
    }
    issues
}

/// CEL's index operator, as in `steps["id"]`.
const CEL_INDEX: &str = "_[_]";

/// A CEL expression must compile, name only steps that exist, call only
/// functions this build provides, and read only values some step reports. A
/// node id that is not a bare CEL identifier (one with a hyphen, like
/// `agent-2`) cannot be read as `agent-2.field` — that parses as a subtraction
/// and names the unknown variable `agent` — so it is reported here and must be
/// read through the `steps["agent-2"]` map.
fn cel_issues(graph: &Graph, e: &super::model::Edge) -> Vec<Issue> {
    let mut issues = Vec::new();
    let Some(expr) = &e.cel else {
        return issues;
    };
    let program = match cel::Program::compile(expr) {
        Ok(p) => p,
        Err(err) => {
            issues.push(Issue::edge(&e.id, format!("Invalid CEL expression: {err}")));
            return issues;
        }
    };
    // The stdlib env is the authority on what the runtime provides: the same
    // functions and types `eval_cel` evaluates against, built from the same
    // crate features. Querying it catches a misspelled function and a function
    // the build omits (chrono's `timestamp`/`duration`), without a hand-kept
    // list.
    let env = cel::Env::stdlib();
    cel_function_and_variable_issues(graph, &env, &e.id, &program, &mut issues);
    // Walk the tree, tracking comprehension-bound names, for `steps["id"]` /
    // `steps.id` keys that name no step and for `node.field` / `steps["id"].field`
    // whose field no step reports.
    visit_cel(program.expression(), &mut Vec::new(), &mut |expr, bound| {
        cel_reference_issue(graph, &e.id, expr, bound, &mut issues);
    });
    issues
}

/// Whether a referenced CEL function name is a plain identifier, as a
/// user-callable function is (`size`, `matches`). Operators parse to symbol
/// names (`_==_`, `!_`, `@in`) that the interpreter handles directly rather
/// than registering, so they are not looked up against the registry.
fn is_cel_function_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Report the functions a CEL expression calls that the runtime does not
/// provide, and the top-level variables it reads that name no step.
fn cel_function_and_variable_issues(
    graph: &Graph,
    env: &cel::Env,
    edge: &str,
    program: &cel::Program,
    issues: &mut Vec<Issue>,
) {
    // A plain-identifier function the stdlib env doesn't register has no
    // runtime overload (a typo, or one a disabled crate feature left out), so
    // it would compile, publish, then fail into the default branch. Reject it
    // now. Comprehension macros (`exists`, `map`, …) are expanded away before
    // this point, so they never reach here as function calls.
    for func in program.references().functions() {
        if is_cel_function_name(func) && env.function(func).is_none() {
            issues.push(Issue::edge(
                edge,
                format!("The CEL expression calls {func}(), which this build does not provide."),
            ));
        }
    }
    // Top-level variables (`node.field`) must name a step, or be the `steps`
    // map. A type or type-conversion name used as a value (`int` in
    // `type(x) == int`) is also reported as a variable by `references`; skip a
    // name the env registers as a type or a function. Comprehension-bound names
    // are not reported by `references`, so they do not reach here.
    for var in program.references().variables() {
        if var != "steps"
            && env.types().find_type(var).is_none()
            && env.function(var).is_none()
            && graph.node(var).is_none()
        {
            issues.push(Issue::edge(
                edge,
                format!(
                    "The CEL expression reads {var:?}, which is not a step. Use steps[\"id\"] for an id with a hyphen."
                ),
            ));
        }
    }
}

/// Report a `steps` access (`steps["id"]` or `steps.id`) with an unknown id,
/// and a `node.field` / `steps["id"].field` / `steps.id.field` whose field no
/// step reports. `bound` holds the comprehension variables in scope, which
/// name no step however they read.
fn cel_reference_issue(
    graph: &Graph,
    edge: &str,
    expr: &IdedExpr,
    bound: &[&str],
    issues: &mut Vec<Issue>,
) {
    // A `steps` access in either form: its id must be a step. Its field, if
    // any, is checked on the enclosing select below.
    if let Some(id) = steps_key(expr) {
        if graph.node(id).is_none() {
            issues.push(Issue::edge(
                edge,
                format!("The CEL expression reads steps[{id:?}], which is not a step."),
            ));
        }
    } else if let Expr::Select(select) = &expr.expr {
        cel_select_issue(graph, edge, select, bound, issues);
    }
}

/// Report a bad field read: `.field` of a literal (the hyphenated-id trap), or
/// `node.field` / `steps["id"].field` / `steps.id.field` whose field no step
/// reports. `bound` names are comprehension variables, not steps.
fn cel_select_issue(
    graph: &Graph,
    edge: &str,
    select: &cel::common::ast::SelectExpr,
    bound: &[&str],
    issues: &mut Vec<Issue>,
) {
    if matches!(select.operand.expr, Expr::Literal(_)) {
        // `agent-2.verdict` parses as `agent - 2.verdict`: a field read on a
        // numeric literal, which nothing has. The direct variable (`agent`)
        // can be a real step, so the variable check misses it; catch the
        // leftover literal access here. This is exactly the shape a hyphenated
        // id leaves behind, so point at the steps map.
        issues.push(Issue::edge(
            edge,
            format!(
                "The CEL expression reads .{field} of a literal, which no value has. Use steps[\"id\"].{field} for an id with a hyphen.",
                field = select.field
            ),
        ));
    } else if !select.test
        && let Some(id) = operand_step_id(&select.operand)
        && !bound.contains(&id)
        && let Some(node) = graph.node(id)
        && !readable(node).iter().any(|r| r == &select.field)
    {
        issues.push(Issue::edge(
            edge,
            format!("Nothing reports {id}.{}.", select.field),
        ));
    }
}

/// The step id an operand reads directly: a bare identifier other than the
/// `steps` map, or a `steps` access (`steps["id"]` or `steps.id`).
fn operand_step_id(operand: &IdedExpr) -> Option<&str> {
    match &operand.expr {
        Expr::Ident(name) if name != "steps" => Some(name),
        _ => steps_key(operand),
    }
}

/// The step id a `steps` access names, in either form: `steps["id"]` or
/// `steps.id`. Both resolve at run time, so both are validated.
fn steps_key(expr: &IdedExpr) -> Option<&str> {
    // `steps.id`
    if let Expr::Select(select) = &expr.expr
        && !select.test
        && let Expr::Ident(base) = &select.operand.expr
        && base == "steps"
    {
        return Some(&select.field);
    }
    // `steps["id"]`
    let Expr::Call(call) = &expr.expr else {
        return None;
    };
    if call.func_name != CEL_INDEX || call.target.is_some() || call.args.len() != 2 {
        return None;
    }
    let Expr::Ident(base) = &call.args[0].expr else {
        return None;
    };
    if base != "steps" {
        return None;
    }
    match &call.args[1].expr {
        Expr::Literal(LiteralValue::String(s)) => Some(s.inner()),
        _ => None,
    }
}

/// Visit every sub-expression of a compiled CEL expression, depth first,
/// tracking the comprehension variables in scope. A comprehension binds its
/// accumulator in its result and both accumulator and iteration variables in
/// its loop, mirroring how `cel`'s own reference walk scopes them.
fn visit_cel<'e>(
    expr: &'e IdedExpr,
    bound: &mut Vec<&'e str>,
    visit: &mut impl FnMut(&'e IdedExpr, &[&str]),
) {
    visit(expr, bound);
    if let Expr::Comprehension(c) = &expr.expr {
        visit_cel(&c.iter_range, bound, visit);
        visit_cel(&c.accu_init, bound, visit);
        let base = bound.len();
        bound.push(&c.accu_var);
        visit_cel(&c.result, bound, visit);
        bound.push(&c.iter_var);
        if let Some(iter_var2) = &c.iter_var2 {
            bound.push(iter_var2);
        }
        visit_cel(&c.loop_cond, bound, visit);
        visit_cel(&c.loop_step, bound, visit);
        bound.truncate(base);
        return;
    }
    for child in cel_children(&expr.expr) {
        visit_cel(child, bound, visit);
    }
}

/// The direct sub-expressions of a CEL node.
fn cel_children(expr: &Expr) -> Vec<&IdedExpr> {
    let mut out = Vec::new();
    match expr {
        Expr::Call(call) => {
            out.extend(call.target.as_deref());
            out.extend(&call.args);
        }
        Expr::Comprehension(c) => out.extend([
            &c.iter_range,
            &c.accu_init,
            &c.loop_cond,
            &c.loop_step,
            &c.result,
        ]),
        Expr::List(list) => out.extend(&list.elements),
        Expr::Map(map) => out.extend(entry_children(&map.entries)),
        Expr::Struct(s) => out.extend(entry_children(&s.entries)),
        Expr::Select(select) => out.push(&select.operand),
        Expr::Ident(_) | Expr::Literal(_) | Expr::Unspecified => {}
    }
    out
}

fn entry_children(entries: &[IdedEntryExpr]) -> Vec<&IdedExpr> {
    let mut out = Vec::new();
    for entry in entries {
        match &entry.expr {
            EntryExpr::MapEntry(e) => out.extend([&e.key, &e.value]),
            EntryExpr::StructField(f) => out.push(&f.value),
        }
    }
    out
}

/// Names a node id must avoid when the workflow uses CEL: the `steps`
/// outputs map, and CEL's own keywords, none of which can be read as a bare
/// `id.field` variable (and `steps` would shadow the outputs map).
const CEL_CLASHING_IDS: &[&str] = &[
    "steps",
    "true",
    "false",
    "null",
    "in",
    "as",
    "break",
    "const",
    "continue",
    "else",
    "for",
    "function",
    "if",
    "import",
    "let",
    "loop",
    "package",
    "namespace",
    "return",
    "var",
    "void",
    "while",
];

/// When any connection uses CEL, reject node ids that clash with the step
/// outputs map or with a CEL keyword.
fn cel_node_ids(graph: &Graph) -> Vec<Issue> {
    if !graph.edges.iter().any(|e| e.cel.is_some()) {
        return Vec::new();
    }
    graph
        .nodes
        .iter()
        .filter(|n| CEL_CLASHING_IDS.contains(&n.id.as_str()))
        .map(|n| {
            let why = if n.id == "steps" {
                "clashes with the step outputs map"
            } else {
                "is a CEL keyword"
            };
            Issue::node(
                &n.id,
                format!(
                    "A step id cannot be {:?} when a connection uses CEL: it {why}.",
                    n.id
                ),
            )
        })
        .collect()
}

fn predicate_issues(graph: &Graph, e: &super::model::Edge) -> Vec<Issue> {
    let mut issues = Vec::new();
    for t in e.when.iter().flat_map(|w| w.tests()) {
        let known = t.target().is_some_and(|(n, f)| {
            graph
                .node(n)
                .is_some_and(|n| readable(n).iter().any(|r| r == f))
        });
        if !known {
            issues.push(Issue::edge(&e.id, format!("Nothing reports {}.", t.path)));
        }
    }
    issues
}

#[cfg(test)]
mod tests;
