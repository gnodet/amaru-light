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
    validate(g, &Known::agents(&|key| key == "claude"))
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
fn cel_conditions_are_valid_and_reject_bad_syntax() {
    let g = graph(json!({
        "start": "a",
        "nodes": [agent("a"), {"id": "c", "name": "c", "kind": "condition"}, end("done"), end("other")],
        "edges": [
            edge("a", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "a.outcome == \"completed\""},
            edge("c", "other")
        ]
    }));
    assert_eq!(messages(&g), Vec::<String>::new());
}

#[test]
fn rejects_invalid_cel_syntax() {
    let g = graph(json!({
        "start": "a",
        "nodes": [agent("a"), {"id": "c", "name": "c", "kind": "condition"}, end("done"), end("other")],
        "edges": [
            edge("a", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "a.outcome =="},
            edge("c", "other")
        ]
    }));
    assert!(has(&g, "Invalid CEL expression"));
}

#[test]
fn rejects_both_predicate_and_cel_on_same_edge() {
    let g = graph(json!({
        "start": "a",
        "nodes": [agent("a"), {"id": "c", "name": "c", "kind": "condition"}, end("done"), end("other")],
        "edges": [
            edge("a", "c"),
            {"id": "c1", "from": "c", "to": "done",
             "when": {"test": {"path": "a.outcome", "op": "eq", "value": "completed"}},
             "cel": "a.outcome == \"completed\""},
            edge("c", "other")
        ]
    }));
    assert!(has(&g, "not both"));
}

#[test]
fn cel_counts_as_a_condition_branch() {
    let g = graph(json!({
        "start": "a",
        "nodes": [agent("a"), {"id": "c", "name": "c", "kind": "condition"}, end("done")],
        "edges": [
            edge("a", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "a.outcome == \"completed\""}
        ]
    }));
    assert!(has(&g, "exactly one default"));
}

#[test]
fn cel_with_hyphenated_node_id_compiles() {
    let g = graph(json!({
        "start": "agent-1",
        "nodes": [
            agent("agent-1"),
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("agent-1", "c"),
            {"id": "c1", "from": "c", "to": "done",
             "cel": "steps[\"agent-1\"].outcome == \"completed\""},
            edge("c", "other")
        ]
    }));
    assert_eq!(messages(&g), Vec::<String>::new());
}

#[test]
fn rejects_cel_naming_a_misspelled_node() {
    let g = graph(json!({
        "start": "review",
        "nodes": [
            agent("review"),
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("review", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "reveiw.verdict == \"approve\""},
            edge("c", "other")
        ]
    }));
    assert!(has(&g, "not a step"));
}

#[test]
fn rejects_cel_reading_a_hyphenated_id_directly() {
    // `agent-2.verdict` parses as `agent - 2.verdict`, naming the unknown
    // variable `agent`; the id must be read through the `steps` map.
    let g = graph(json!({
        "start": "agent-2",
        "nodes": [
            agent("agent-2"),
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("agent-2", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "agent-2.verdict == \"approve\""},
            edge("c", "other")
        ]
    }));
    assert!(has(&g, "not a step"));
}

#[test]
fn rejects_cel_reading_a_hyphenated_id_when_the_base_is_a_step() {
    // The designer names the first agent `agent` and the second `agent-2`.
    // `agent-2.verdict` parses as `agent - 2.verdict`: `agent` names a real
    // step, so the unknown-variable check misses it; the leftover `.verdict`
    // on the literal 2 must still be rejected.
    let g = graph(json!({
        "start": "agent",
        "nodes": [
            {"id": "agent", "name": "agent", "kind": "agent",
             "contract": {"objective": "Do it"}, "outputs": [{"name": "verdict"}]},
            {"id": "agent-2", "name": "agent-2", "kind": "agent",
             "contract": {"objective": "Do it"}, "outputs": [{"name": "verdict"}]},
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("agent", "agent-2"),
            edge("agent-2", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "agent-2.verdict == \"changes\""},
            edge("c", "other")
        ]
    }));
    assert!(has(&g, "of a literal"));
}

