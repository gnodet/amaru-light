//! Workflow runs end to end: the fake forge, the fake agent CLI, real git.

use super::*;
use crate::{
    actions,
    db::RunQuery,
    lifecycle::{poll_review, unblock},
    testing::Fake,
    ticket::Ticket,
    workflow::{
        builtin::DEFAULT_ID,
        records::{InterventionKind, Mapping, WorkflowSpec},
    },
};
use serde_json::{Value, json};

fn agent(id: &str, extra: &Value) -> Value {
    let mut node = json!({"id": id, "name": id, "kind": "agent",
                          "contract": {"objective": format!("Do {id}")}});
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

fn approval(id: &str) -> Value {
    json!({"id": id, "name": id, "kind": "human", "request": "approval", "prompt": "Ship it?"})
}

/// Publish `graph` as a new workflow of the project.
fn publish(fake: &Fake, graph: &Value) -> String {
    let graph: Graph = serde_json::from_value(graph.clone()).unwrap();
    let spec = WorkflowSpec {
        name: "Flow".into(),
        description: String::new(),
    };
    let flow = fake
        .svc
        .store
        .create_workflow("me/app", &spec, &graph)
        .unwrap();
    fake.svc.store.publish(&flow.id, 1).unwrap();
    flow.id
}

fn map(fake: &Fake, label: &str, workflow: &str) {
    let mapping = Mapping {
        label: label.into(),
        workflow_id: workflow.into(),
    };
    fake.svc.store.set_mappings("me/app", &[mapping]).unwrap();
}

/// Make `graph` the project's default workflow and drive issue #1.
async fn run_flow(fake: &Fake, graph: &Value) -> Ticket {
    let id = publish(fake, graph);
    map(fake, "", &id);
    fake.drive(fake.claim(1).await).await
}

fn runs(fake: &Fake, ticket: &Ticket) -> Vec<Run> {
    let query = RunQuery {
        ticket: Some(ticket.id),
        limit: 10,
        ..RunQuery::default()
    };
    fake.svc.store.runs(&query).unwrap().0
}

fn last_run(fake: &Fake, ticket: &Ticket) -> Run {
    runs(fake, ticket).remove(0)
}

fn steps(fake: &Fake, run: &Run) -> Vec<(String, StepStatus)> {
    let steps = fake.svc.store.steps(run.id).unwrap();
    steps.into_iter().map(|s| (s.node, s.status)).collect()
}

fn open_request(fake: &Fake, run: &Run) -> crate::workflow::records::Intervention {
    let mut open = fake
        .svc
        .store
        .interventions(None, Some(run.id), true)
        .unwrap();
    assert_eq!(open.len(), 1, "{open:?}");
    open.remove(0)
}

fn line() -> Value {
    json!({
        "start": "a",
        "nodes": [agent("a", &json!({})), end("done", "success")],
        "edges": [edge("a", "done")]
    })
}

#[tokio::test]
async fn the_default_workflow_runs_the_pipeline_to_the_merge() {
    let fake = Fake::new("").await;
    map(&fake, "", DEFAULT_ID);
    let ticket = fake.drive(fake.claim(1).await).await;
    assert_eq!(ticket.state, State::AwaitingReview);
    assert_eq!(ticket.pr_number, Some(100));
    assert!(fake.upstream_has("amaru/1-add-a-feature").await);
    assert!(fake.prompts()[0].contains("**Implement**"));
    let run = last_run(&fake, &ticket);
    assert_eq!((run.workflow_id.as_str(), run.version), (DEFAULT_ID, 1));
    let names: Vec<String> = steps(&fake, &run).into_iter().map(|s| s.0).collect();
    assert_eq!(
        names,
        [
            "implement",
            "run_checks",
            "self_review",
            "publish",
            "await_review"
        ]
    );
    assert_eq!(steps(&fake, &run)[4].1, StepStatus::Waiting);
    fake.forge.merge();
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    sync_run(&fake.svc, &ticket).unwrap();
    assert_eq!(ticket.state, State::Done);
    let run = fake.svc.store.run(run.id).unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Succeeded);
}

