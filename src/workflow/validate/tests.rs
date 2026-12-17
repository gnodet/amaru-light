use super::*;
use serde_json::{Value, json};

fn graph(v: Value) -> Graph {
    serde_json::from_value(v).unwrap()
}

fn agent(id: &str) -> Value {
    json!({"id": id, "name": id, "kind": "agent", "contract": {"objective": "Do it"}})
}

fn end(id: &str) -> Value {
    json!({"id": id, "name": id, "kind": "terminal", "result": "success"})
}

fn edge(from: &str, to: &str) -> Value {
    json!({"id": format!("{from}-{to}"), "from": from, "to": to})
}

fn messages(g: &Graph) -> Vec<String> {
    validate(g, &|key| key == "claude")
        .into_iter()
        .map(|i| i.message)
        .collect()
}

fn has(g: &Graph, text: &str) -> bool {
    messages(g).iter().any(|m| m.contains(text))
}

#[test]
fn accepts_a_simple_line() {
    let g = graph(json!({
        "start": "a",
        "nodes": [agent("a"), end("done")],
        "edges": [edge("a", "done")]
    }));
    assert_eq!(messages(&g), Vec::<String>::new());
}

#[test]
fn reports_structure_first() {
    assert!(has(&Graph::default(), "no steps"));
    let g = graph(json!({
        "start": "x",
        "nodes": [agent("a"), agent("a"), end("bad id!")],
        "edges": [edge("a", "missing")]
    }));
    let all = messages(&g);
    assert!(all.iter().any(|m| m.contains("Two steps")));
    assert!(all.iter().any(|m| m.contains("letters, digits")));
    assert!(all.iter().any(|m| m.contains("starts at")));
    assert!(all.iter().any(|m| m.contains("missing step")));
}

#[test]
fn needs_required_configuration() {
    let g = graph(json!({
        "start": "a",
        "nodes": [
            {"id": "a", "name": "", "kind": "agent", "agent": "nope", "max_attempts": 0,
             "outputs": [{"name": "v", "type": "choice"}, {"name": "v"}]},
            {"id": "h", "name": "Ask", "kind": "human"},
            end("done")
        ],
        "edges": [edge("a", "h"), edge("h", "done")]
    }));
    let all = messages(&g);
    for text in [
        "Name the step",
        "objective",
        "No runtime or profile nope",
        "1 to 10",
        "its choices",
        "Two outputs",
        "person is asked",
    ] {
        assert!(all.iter().any(|m| m.contains(text)), "{text} in {all:?}");
    }
}

#[test]
fn checks_edges_by_kind() {
    let g = graph(json!({
        "start": "a",
        "nodes": [agent("a"), agent("b"), end("done"),
                  {"id": "h", "name": "h", "kind": "human", "prompt": "ok?"}],
        "edges": [
            edge("a", "b"), edge("a", "done"),
            {"id": "x", "from": "b", "to": "done"},
            {"id": "y", "from": "b", "to": "done", "on": "handover"},
            {"id": "z", "from": "h", "to": "done", "on": "blocked"},
            {"id": "w", "from": "done", "to": "a", "when": {"test": {"path": "a.outcome", "op": "exists"}}}
        ]
    }));
    let all = messages(&g);
    for text in [
        "the one that comes after",
        "only be handed to an agent",
        "cannot have a connection of that kind",
        "no way out",
        "Only a condition's branches",
    ] {
        assert!(all.iter().any(|m| m.contains(text)), "{text} in {all:?}");
    }
}

#[test]
fn finds_unreachable_steps_and_dead_ends() {
    let g = graph(json!({
        "start": "a",
        "nodes": [agent("a"), agent("lost"), agent("stuck"), end("done")],
        "edges": [edge("a", "done"), edge("lost", "done"), edge("stuck", "stuck")]
    }));
    let all = messages(&g);
    assert!(all.iter().any(|m| m.contains("No path from the start")));
    assert!(has(&g, "A loop needs"));
    let g = graph(json!({"start": "a", "nodes": [agent("a")], "edges": []}));
    assert!(has(&g, "Add an end step"));
}