#[test]
fn accepts_cel_reading_a_hyphenated_id_through_the_steps_map() {
    // The steps map is the documented way to read a hyphenated id, and must
    // not trip the literal-access check.
    let g = graph(json!({
        "start": "agent",
        "nodes": [
            {"id": "agent", "name": "agent", "kind": "agent",
             "contract": {"objective": "Do it"}, "outputs": [{"name": "verdict"}]},
            {"id": "agent-2", "name": "agent-2", "kind": "agent",
             "contract": {"objective": "Do it"}, "outputs": [{"name": "verdict"}]},
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("agent", "agent-2"),
            edge("agent-2", "c"),
            {"id": "c1", "from": "c", "to": "done",
             "cel": "steps[\"agent-2\"].verdict == \"changes\""},
            edge("c", "other")
        ]
    }));
    assert_eq!(messages(&g), Vec::<String>::new());
}

#[test]
fn rejects_cel_calling_a_function_the_build_omits() {
    // `timestamp` needs the cel crate's `chrono` feature, which is off: it
    // parses but has no runtime overload, so it is caught at publish.
    let g = graph(json!({
        "start": "agent-1",
        "nodes": [
            agent("agent-1"),
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("agent-1", "c"),
            {"id": "c1", "from": "c", "to": "done",
             "cel": "timestamp(\"2020-01-01T00:00:00Z\") < timestamp(\"2021-01-01T00:00:00Z\")"},
            edge("c", "other")
        ]
    }));
    assert!(has(&g, "does not provide"));
}

#[test]
fn accepts_cel_calling_matches() {
    // `matches` is on (the `regex` feature), so it must not be rejected.
    let g = graph(json!({
        "start": "review",
        "nodes": [
            {"id": "review", "name": "review", "kind": "agent",
             "contract": {"objective": "Do it"}, "outputs": [{"name": "verdict"}]},
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("review", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "review.verdict.matches(\"^ch\")"},
            edge("c", "other")
        ]
    }));
    assert_eq!(messages(&g), Vec::<String>::new());
}

#[test]
fn rejects_cel_calling_an_unknown_function() {
    // `sizee` is a typo. It compiles but the runtime registers no such
    // function, so it is rejected at publish, not left to fail at run time.
    let g = graph(json!({
        "start": "review",
        "nodes": [
            {"id": "review", "name": "review", "kind": "agent",
             "contract": {"objective": "Do it"}, "outputs": [{"name": "items"}]},
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("review", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "sizee(review.items) > 1"},
            edge("c", "other")
        ]
    }));
    assert!(has(&g, "does not provide"));
}

#[test]
fn accepts_cel_operators_and_stdlib_functions() {
    // Operators (==, &&, ||, ?:, in, arithmetic, index) and real stdlib
    // functions (size) must not be mistaken for unknown functions.
    let g = graph(json!({
        "start": "review",
        "nodes": [
            {"id": "review", "name": "review", "kind": "agent",
             "contract": {"objective": "Do it"},
             "outputs": [{"name": "items"}, {"name": "verdict"}]},
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("review", "c"),
            {"id": "c1", "from": "c", "to": "done",
             "cel": "size(review.items) > 0 && (review.verdict == \"ok\" || \"x\" in review.items) ? true : false"},
            edge("c", "other")
        ]
    }));
    assert_eq!(messages(&g), Vec::<String>::new());
}

#[test]
fn rejects_cel_steps_dot_form_with_an_unknown_id() {
    // `steps.reveiw` resolves at run time with a correct id, so authors write
    // it; a misspelled id must be rejected like the index form.
    let g = graph(json!({
        "start": "review",
        "nodes": [
            agent("review"),
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("review", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "steps.reveiw.verdict == \"ok\""},
            edge("c", "other")
        ]
    }));
    assert!(has(&g, "not a step"));
}

#[test]
fn accepts_cel_steps_dot_form_with_a_known_id() {
    let g = graph(json!({
        "start": "review",
        "nodes": [
            {"id": "review", "name": "review", "kind": "agent",
             "contract": {"objective": "Do it"}, "outputs": [{"name": "verdict"}]},
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("review", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "steps.review.verdict == \"ok\""},
            edge("c", "other")
        ]
    }));
    assert_eq!(messages(&g), Vec::<String>::new());
}

#[test]
fn rejects_cel_steps_dot_form_with_an_unreported_field() {
    let g = graph(json!({
        "start": "review",
        "nodes": [
            {"id": "review", "name": "review", "kind": "agent",
             "contract": {"objective": "Do it"}, "outputs": [{"name": "verdict"}]},
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("review", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "steps.review.nope == \"ok\""},
            edge("c", "other")
        ]
    }));
    assert!(has(&g, "Nothing reports review.nope"));
}