#[tokio::test]
async fn without_a_workflow_the_pipeline_runs_as_before() {
    let fake = Fake::new("").await;
    let ticket = fake.drive(fake.claim(1).await).await;
    assert_eq!(ticket.state, State::AwaitingReview);
    assert!(runs(&fake, &ticket).is_empty());
}

#[tokio::test]
async fn a_label_picks_the_workflow_and_a_run_keeps_its_version() {
    let fake = Fake::new("").await;
    let flow = json!({
        "start": "a",
        "nodes": [agent("a", &json!({})), approval("approve"), end("done", "success")],
        "edges": [edge("a", "approve"), edge("approve", "done")]
    });
    let id = publish(&fake, &flow);
    map(&fake, "flow", &id);
    fake.forge.update_issue(1, |i| i.labels.push("flow".into()));
    let ticket = fake.drive(fake.claim(1).await).await;
    assert_eq!(ticket.state, State::Blocked);
    assert!(ticket.reason.unwrap().contains("approval: Ship it?"));
    let graph: Graph = serde_json::from_value(line()).unwrap();
    fake.svc.store.save_draft(&id, &graph, &[], "v2").unwrap();
    fake.svc.store.publish(&id, 2).unwrap();
    let run = last_run(&fake, &fake.svc.store.get(1).unwrap().unwrap());
    let request = open_request(&fake, &run);
    assert_eq!(request.kind, InterventionKind::Approval);
    let ticket = answer(&fake.svc, request.id, &json!({"approved": true}), "me")
        .await
        .unwrap();
    let ticket = fake.drive(ticket).await;
    assert_eq!(ticket.state, State::Done);
    let run = fake.svc.store.run(run.id).unwrap().unwrap();
    assert_eq!((run.version, run.status), (1, RunStatus::Succeeded));
}

#[tokio::test]
async fn a_condition_branches_on_checked_outputs() {
    let fake = Fake::new("").await;
    let verdict = json!({"outputs": [{"name": "verdict", "type": "choice",
                                      "options": ["ok", "redo"], "required": true}]});
    let flow = json!({
        "start": "a",
        "nodes": [agent("a", &verdict), {"id": "check", "name": "Check", "kind": "condition"},
                  agent("fix", &json!({})), end("done", "success")],
        "edges": [edge("a", "check"), edge("check", "done"), edge("fix", "done"),
                  {"id": "redo", "from": "check", "to": "fix",
                   "when": {"test": {"path": "a.verdict", "op": "eq", "value": "redo"}}}]
    });
    fake.step_results(&[
        r#"{"contract":2,"outcome":"completed","summary":"Looked","outputs":{"verdict":"maybe"}}"#,
        r#"{"contract":2,"outcome":"completed","summary":"Looked","outputs":{"verdict":"redo"}}"#,
    ]);
    let ticket = run_flow(&fake, &flow).await;
    assert_eq!(ticket.state, State::Done);
    let prompts = fake.prompts();
    assert_eq!(prompts.len(), 3);
    assert!(prompts[1].contains("did not accept your step report"));
    assert!(prompts[1].contains("must be one of ok, redo"));
    assert!(prompts[2].contains("**fix**") && prompts[2].contains("- **a**: Looked"));
}

#[tokio::test]
async fn an_output_still_missing_after_the_challenges_fails_the_step() {
    let fake = Fake::new("").await;
    let flow = json!({
        "start": "a",
        "nodes": [agent("a", &json!({"outputs": [{"name": "size", "type": "number", "required": true}]})),
                  end("done", "success")],
        "edges": [edge("a", "done")]
    });
    let bare = r#"{"contract":2,"outcome":"completed","summary":"Did it"}"#;
    fake.step_results(&[bare, bare, bare]);
    let ticket = run_flow(&fake, &flow).await;
    assert_eq!(ticket.state, State::Blocked);
    assert_eq!(fake.prompts().len(), 3);
    assert!(
        ticket
            .reason
            .clone()
            .unwrap()
            .contains("result was not valid")
    );
    let run = last_run(&fake, &ticket);
    assert_eq!(run.status, RunStatus::Suspended);
    assert_eq!(open_request(&fake, &run).kind, InterventionKind::Unblock);
}

