use super::*;
use serde_json::{Value, json};

fn graph(v: Value) -> Graph {
    serde_json::from_value(v).unwrap()
}

fn agent(id: &str, extra: &Value) -> Value {
    let mut node =
        json!({"id": id, "name": id, "kind": "agent", "contract": {"objective": "Do it"}});
    if let (Some(n), Some(e)) = (node.as_object_mut(), extra.as_object()) {
        n.extend(e.clone());
    }
    node
}

fn end(id: &str, result: &str) -> Value {
    json!({"id": id, "name": id, "kind": "terminal", "result": result})
}

fn edge(from: &str, to: &str) -> Value {
    json!({"id": format!("{from}-{to}"), "from": from, "to": to})
}

/// A tiny store: applies each advance and gives created steps ids.
struct Run {
    graph: Graph,
    steps: Vec<Step>,
    finished: Option<(RunStatus, Option<String>)>,
    suspended: bool,
}

impl Run {
    fn new(graph: Graph) -> Self {
        let mut run = Self {
            graph,
            steps: Vec::new(),
            finished: None,
            suspended: false,
        };
        let adv = start(&run.graph);
        run.apply(adv);
        run
    }

    fn apply(&mut self, adv: Advance) {
        for c in adv.create {
            let id = i64::try_from(self.steps.len()).unwrap() + 1;
            self.steps.push(Step {
                id,
                node: c.node,
                visit: c.visit,
                attempt: c.attempt,
                status: c.status,
                outcome: c.outcome,
                from_step: c.from_step,
            });
        }
        for (id, status, outcome) in adv.update {
            let s = self.steps.iter_mut().find(|s| s.id == id).unwrap();
            s.status = status;
            s.outcome = Some(outcome);
        }
        for id in adv.cancel {
            self.steps.iter_mut().find(|s| s.id == id).unwrap().status = StepStatus::Cancelled;
        }
        self.finished = self.finished.clone().or(adv.finish);
        self.suspended = adv.suspend;
    }

    /// End the oldest pending or waiting step of `node` with `outcome`.
    fn end(&mut self, node: &str, outcome: Outcome) {
        let index = self
            .steps
            .iter()
            .position(|s| {
                s.node == node && matches!(s.status, StepStatus::Pending | StepStatus::Waiting)
            })
            .expect("an active step of the node");
        let step = &mut self.steps[index];
        step.status = if outcome.kind == OutcomeKind::Failed {
            StepStatus::Failed
        } else {
            StepStatus::Done
        };
        step.outcome = Some(outcome);
        let step = step.clone();
        let adv = advance(&self.graph, &self.steps, &step);
        self.apply(adv);
    }

    fn active(&self) -> Vec<&str> {
        self.steps
            .iter()
            .filter(|s| s.status.is_active())
            .map(|s| s.node.as_str())
            .collect()
    }
}

fn completed(outputs: &Value) -> Outcome {
    Outcome {
        outputs: outputs.as_object().cloned().unwrap_or_default(),
        ..Outcome::of(OutcomeKind::Completed)
    }
}

#[test]
fn walks_a_line_to_its_end() {
    let mut run = Run::new(graph(json!({
        "start": "a",
        "nodes": [agent("a", &json!({})), agent("b", &json!({})), end("done", "success")],
        "edges": [edge("a", "b"), edge("b", "done")]
    })));
    assert_eq!(run.active(), ["a"]);
    assert_eq!(eligible(&run.steps).len(), 1);
    run.end("a", completed(&json!({})));
    assert_eq!(run.active(), ["b"]);
    assert_eq!(run.steps[1].from_step, Some(1));
    run.end("b", completed(&json!({})));
    assert_eq!(run.finished, Some((RunStatus::Succeeded, None)));
    assert!(run.active().is_empty());
}

fn branching() -> Graph {
    graph(json!({
        "start": "review",
        "nodes": [
            agent("review", &json!({"outputs": [{"name": "verdict"}]})),
            {"id": "ok", "name": "ok?", "kind": "condition"},
            agent("fix", &json!({"max_visits": 2})),
            end("done", "success")
        ],
        "edges": [
            edge("review", "ok"),
            {"id": "bad", "from": "ok", "to": "fix",
             "when": {"test": {"path": "review.verdict", "op": "eq", "value": "changes"}}},
            edge("ok", "done"),
            edge("fix", "review")
        ]
    }))
}