#[test]
fn accepts_cel_type_names_and_comprehension_variables() {
    // `list` is a type name, not a step; a comprehension variable may share a
    // step's id (`review`). Neither is a bad step reference.
    let g = graph(json!({
        "start": "review",
        "nodes": [
            {"id": "review", "name": "review", "kind": "agent",
             "contract": {"objective": "Do it"}, "outputs": [{"name": "items"}]},
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("review", "c"),
            {"id": "c1", "from": "c", "to": "done",
             "cel": "type(steps[\"review\"].items) == list && [{\"ok\": true}].exists(review, review.ok)"},
            edge("c", "other")
        ]
    }));
    assert_eq!(messages(&g), Vec::<String>::new());
}

#[test]
fn rejects_cel_steps_index_with_an_unknown_id() {
    let g = graph(json!({
        "start": "agent-1",
        "nodes": [
            agent("agent-1"),
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("agent-1", "c"),
            {"id": "c1", "from": "c", "to": "done",
             "cel": "steps[\"nope\"].outcome == \"completed\""},
            edge("c", "other")
        ]
    }));
    assert!(has(&g, "not a step"));
}

#[test]
fn rejects_cel_reading_an_unreported_field() {
    let g = graph(json!({
        "start": "review",
        "nodes": [
            agent("review"),
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("review", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "review.verdict == \"approve\""},
            edge("c", "other")
        ]
    }));
    assert!(has(&g, "Nothing reports review.verdict"));
}

#[test]
fn rejects_a_node_named_steps_when_cel_is_used() {
    let g = graph(json!({
        "start": "a",
        "nodes": [
            agent("a"),
            agent("steps"),
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("a", "steps"),
            edge("steps", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "a.outcome == \"completed\""},
            edge("c", "other")
        ]
    }));
    assert!(has(&g, "clashes with the step outputs map"));
}

#[test]
fn rejects_a_node_with_a_cel_keyword_id_when_cel_is_used() {
    let g = graph(json!({
        "start": "a",
        "nodes": [
            agent("a"),
            agent("true"),
            {"id": "c", "name": "c", "kind": "condition"},
            end("done"),
            end("other")
        ],
        "edges": [
            edge("a", "true"),
            edge("true", "c"),
            {"id": "c1", "from": "c", "to": "done", "cel": "a.outcome == \"completed\""},
            edge("c", "other")
        ]
    }));
    assert!(has(&g, "is a CEL keyword"));
}