#[tokio::test]
async fn a_handover_goes_only_to_a_declared_step_with_its_context() {
    let fake = Fake::new("").await;
    let flow = json!({
        "start": "a",
        "nodes": [agent("a", &json!({})), agent("qa", &json!({})), end("done", "success")],
        "edges": [edge("a", "done"), edge("qa", "done"),
                  {"id": "h", "from": "a", "to": "qa", "on": "handover"}]
    });
    fake.step_results(&[
        r#"{"contract":2,"outcome":"handover","summary":"Not mine","handover":{"to":"nope"}}"#,
        r#"{"contract":2,"outcome":"handover","summary":"Not mine","handover":{"to":"qa","reason":"needs tests","context":"the parser changed"}}"#,
    ]);
    let ticket = run_flow(&fake, &flow).await;
    assert_eq!(ticket.state, State::Done);
    let prompts = fake.prompts();
    assert!(prompts[1].contains("\"nope\" is not a step it may hand over to"));
    assert!(prompts[2].contains("## Handed over to you"));
    assert!(prompts[2].contains("needs tests") && prompts[2].contains("the parser changed"));
    let run = last_run(&fake, &ticket);
    let qa = fake.svc.store.steps(run.id).unwrap().remove(1);
    assert_eq!((qa.node.as_str(), qa.from_step.is_some()), ("qa", true));
}

#[tokio::test]
async fn a_question_that_is_not_essential_is_posted_and_the_run_goes_on() {
    let fake = Fake::new("").await;
    fake.step_results(&[
        r#"{"contract":2,"outcome":"needs_input","summary":"Done","questions":[{"text":"Which color?","essential":false}]}"#,
    ]);
    let ticket = run_flow(&fake, &line()).await;
    assert_eq!(ticket.state, State::Done);
    let comments = fake.forge.state().comments.clone();
    assert!(comments.iter().any(|(_, c)| c.contains("- Which color?")));
}

#[tokio::test]
async fn an_essential_question_waits_for_its_answer() {
    let fake = Fake::new("").await;
    fake.step_results(&[
        r#"{"contract":2,"outcome":"needs_input","summary":"Unsure","questions":[{"text":"Which API?","essential":true}]}"#,
    ]);
    let ticket = run_flow(&fake, &line()).await;
    assert_eq!(ticket.state, State::Blocked);
    assert!(ticket.reason.unwrap().contains("Which API?"));
    let run = last_run(&fake, &fake.svc.store.get(1).unwrap().unwrap());
    let request = open_request(&fake, &run);
    assert_eq!(request.kind, InterventionKind::Question);
    let answered = json!({"answer": "Use v2"});
    let ticket = answer(&fake.svc, request.id, &answered, "me")
        .await
        .unwrap();
    let ticket = fake.drive(ticket).await;
    assert_eq!(ticket.state, State::Done);
    let last = fake.prompts().pop().unwrap();
    assert!(last.contains("## Answers from a person") && last.contains("Use v2"));
    let attempts: Vec<u32> = fake
        .svc
        .store
        .steps(run.id)
        .unwrap()
        .iter()
        .map(|s| s.attempt)
        .collect();
    assert_eq!(attempts[..2], [1, 2]);
}