#[test]
fn a_condition_branches_on_outputs_and_a_loop_stops_at_its_limit() {
    let mut run = Run::new(branching());
    run.end("review", completed(&json!({"verdict": "Changes"})));
    assert_eq!(run.active(), ["fix"]);
    let cond = run.steps.iter().find(|s| s.node == "ok").unwrap();
    assert_eq!(cond.outcome.as_ref().unwrap().outputs["edge"], "bad");
    run.end("fix", completed(&json!({})));
    run.end("review", completed(&json!({"verdict": "changes"})));
    run.end("fix", completed(&json!({})));
    assert_eq!(run.steps.iter().filter(|s| s.node == "fix").count(), 2);
    run.end("review", completed(&json!({"verdict": "changes"})));
    let (status, why) = run.finished.clone().unwrap();
    assert_eq!(status, RunStatus::Failed);
    assert!(why.unwrap().contains("its limit"));
}

#[test]
fn the_default_branch_applies_when_no_condition_holds() {
    let mut run = Run::new(branching());
    run.end("review", completed(&json!({"verdict": "approve"})));
    assert_eq!(run.finished, Some((RunStatus::Succeeded, None)));
}

#[test]
fn retries_a_failed_step_then_takes_its_failed_edge() {
    let mut run = Run::new(graph(json!({
        "start": "a",
        "nodes": [agent("a", &json!({"max_attempts": 2})), end("done", "success"), end("broken", "failure")],
        "edges": [edge("a", "done"), {"id": "f", "from": "a", "to": "broken", "on": "failed"}]
    })));
    run.end("a", Outcome::failed("tests do not build"));
    let retry = run.steps.last().unwrap();
    assert_eq!(
        (retry.node.as_str(), retry.visit, retry.attempt),
        ("a", 1, 2)
    );
    run.end("a", Outcome::failed("still"));
    assert_eq!(run.finished, Some((RunStatus::Failed, None)));
}

#[test]
fn a_failure_or_a_block_without_an_edge_suspends() {
    for outcome in [Outcome::failed("no way"), Outcome::of(OutcomeKind::Blocked)] {
        let mut run = Run::new(graph(json!({
            "start": "a",
            "nodes": [agent("a", &json!({})), end("done", "success")],
            "edges": [edge("a", "done")]
        })));
        run.end("a", outcome);
        assert!(run.suspended);
        assert!(run.finished.is_none());
    }
}

#[test]
fn a_handover_follows_only_its_declared_target() {
    let mut run = Run::new(graph(json!({
        "start": "a",
        "nodes": [agent("a", &json!({})), agent("sec", &json!({})), agent("qa", &json!({})), end("done", "success")],
        "edges": [
            edge("a", "done"), edge("sec", "done"), edge("qa", "done"),
            {"id": "h1", "from": "a", "to": "sec", "on": "handover"},
            {"id": "h2", "from": "a", "to": "qa", "on": "handover"}
        ]
    })));
    let handover = Outcome {
        handover: Some(Handover {
            to: "qa".into(),
            reason: "needs tests".into(),
            context: "the parser changed".into(),
        }),
        ..Outcome::of(OutcomeKind::Handover)
    };
    run.end("a", handover);
    assert_eq!(run.active(), ["qa"]);
    assert_eq!(run.steps.last().unwrap().from_step, Some(1));
}

fn parallel(policy: &str) -> Graph {
    graph(json!({
        "start": "f",
        "nodes": [
            {"id": "f", "name": "f", "kind": "fork"},
            agent("a", &json!({})), agent("b", &json!({})),
            {"id": "j", "name": "j", "kind": "join", "policy": policy},
            end("done", "success")
        ],
        "edges": [edge("f", "a"), edge("f", "b"), edge("a", "j"), edge("b", "j"), edge("j", "done")]
    }))
}

#[test]
fn a_join_waits_for_every_branch() {
    let mut run = Run::new(parallel("all"));
    assert_eq!(run.active(), ["a", "b"]);
    run.end("b", completed(&json!({})));
    assert_eq!(run.active(), ["a", "j"]);
    assert!(run.finished.is_none());
    run.end("a", completed(&json!({})));
    assert_eq!(run.finished, Some((RunStatus::Succeeded, None)));
    assert_eq!(run.steps.iter().filter(|s| s.node == "j").count(), 1);
}