#[test]
fn allows_a_node_named_steps_without_cel() {
    let g = graph(json!({
        "start": "a",
        "nodes": [agent("a"), agent("steps"), end("done")],
        "edges": [edge("a", "steps"), edge("steps", "done")]
    }));
    assert_eq!(messages(&g), Vec::<String>::new());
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
fn work_can_be_handed_back_to_an_implement_step() {
    let implement = json!({"id": "i", "name": "i", "kind": "system", "action": "implement"});
    let g = graph(json!({
        "start": "i",
        "nodes": [implement, agent("review"), end("done")],
        "edges": [
            edge("i", "review"), edge("review", "done"),
            {"id": "back", "from": "review", "to": "i", "on": "handover"}
        ]
    }));
    assert!(!has(&g, "handed"), "{:?}", messages(&g));
}

#[test]
fn a_contract_that_says_nothing_is_not_stored() {
    let stored = |contract: Value| {
        let step = json!({"id": "s", "name": "s", "kind": "system", "action": "implement",
                          "contract": contract});
        let g = graph(json!({"start": "s", "nodes": [step], "edges": []}));
        serde_json::to_value(g).unwrap()["nodes"][0]
            .get("contract")
            .cloned()
    };
    assert_eq!(stored(json!({"scope": " ", "criteria": [""]})), None);
    assert!(stored(json!({"criteria": ["It is fast"]})).is_some());
}

#[test]
fn only_an_implement_step_has_a_contract() {
    let with = |action: &str, scope: &str| {
        let step = json!({"id": "s", "name": "s", "kind": "system", "action": action,
                          "contract": {"scope": scope}});
        let nodes = json!([step, end("done")]);
        graph(json!({"start": "s", "nodes": nodes, "edges": [edge("s", "done")]}))
    };
    let refused = "Only an implement step";
    assert!(has(&with("run_checks", "Only the parser"), refused));
    assert!(!has(&with("implement", "Only the parser"), refused));
    // A blank one is not stored, so it is not a problem either.
    assert!(!has(&with("run_checks", " "), refused));
}

fn system(id: &str, action: &str) -> Value {
    json!({"id": id, "name": id, "kind": "system", "action": action, "max_visits": 3})
}

/// The steps `nodes` one after the other, and an end.
fn line(nodes: &[Value]) -> Graph {
    let mut nodes = nodes.to_vec();
    nodes.push(end("done"));
    let id = |n: &Value| n["id"].as_str().unwrap().to_owned();
    let pairs = nodes.windows(2);
    let edges: Vec<Value> = pairs.map(|p| edge(&id(&p[0]), &id(&p[1]))).collect();
    graph(json!({"start": nodes[0]["id"], "nodes": nodes, "edges": edges}))
}

#[test]
fn a_workflow_that_reviews_changes_nothing() {
    let (review, post) = (system("r", "review"), system("p", "post_review"));
    let good = line(&[review.clone(), system("r2", "review"), post.clone()]);
    assert_eq!(messages(&good), Vec::<String>::new());
    assert!(good.only_reviews());
    for other in [agent("a"), system("a", "publish"), system("a", "analyze")] {
        let mixed = line(&[review.clone(), other, post.clone()]);
        assert!(has(&mixed, "cannot have this step"));
        assert!(!mixed.only_reviews() && !mixed.only_analyzes());
    }
}

#[test]
fn a_post_needs_a_review_on_every_way_to_it() {
    let (review, post) = (system("r", "review"), system("p", "post_review"));
    let missing = "Put a review step";
    assert!(has(&line(std::slice::from_ref(&post)), missing));
    let again = system("p2", "post_review");
    assert!(has(&line(&[review.clone(), post.clone(), again]), missing));
    let stale = line(&[review.clone(), system("w", "await_review"), post.clone()]);
    assert!(has(&stale, missing), "newer commits came");
    let mut failed = edge("r2", "p");
    failed["on"] = json!("failed");
    failed["id"] = json!("failed");
    let mut two = line(&[review.clone(), system("r2", "review"), post.clone()]);
    two.edges
        .push(serde_json::from_value(failed.clone()).unwrap());
    assert!(!has(&two, missing), "the first step's review is posted");
    two.start = "r2".into();
    assert!(has(&two, missing));
    let around = graph(json!({
        "start": "c",
        "nodes": [{"id": "c", "name": "c", "kind": "condition"}, review, post, end("done")],
        "edges": [{"id": "e", "from": "c", "to": "r",
                   "when": {"test": {"path": "p.round", "op": "eq", "value": 1}}},
                  edge("c", "p"), edge("r", "p"), edge("p", "done")]
    }));
    assert!(has(&around, missing));
}

#[test]
fn only_a_review_step_names_a_known_reviewer() {
    let with = |action: &str, agent: &str| {
        let mut step = system("s", action);
        step["agent"] = json!(agent);
        line(&[step])
    };
    assert!(has(&with("run_checks", "claude"), "Only a review step"));
    assert!(has(&with("review", "nobody"), "No runtime or profile"));
    assert_eq!(messages(&with("review", "claude")), Vec::<String>::new());
    let stored = |agent| serde_json::to_value(with("review", agent)).unwrap();
    assert!(stored("")["nodes"][0].get("agent").is_none());
}

#[test]
fn a_workflow_for_failed_builds_has_no_issue_to_analyze() {
    let (retry, mut report) = (system("t", "retry_build"), system("b", "report_build"));
    report["labels"] = json!(["ci"]);
    let good = line(&[retry.clone(), report.clone()]);
    assert_eq!(messages(&good), Vec::<String>::new());
    let mixed = line(&[retry.clone(), system("a", "analyze")]);
    assert!(has(&mixed, "failed builds cannot have this step"));
    report["labels"] = json!([" "]);
    assert!(has(&line(&[report]), "A label needs a name"));
    let mut labelled = retry;
    labelled["labels"] = json!(["ci"]);
    assert!(has(
        &line(&[labelled]),
        "Only a report build step has labels"
    ));
}

fn plugin(config: &Value) -> Graph {
    let plan = json!({"id": "plan", "name": "plan", "kind": "agent",
                      "contract": {"objective": "Plan it"}, "outputs": [{"name": "risk"}]});
    let tell = json!({"id": "tell", "name": "tell", "kind": "plugin", "plugin": "slack-message",
                      "version": "1.0.0", "digest": "sha256:0", "config": config,
                      "outputs": [{"name": "message"}]});
    let sent = json!({"id": "sent", "name": "sent", "kind": "condition"});
    let mut found = edge("sent", "done");
    found["when"] = json!({"test": {"path": "tell.message", "op": "exists"}});
    let mut otherwise = edge("sent", "gone");
    otherwise["id"] = json!("otherwise");
    graph(json!({
        "start": "plan",
        "nodes": [plan, tell, sent, end("done"), end("gone")],
        "edges": [edge("plan", "tell"), edge("tell", "sent"), found, otherwise]
    }))
}

fn with_plugins(g: &Graph, problems: &[&str]) -> Vec<String> {
    let plugin = |_: &PluginStep| problems.iter().map(|&p| p.to_owned()).collect();
    let known = Known {
        plugin: &plugin,
        ..Known::agents(&|_| true)
    };
    validate(g, &known).into_iter().map(|i| i.message).collect()
}

#[test]
fn a_plugin_step_reads_and_reports_outputs() {
    let g = plugin(&json!({"text": "{{ticket.title}}: {{plan.risk}} risk"}));
    assert_eq!(with_plugins(&g, &[]), Vec::<String>::new());
    assert_eq!(
        with_plugins(&g, &["It is turned off."]),
        ["It is turned off."]
    );
    // Without the plugins of a daemon there are none.
    assert!(has(&g, "No plugin slack-message."));
}

#[test]
fn a_plugin_step_reads_only_what_exists() {
    for name in [
        "plan.nothing",
        "nobody.risk",
        "ticket.secret",
        "plan.outcome",
        "sent.outcome",
    ] {
        let g = plugin(&json!({"text": format!("{{{{{name}}}}}")}));
        let all = with_plugins(&g, &[]);
        assert!(all.iter().any(|m| m.contains(name)), "{name}: {all:?}");
    }
}

#[test]
fn a_plugin_step_reads_only_steps_that_ran_before_it() {
    let refused = |g: &Graph, why: &str| with_plugins(g, &[]).iter().any(|m| m.contains(why));
    let late = "does not always run before";
    assert!(refused(&plugin(&json!({"text": "{{tell.message}}"})), late));
    let mut g = plugin(&json!({"text": "{{plan.risk}}"}));
    assert!(!refused(&g, late));
    g.start = "tell".into();
    assert!(refused(&g, late));
    let g = plugin(&json!({"text": "{{ticket.title}}"}));
    assert!(!refused(&g, "has the id ticket"));
    let named = serde_json::to_string(&g)
        .unwrap()
        .replace("\"plan\"", "\"ticket\"");
    assert!(refused(
        &serde_json::from_str(&named).unwrap(),
        "has the id ticket"
    ));
}

#[test]
fn a_plugin_step_reads_the_branches_that_met_before_it() {
    let agent = |id: &str| {
        json!({"id": id, "name": id, "kind": "agent",
        "contract": {"objective": "x"}, "outputs": [{"name": "o"}]})
    };
    let tell = |id: &str, reads: &str| {
        json!({"id": id, "name": id, "kind": "plugin", "plugin": "p",
        "version": "1.0.0", "digest": "sha256:0", "config": {"text": reads}})
    };
    let node = |id: &str, kind: &str| json!({"id": id, "name": id, "kind": kind});
    let run = |after: &str, inside: &str| {
        let g = graph(json!({
            "start": "split",
            "nodes": [node("split", "fork"), agent("a"), tell("b", inside), node("meet", "join"),
                      tell("after", after), end("done")],
            "edges": [edge("split", "a"), edge("split", "b"), edge("a", "meet"),
                      edge("b", "meet"), edge("meet", "after"), edge("after", "done")]
        }));
        let all = with_plugins(&g, &[]);
        all.iter().any(|m| m.contains("does not always run before"))
    };
    assert!(!run("{{a.o}}", "x"));
    assert!(run("x", "{{a.o}}"), "the other branch");
}

#[test]
fn a_plugin_step_has_a_time_limit() {
    let mut g = plugin(&json!({}));
    let NodeKind::Plugin(p) = &mut g.nodes[1].kind else {
        unreachable!("the second step is the plugin");
    };
    p.timeout_seconds = 0;
    p.max_visits = Some(0);
    let all = with_plugins(&g, &[]);
    assert!(
        all.iter().any(|m| m.contains("1 to 600 seconds")),
        "{all:?}"
    );
    assert!(all.iter().any(|m| m.contains("one visit")), "{all:?}");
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
