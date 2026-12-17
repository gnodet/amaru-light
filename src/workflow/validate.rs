//! Whether a graph can run: every problem the designer shows and that
//! stops a version from being published.

use super::model::{AgentStep, EdgeOn, Field, FieldType, Graph, Node, NodeKind};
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

/// Every problem of the graph; empty when it can run. `agent_known` tells
/// whether an agent key names a runtime or a profile.
pub fn validate(graph: &Graph, agent_known: &dyn Fn(&str) -> bool) -> Vec<Issue> {
    let mut issues = structure(graph);
    if !issues.is_empty() {
        return issues;
    }
    for node in &graph.nodes {
        issues.extend(node_fields(node, agent_known));
        issues.extend(node_edges(graph, node));
    }
    issues.extend(reachability(graph));
    issues.extend(cycles(graph));
    issues.extend(forks(graph));
    issues.extend(conditions(graph));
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

fn node_fields(node: &Node, agent_known: &dyn Fn(&str) -> bool) -> Vec<Issue> {
    let mut messages = Vec::new();
    if node.name.trim().is_empty() {
        messages.push("Name the step.".to_owned());
    }
    if node.description.len() > MAX_TEXT {
        messages.push("The description is too long.".to_owned());
    }
    match &node.kind {
        NodeKind::Agent(a) => messages.extend(agent_fields(a, agent_known)),
        NodeKind::Human(h) => {
            if h.prompt.trim().is_empty() {
                messages.push("Say what the person is asked.".to_owned());
            }
            messages.extend(fields(&h.fields, "field"));
        }
        _ => {}
    }
    messages
        .into_iter()
        .map(|m| Issue::node(&node.id, m))
        .collect()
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

fn fields(list: &[Field], what: &str) -> Vec<String> {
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
        NodeKind::System(_) => &[EdgeOn::Completed, EdgeOn::Failed, EdgeOn::Blocked],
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
        NodeKind::Join(_) | NodeKind::Agent(_) | NodeKind::System(_) | NodeKind::Human(_)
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

/// Handovers go to agents; only conditions have conditions.
fn edge_kinds(graph: &Graph, node: &Node) -> Vec<Issue> {
    let mut issues = Vec::new();
    for e in graph.outgoing(&node.id) {
        let to_agent = matches!(graph.node(&e.to).map(|n| &n.kind), Some(NodeKind::Agent(_)));
        if e.on == EdgeOn::Handover && !to_agent {
            issues.push(Issue::edge(
                &e.id,
                "Work can only be handed to an agent step.",
            ));
        }
        if e.when.is_some() && !matches!(node.kind, NodeKind::Condition) {
            issues.push(Issue::edge(
                &e.id,
                "Only a condition's branches have conditions.",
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

/// What a condition may read from a node.
fn readable(node: &Node) -> Vec<String> {
    let mut out = vec!["outcome".to_owned()];
    match &node.kind {
        NodeKind::Agent(a) => out.extend(a.outputs.iter().map(|f| f.name.clone())),
        NodeKind::Human(h) => {
            out.push("approved".into());
            out.extend(h.fields.iter().map(|f| f.name.clone()));
        }
        NodeKind::System(s) => out.extend(s.action.outputs().iter().map(|&o| o.to_owned())),
        _ => {}
    }
    out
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
        if out.iter().filter(|e| e.when.is_none()).count() != 1 {
            issues.push(Issue::node(
                &node.id,
                "A condition needs exactly one default branch.",
            ));
        }
        for e in out {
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
        }
    }
    issues
}

#[cfg(test)]
mod tests;