#[test]
fn a_join_on_any_cancels_the_other_branches() {
    let mut run = Run::new(parallel("any"));
    run.end("a", completed(&json!({})));
    assert_eq!(run.finished, Some((RunStatus::Succeeded, None)));
    let b = run.steps.iter().find(|s| s.node == "b").unwrap();
    assert_eq!(b.status, StepStatus::Cancelled);
}

fn cel_branching() -> Graph {
    graph(json!({
        "start": "review",
        "nodes": [
            agent("review", &json!({"outputs": [{"name": "verdict"}]})),
            {"id": "ok", "name": "ok?", "kind": "condition"},
            agent("fix", &json!({"max_visits": 2})),
            end("done", "success")
        ],
        "edges": [
            edge("review", "ok"),
            {"id": "bad", "from": "ok", "to": "fix",
             "cel": "review.verdict == \"changes\""},
            edge("ok", "done"),
            edge("fix", "review")
        ]
    }))
}

#[test]
fn a_cel_condition_branches_on_outputs() {
    let mut run = Run::new(cel_branching());
    run.end("review", completed(&json!({"verdict": "changes"})));
    assert_eq!(run.active(), ["fix"]);
    let cond = run.steps.iter().find(|s| s.node == "ok").unwrap();
    assert_eq!(cond.outcome.as_ref().unwrap().outputs["edge"], "bad");
}

#[test]
fn cel_default_branch_applies_when_no_condition_holds() {
    let mut run = Run::new(cel_branching());
    run.end("review", completed(&json!({"verdict": "approve"})));
    assert_eq!(run.finished, Some((RunStatus::Succeeded, None)));
}

#[test]
fn cel_can_use_string_functions_and_comparisons() {
    let g = graph(json!({
        "start": "check",
        "nodes": [
            agent("check", &json!({"outputs": [{"name": "score"}]})),
            {"id": "cond", "name": "cond", "kind": "condition"},
            end("good", "success"),
            end("bad", "failure")
        ],
        "edges": [
            edge("check", "cond"),
            {"id": "high", "from": "cond", "to": "good", "cel": "check.score > 7"},
            edge("cond", "bad")
        ]
    }));
    let mut run = Run::new(g);
    run.end("check", completed(&json!({"score": 9})));
    assert_eq!(run.finished, Some((RunStatus::Succeeded, None)));
}

#[test]
fn cel_matches_uses_the_regex_feature() {
    let g = graph(json!({
        "start": "check",
        "nodes": [
            agent("check", &json!({"outputs": [{"name": "verdict"}]})),
            {"id": "cond", "name": "cond", "kind": "condition"},
            end("good", "success"),
            end("bad", "failure")
        ],
        "edges": [
            edge("check", "cond"),
            {"id": "m", "from": "cond", "to": "good", "cel": "check.verdict.matches(\"^ch\")"},
            edge("cond", "bad")
        ]
    }));
    let mut run = Run::new(g);
    run.end("check", completed(&json!({"verdict": "changes"})));
    // `matches` needs the cel crate's `regex` feature. Without it this would
    // be a runtime error, and the default (failure) edge would be taken.
    assert_eq!(run.finished, Some((RunStatus::Succeeded, None)));
}

#[test]
fn cel_uses_latest_visit_when_a_node_completes_twice() {
    let mut run = Run::new(cel_branching());
    // First visit: review requests changes → goes to fix.
    run.end("review", completed(&json!({"verdict": "changes"})));
    assert_eq!(run.active(), ["fix"]);
    // Fix completes → loops back to review.
    run.end("fix", completed(&json!({})));
    assert_eq!(run.active(), ["review"]);
    // Second visit: review approves → the CEL condition must read the
    // latest "verdict", not the stale first-visit value.
    run.end("review", completed(&json!({"verdict": "approve"})));
    assert_eq!(run.finished, Some((RunStatus::Succeeded, None)));
}

#[test]
fn cel_runtime_error_is_recorded_and_takes_the_default() {
    let g = graph(json!({
        "start": "check",
        "nodes": [
            agent("check", &json!({"outputs": [{"name": "score"}]})),
            {"id": "cond", "name": "cond", "kind": "condition"},
            end("good", "success"),
            end("bad", "failure")
        ],
        "edges": [
            edge("check", "cond"),
            {"id": "high", "from": "cond", "to": "good", "cel": "check.score > 7"},
            edge("cond", "bad")
        ]
    }));
    let mut run = Run::new(g);
    // Contract: a CEL evaluation error is NOT logically `false`. `score` is a
    // string, so `> 7` errors at run time; the conditional edge is skipped,
    // the error is recorded as `cel_error`, and the default edge is taken and
    // followed to its end. Because the default edge is chosen on error, it
    // must be the deliberately safe branch for the condition's purpose.
    run.end("check", completed(&json!({"score": "9"})));
    let cond = run.steps.iter().find(|s| s.node == "cond").unwrap();
    let outputs = &cond.outcome.as_ref().unwrap().outputs;
    assert_eq!(outputs["edge"], "cond-bad");
    assert!(outputs.get("cel_error").is_some());
    // The run actually advanced down the default edge to its terminal.
    assert_eq!(run.finished, Some((RunStatus::Failed, None)));
}