#[tokio::test]
async fn unblocking_the_ticket_resumes_a_waiting_run() {
    let fake = Fake::new("").await;
    fake.step_results(&[
        r#"{"contract":2,"outcome":"blocked","summary":"Stuck","blocker":{"kind":"access","detail":"Add the token"}}"#,
    ]);
    let mut ticket = run_flow(&fake, &line()).await;
    assert_eq!(ticket.state, State::Blocked);
    assert!(ticket.reason.clone().unwrap().contains("Add the token"));
    unblock(&mut ticket);
    fake.svc.store.save(&ticket).unwrap();
    let ticket = fake.drive(ticket).await;
    assert_eq!(ticket.state, State::Done);
    let run = last_run(&fake, &ticket);
    assert_eq!(run.status, RunStatus::Succeeded);
    assert!(
        fake.svc
            .store
            .interventions(None, Some(run.id), true)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn retries_then_takes_the_failed_edge_and_a_new_run_recovers() {
    let fake = Fake::new("").await;
    let flow = json!({
        "start": "a",
        "nodes": [agent("a", &json!({"max_attempts": 2})), end("done", "success"), end("broken", "failure")],
        "edges": [edge("a", "done"), {"id": "f", "from": "a", "to": "broken", "on": "failed"}]
    });
    let failed = r#"{"contract":2,"outcome":"failed","summary":"Cannot build it"}"#;
    fake.step_results(&[failed, failed]);
    let mut ticket = run_flow(&fake, &flow).await;
    assert_eq!(ticket.state, State::Blocked);
    assert!(ticket.reason.clone().unwrap().contains("ended in failure"));
    let run = last_run(&fake, &ticket);
    assert_eq!(run.status, RunStatus::Failed);
    let attempts: Vec<(u32, StepStatus)> = fake
        .svc
        .store
        .steps(run.id)
        .unwrap()
        .iter()
        .filter(|s| s.node == "a")
        .map(|s| (s.attempt, s.status))
        .collect();
    assert_eq!(attempts, [(1, StepStatus::Failed), (2, StepStatus::Failed)]);
    unblock(&mut ticket);
    fake.svc.store.save(&ticket).unwrap();
    let ticket = fake.drive(ticket).await;
    assert_eq!(ticket.state, State::Done);
    assert_eq!(runs(&fake, &ticket).len(), 2);
}

fn approve_then_b() -> Value {
    json!({
        "start": "a",
        "nodes": [agent("a", &json!({})), approval("approve"), agent("b", &json!({})), end("done", "success")],
        "edges": [edge("a", "approve"), edge("approve", "b"), edge("b", "done")]
    })
}

#[tokio::test]
async fn cancelling_the_ticket_cancels_its_run() {
    let fake = Fake::new("").await;
    let ticket = run_flow(&fake, &approve_then_b()).await;
    assert_eq!(ticket.state, State::Blocked);
    let run = last_run(&fake, &ticket);
    actions::cancel(&fake.svc, ticket.id).unwrap();
    let run = fake.svc.store.run(run.id).unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Cancelled);
    assert!(
        fake.svc
            .store
            .interventions(None, Some(run.id), true)
            .unwrap()
            .is_empty()
    );
    let active = steps(&fake, &run)
        .into_iter()
        .filter(|s| s.1.is_active())
        .count();
    assert_eq!(active, 0);
}

#[tokio::test]
async fn a_restarted_daemon_runs_an_interrupted_step_again() {
    let fake = Fake::new("").await;
    let ticket = run_flow(&fake, &approve_then_b()).await;
    let run = last_run(&fake, &ticket);
    let request = open_request(&fake, &run);
    let ticket = answer(&fake.svc, request.id, &json!({"approved": true}), "me")
        .await
        .unwrap();
    // The daemon stopped while `b` ran.
    let b = fake
        .svc
        .store
        .steps(run.id)
        .unwrap()
        .into_iter()
        .find(|s| s.node == "b")
        .unwrap();
    assert!(fake.svc.store.begin_step(b.id, Some("claude")).unwrap());
    let ticket = fake.drive(ticket).await;
    assert_eq!(ticket.state, State::Done);
    let b_steps = steps(&fake, &run)
        .into_iter()
        .filter(|s| s.0 == "b")
        .count();
    assert_eq!(b_steps, 1);
}
