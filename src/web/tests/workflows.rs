//! The workflow API: definitions, versions, mappings, runs and requests.

use super::{call, delete, get, patch, post, put};
use crate::{testing::Fake, web::router};
use axum::{Router, http::StatusCode};
use serde_json::json;
use std::sync::Arc;

fn line(agent: &str) -> String {
    json!({"graph": {
        "start": "a",
        "nodes": [{"id": "a", "name": "A", "kind": "agent", "agent": agent,
                   "contract": {"objective": "Do it"}},
                  {"id": "done", "name": "Done", "kind": "terminal", "result": "success"}],
        "edges": [{"id": "a-done", "from": "a", "to": "done"}]
    }})
    .to_string()
}

fn gate() -> String {
    json!({"name": "Gate", "repo": "me/app", "graph": {
        "start": "approve",
        "nodes": [{"id": "approve", "name": "Approve", "kind": "human",
                   "request": "approval", "prompt": "Go?"},
                  {"id": "done", "name": "Done", "kind": "terminal", "result": "success"}],
        "edges": [{"id": "e", "from": "approve", "to": "done"}]
    }})
    .to_string()
}

async fn app() -> (Fake, Router) {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    (fake, app)
}

const DRAFT: &str = "/api/workflows/review-flow/draft";
const PUBLISH: &str = "/api/workflows/review-flow/versions/1/publish";

/// An app with the project's workflow `review-flow`, as a first draft.
async fn with_draft() -> (Fake, Router) {
    let (fake, app) = app().await;
    let body = r#"{"name":"Review flow","repo":"me/app"}"#;
    let (status, body) = call(&app, post("/api/workflows", body)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["workflow"]["id"], "review-flow");
    assert_eq!(body["version"]["issues"], json!([]));
    (fake, app)
}

#[tokio::test]
async fn publishes_only_a_draft_without_problems() {
    let (_fake, app) = with_draft().await;
    let broken = json!({"graph": {"start": "x", "nodes": [], "edges": []}});
    let (status, body) = call(&app, put(DRAFT, &broken.to_string())).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body["issues"].as_array().unwrap().is_empty());
    let (status, body) = call(&app, post(PUBLISH, "")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"].as_str().unwrap().contains("fix the workflow"));
    let (_, body) = call(&app, put(DRAFT, &line(""))).await;
    assert_eq!(body["issues"], json!([]));
    let (status, body) = call(&app, post(PUBLISH, "")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["published_at"].is_string());
}

#[tokio::test]
async fn checks_graphs_and_keeps_the_built_in_workflow() {
    let (_fake, app) = with_draft().await;
    let builtin = put("/api/workflows/default/draft", &line(""));
    assert_eq!(call(&app, builtin).await.0, StatusCode::CONFLICT);
    let check = post("/api/workflows/validate", &line("nobody"));
    assert_eq!(call(&app, check).await.1["valid"], false);
    let (_, list) = call(&app, get("/api/workflows?repo=me/app")).await;
    let list = list.as_array().unwrap();
    let ids: Vec<&str> = list.iter().filter_map(|w| w["id"].as_str()).collect();
    assert_eq!(
        ids,
        [
            "adopt",
            "builtin_analysis",
            "builtin_backport",
            "default",
            "builtin_fix_build",
            "builtin_report_and_fix_build",
            "builtin_report_build",
            "builtin_review",
            "review-flow"
        ]
    );
}