#[test]
fn cel_integer_outputs_work_in_arithmetic() {
    let g = graph(json!({
        "start": "check",
        "nodes": [
            agent("check", &json!({"outputs": [{"name": "passed"}, {"name": "total"}]})),
            {"id": "cond", "name": "cond", "kind": "condition"},
            end("good", "success"),
            end("bad", "failure")
        ],
        "edges": [
            edge("check", "cond"),
            {"id": "low", "from": "cond", "to": "bad",
             "cel": "check.passed * 100 / check.total < 90"},
            edge("cond", "good")
        ]
    }));
    let mut run = Run::new(g);
    // 80 * 100 / 100 = 80 < 90, so the conditional (bad) edge is taken. Integer
    // outputs reach CEL as `int`, so arithmetic with int literals works; as
    // `uint` (the old behaviour) this errored at run time and took the default.
    run.end("check", completed(&json!({"passed": 80, "total": 100})));
    let cond = run.steps.iter().find(|s| s.node == "cond").unwrap();
    let outputs = &cond.outcome.as_ref().unwrap().outputs;
    assert_eq!(outputs["edge"], "low");
    assert!(outputs.get("cel_error").is_none());
    assert_eq!(run.finished, Some((RunStatus::Failed, None)));
}

#[test]
fn cel_iteration_budget_caps_a_huge_comprehension() {
    // A list long enough that a nested comprehension runs past
    // CEL_MAX_ITERATIONS (1_010 * 1_010 > 1_000_000).
    let items: Vec<i64> = (0..1_010).collect();
    let g = graph(json!({
        "start": "check",
        "nodes": [
            agent("check", &json!({"outputs": [{"name": "items"}]})),
            {"id": "cond", "name": "cond", "kind": "condition"},
            end("good", "success"),
            end("bad", "failure")
        ],
        "edges": [
            edge("check", "cond"),
            {"id": "hit", "from": "cond", "to": "good",
             "cel": "check.items.exists(i, check.items.exists(j, i == j && false))"},
            edge("cond", "bad")
        ]
    }));
    let mut run = Run::new(g);
    run.end("check", completed(&json!({"items": items})));
    // Over budget is an evaluation error: recorded as cel_error, default taken.
    let cond = run.steps.iter().find(|s| s.node == "cond").unwrap();
    let outputs = &cond.outcome.as_ref().unwrap().outputs;
    assert_eq!(outputs["edge"], "cond-bad");
    assert!(outputs.get("cel_error").is_some());
}

#[test]
fn cel_steps_map_works_with_hyphenated_ids() {
    let g = graph(json!({
        "start": "agent-1",
        "nodes": [
            agent("agent-1", &json!({"outputs": [{"name": "verdict"}]})),
            {"id": "cond", "name": "cond", "kind": "condition"},
            end("done", "success"),
            end("other", "failure")
        ],
        "edges": [
            edge("agent-1", "cond"),
            {"id": "yes", "from": "cond", "to": "done",
             "cel": "steps[\"agent-1\"].verdict == \"approve\""},
            edge("cond", "other")
        ]
    }));
    let mut run = Run::new(g);
    run.end("agent-1", completed(&json!({"verdict": "approve"})));
    assert_eq!(run.finished, Some((RunStatus::Succeeded, None)));
}

#[test]
fn reads_the_latest_outputs_and_the_outcome() {
    let mut run = Run::new(branching());
    run.end("review", completed(&json!({"verdict": "changes"})));
    assert_eq!(
        lookup(&run.steps, "review", "verdict"),
        Some(json!("changes"))
    );
    assert_eq!(
        lookup(&run.steps, "review", "outcome"),
        Some(json!("completed"))
    );
    assert_eq!(lookup(&run.steps, "fix", "x"), None);
}