#[test]
fn a_loop_is_fine_with_a_visit_limit() {
    let mut fix = agent("fix");
    fix["max_visits"] = json!(3);
    let g = graph(json!({
        "start": "check",
        "nodes": [
            {"id": "check", "name": "Checks", "kind": "system", "action": "run_checks"},
            {"id": "ok", "name": "ok?", "kind": "condition"},
            fix, end("done")
        ],
        "edges": [
            edge("check", "ok"),
            {"id": "bad", "from": "ok", "to": "fix", "when": {"test": {"path": "check.passed", "op": "eq", "value": false}}},
            edge("ok", "done"), edge("fix", "check")
        ]
    }));
    assert_eq!(messages(&g), Vec::<String>::new());
}

#[test]
fn conditions_need_one_default_and_known_values() {
    let g = graph(json!({
        "start": "a",
        "nodes": [agent("a"), {"id": "c", "name": "c", "kind": "condition"}, end("done")],
        "edges": [
            edge("a", "c"),
            {"id": "c1", "from": "c", "to": "done", "when": {"test": {"path": "a.verdict", "op": "eq", "value": 1}}}
        ]
    }));
    let all = messages(&g);
    assert!(all.iter().any(|m| m.contains("exactly one default")));
    assert!(all.iter().any(|m| m.contains("Nothing reports a.verdict")));
}

fn fork_graph(branch: &Value) -> Graph {
    graph(json!({
        "start": "f",
        "nodes": [
            {"id": "f", "name": "f", "kind": "fork"},
            agent("a"), branch,
            {"id": "j", "name": "j", "kind": "join"},
            end("done")
        ],
        "edges": [edge("f", "a"), edge("f", "b"), edge("a", "j"), edge("b", "j"), edge("j", "done")]
    }))
}

#[test]
fn branches_meet_at_one_join_and_stay_off_the_pull_request() {
    assert_eq!(messages(&fork_graph(&agent("b"))), Vec::<String>::new());
    let publish = json!({"id": "b", "name": "b", "kind": "system", "action": "publish"});
    assert!(has(
        &fork_graph(&publish),
        "cannot run on a parallel branch"
    ));
    let g = graph(json!({
        "start": "f",
        "nodes": [{"id": "f", "name": "f", "kind": "fork"}, agent("a"), agent("b"), end("done")],
        "edges": [edge("f", "a"), edge("f", "b"), edge("a", "done"), edge("b", "done")]
    }));
    assert!(has(&g, "meet at one join"));
}

#[test]
fn refuses_unknown_node_fields() {
    let mut node = agent("a");
    node["bogus"] = json!(1);
    assert!(serde_json::from_value::<Node>(node).is_err());
    let roundtrip: Node = serde_json::from_value(agent("a")).unwrap();
    let back: Node = serde_json::from_value(serde_json::to_value(&roundtrip).unwrap()).unwrap();
    assert_eq!(back, roundtrip);
}

#[test]
fn a_human_step_shows_only_outputs_that_exist() {
    let mut drafting = agent("a");
    drafting["outputs"] = json!([{ "name": "pr_body" }]);
    let approve = |show: Value| json!({"id": "ok", "name": "ok", "kind": "human", "prompt": "Approve?", "show": show});
    let shape = |show: Value| {
        graph(json!({
            "start": "a",
            "nodes": [drafting.clone(), approve(show), end("done")],
            "edges": [edge("a", "ok"), edge("ok", "done")]
        }))
    };
    assert_eq!(messages(&shape(json!(["a.pr_body"]))), Vec::<String>::new());
    assert!(has(&shape(json!(["a.title"])), "Nothing reports a.title"));
    assert!(has(
        &shape(json!(["missing.pr_body"])),
        "Nothing reports missing.pr_body"
    ));
    assert!(has(&shape(json!(["pr_body"])), "Nothing reports pr_body"));
}