#[tokio::test]
async fn renames_and_archives_a_workflow_no_label_uses() {
    let (_fake, app) = with_draft().await;
    let rename = patch("/api/workflows/review-flow", r#"{"name":"Better flow"}"#);
    let (status, body) = call(&app, rename).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "Better flow");
    let (status, _) = call(&app, delete("/api/workflows/default")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(&app, delete("/api/workflows/review-flow")).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, get("/api/workflows/nope")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn maps_labels_to_workflows_of_known_projects() {
    let (_fake, app) = app().await;
    let mapping =
        r#"{"repo":"me/app","mappings":[{"item":"issue","label":"","workflow_id":"default"}]}"#;
    let (status, _) = call(&app, put("/api/projects/workflows", mapping)).await;
    assert_eq!(status, StatusCode::OK);
    let (_, mapped) = call(&app, get("/api/projects/workflows?repo=me/app")).await;
    assert_eq!(mapped[0]["workflow_id"], "default");
    let unknown = put(
        "/api/projects/workflows",
        r#"{"repo":"no/pe","mappings":[]}"#,
    );
    assert_eq!(
        call(&app, unknown).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

/// Start the Default workflow on issue #5; the run's and ticket's ids.
async fn start(app: &Router) -> (i64, i64) {
    let body = r#"{"issue":"me/app#5","workflow":"default"}"#;
    let (status, run) = call(app, post("/api/runs", body)).await;
    assert_eq!(status, StatusCode::CREATED, "{run}");
    (
        run["id"].as_i64().unwrap(),
        run["ticket_id"].as_i64().unwrap(),
    )
}

#[tokio::test]
async fn shows_a_run_with_its_graph_steps_and_events() {
    let (_fake, app) = app().await;
    let (id, ticket) = start(&app).await;
    let (_, list) = call(&app, get("/api/runs?repo=me/app&active=true")).await;
    assert_eq!(list["total"], 1);
    let (_, detail) = call(&app, get(&format!("/api/runs/{id}"))).await;
    assert_eq!(detail["graph"]["start"], "plan");
    let step = detail["steps"][0]["id"].as_i64().unwrap();
    let (_, step) = call(&app, get(&format!("/api/runs/{id}/steps/{step}"))).await;
    assert_eq!(step["attempts"].as_array().unwrap().len(), 1);
    let events = get(&format!("/api/tickets/{ticket}/events?run={id}"));
    assert_eq!(
        call(&app, events).await.1["events"][0]["kind"],
        "RUN_STARTED"
    );
    let (_, runs) = call(&app, get(&format!("/api/tickets/{ticket}/runs"))).await;
    assert_eq!(runs.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn cancels_a_run_once() {
    let (_fake, app) = app().await;
    let (id, _) = start(&app).await;
    let cancel = format!("/api/runs/{id}/cancel");
    let (status, body) = call(&app, post(&cancel, "")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "cancelled");
    assert_eq!(call(&app, post(&cancel, "")).await.0, StatusCode::CONFLICT);
}

/// How many tickets, and runs of the gate workflow, wait for a person.
async fn assert_waiting(app: &Router, n: u64) {
    let (_, list) = call(app, get("/api/tickets?page=1&waiting=true")).await;
    assert_eq!(list["total"], n, "{list}");
    let (_, counts) = call(app, get("/api/tickets/counts?repo=me/app")).await;
    assert_eq!(counts["waiting"], n);
    let (_, runs) = call(app, get("/api/runs?workflow=gate&waiting=true")).await;
    assert_eq!(runs["total"], n, "{runs}");
    if n > 0 {
        assert_eq!(list["tickets"][0]["number"], 6);
        assert_eq!(runs["runs"][0]["waiting"], true);
        assert!(runs["runs"][0]["current"].is_string());
    }
}

#[tokio::test]
async fn answers_what_a_run_asks_of_people() {
    let (fake, app) = app().await;
    call(&app, post("/api/workflows", &gate())).await;
    call(&app, post("/api/workflows/gate/versions/1/publish", "")).await;
    let body = r#"{"issue":"me/app#6","workflow":"gate"}"#;
    let (status, run) = call(&app, post("/api/runs", body)).await;
    assert_eq!(status, StatusCode::CREATED, "{run}");
    let (_, open) = call(&app, get("/api/interventions?repo=me/app")).await;
    assert_eq!(open[0]["kind"], "approval");
    assert_waiting(&app, 1).await;
    let answer = format!("/api/interventions/{}/answer", open[0]["id"]);
    let (status, body) = call(&app, post(&answer, "{}")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"].as_str().unwrap().contains("approve"));
    let (status, body) = call(&app, post(&answer, r#"{"approved":true}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "answered");
    let again = post(&answer, r#"{"approved":true}"#);
    assert_eq!(call(&app, again).await.0, StatusCode::CONFLICT);
    assert_waiting(&app, 0).await;
    // The ticket's job ends the run together with the ticket.
    let ticket = run["ticket_id"].as_i64().unwrap();
    let ticket = fake.svc.store.get(ticket).unwrap().unwrap();
    let ticket = fake.drive(ticket).await;
    assert_eq!(ticket.state, crate::ticket::State::Done);
    let run = fake.svc.store.run(run["id"].as_i64().unwrap()).unwrap();
    assert_eq!(
        run.unwrap().status,
        crate::workflow::plan::RunStatus::Succeeded
    );
}

#[tokio::test]
async fn starts_a_workflow_that_asks_first_on_a_blocked_ticket() {
    let (fake, app) = app().await;
    call(&app, post("/api/workflows", &gate())).await;
    call(&app, post("/api/workflows/gate/versions/1/publish", "")).await;
    let mut ticket = fake.claim(1).await;
    let project = fake.svc.settings.project("me/app").unwrap();
    let why = crate::lifecycle::Why::anywhere("stuck");
    crate::lifecycle::block(&fake.svc, project, &mut ticket, &why, None)
        .await
        .unwrap();
    let (_, view) = call(&app, get(&format!("/api/tickets/{}", ticket.id))).await;
    assert_eq!(view["answer_on_page"], false, "blocked for another reason");
    let path = format!("/api/tickets/{}/runs", ticket.id);
    let (status, run) = call(&app, post(&path, r#"{"workflow":"gate"}"#)).await;
    assert_eq!(status, StatusCode::OK, "{run}");
    let ticket = fake.svc.store.get(ticket.id).unwrap().unwrap();
    assert_ne!(ticket.state, crate::ticket::State::Blocked);
    let (_, open) = call(&app, get("/api/interventions?repo=me/app")).await;
    assert_eq!(open[0]["kind"], "approval");
    assert!(open[0]["response"].is_null());
}

#[tokio::test]
async fn keeps_a_profile_a_workflow_step_names() {
    let (_fake, app) = with_draft().await;
    let spec = r#"{"name":"Rev","role":"code-reviewer","runtime":"claude"}"#;
    assert_eq!(
        call(&app, post("/api/profiles", spec)).await.0,
        StatusCode::OK
    );
    let (status, _) = call(&app, put(DRAFT, &line("profile:rev"))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(&app, delete("/api/profiles/rev")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("workflow Review flow")
    );
    call(&app, put(DRAFT, &line(""))).await;
    assert_eq!(
        call(&app, delete("/api/profiles/rev")).await.0,
        StatusCode::OK
    );
}

/// A new workflow starts as a copy of Default, whose implement step has no
/// contract. The designer can put an agent step with one in its place. The
/// plan step comes first (#29), so implement is the second node.
#[tokio::test]
async fn a_copy_of_default_takes_an_agent_step_in_place_of_implement() {
    let (_fake, app) = with_draft().await;
    let (_, draft) = call(&app, get("/api/workflows/review-flow/versions/1")).await;
    let mut graph = draft["graph"].clone();
    assert_eq!(graph["nodes"][1]["action"], "implement", "{draft:#}");
    graph["nodes"][1] = json!({"id": "implement", "name": "Implement", "kind": "agent",
                               "contract": {"objective": "Do it my way"}});
    let body = json!({"graph": graph}).to_string();
    let (status, saved) = call(&app, put(DRAFT, &body)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["issues"], json!([]));
    let (status, published) = call(&app, post(PUBLISH, "")).await;
    assert_eq!(status, StatusCode::OK, "{published}");
}

/// A copy of the built-in Review workflow may name a reviewer. It is offered for
/// pull requests only: an issue is not claimed for it.
#[tokio::test]
async fn a_copy_of_review_names_a_reviewer_and_takes_no_issue() {
    let (_fake, app) = app().await;
    let spec = r#"{"name":"Rev","role":"code-reviewer","runtime":"claude"}"#;
    call(&app, post("/api/profiles", spec)).await;
    let body = r#"{"name":"Review flow","repo":"me/app","from":"builtin_review"}"#;
    let (_, body) = call(&app, post("/api/workflows", body)).await;
    let mut graph = body["version"]["graph"].clone();
    assert_eq!(graph["nodes"][0]["action"], "review", "{body}");
    graph["nodes"][0]["agent"] = json!("profile:rev");
    let draft = json!({ "graph": graph }).to_string();
    let (_, body) = call(&app, put(DRAFT, &draft)).await;
    assert_eq!(body["issues"], json!([]));
    let (status, body) = call(&app, post(PUBLISH, "")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = call(&app, delete("/api/profiles/rev")).await;
    assert_eq!(status, StatusCode::CONFLICT, "the review step names it");
    let on_issue = r#"{"issue":"me/app#1","workflow":"review-flow"}"#;
    let (status, body) = call(&app, post("/api/runs", on_issue)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let (_, tickets) = call(&app, get("/api/tickets")).await;
    assert_eq!(tickets.as_array().map(Vec::len), Some(0), "{tickets}");
}

/// The scheduler polls right after the claim's first write: it must find the
/// ticket with the run of the chosen workflow, and leave it to that run (#746).
#[tokio::test(flavor = "multi_thread")]
async fn the_chosen_workflow_is_the_one_that_runs() {
    let (fake, app) = with_draft().await;
    let (status, body) = call(&app, post(PUBLISH, "")).await;
    assert!(status.is_success(), "{body}");
    let scheduler = Arc::new(crate::scheduler::Scheduler::new(
        Arc::clone(&fake.svc),
        crate::scheduler::Intake::Manual,
    ));
    let runtime = tokio::runtime::Handle::current();
    fake.svc.store.after_next_write(move || {
        tokio::task::block_in_place(|| {
            runtime.block_on(async {
                scheduler.tick().await.unwrap();
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            });
        });
    });
    let body = r#"{"issue":"me/app#5","workflow":"review-flow"}"#;
    let (status, run) = call(&app, post("/api/runs", body)).await;
    let (_, list) = call(&app, get("/api/runs?repo=me/app")).await;
    assert_eq!(status, StatusCode::CREATED, "{run}\n{list}");
    assert_eq!(run["workflow_id"], "review-flow", "{run}");
    assert_eq!(list["total"], 1, "{list}");
    assert_eq!(list["runs"][0]["workflow_id"], "review-flow", "{list}");
}

/// A workflow that cannot start leaves no ticket behind for the scheduler to
/// run with another one.
#[tokio::test]
async fn leaves_no_ticket_when_the_workflow_cannot_start() {
    let (fake, app) = with_draft().await;
    let body = r#"{"issue":"me/app#5","workflow":"review-flow"}"#;
    let (status, body) = call(&app, post("/api/runs", body)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    // A run that fails to start in the claim's transaction undoes the ticket.
    let opts = crate::actions::ClaimOpts {
        workflow: Some(("review-flow", 1)),
        ..Default::default()
    };
    let claimed = crate::actions::claim(&fake.svc, "me/app#5", opts).await;
    let error = claimed.err().map(|e| format!("{e:#}"));
    let refused = error
        .as_ref()
        .is_some_and(|e| e.contains("no published version"));
    assert!(refused, "{error:?}");
    let (_, tickets) = call(&app, get("/api/tickets")).await;
    assert_eq!(tickets.as_array().map(Vec::len), Some(0), "{tickets}");
}
