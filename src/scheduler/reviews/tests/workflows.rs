//! Reviews that run a workflow of the project's own.

use super::*;
use crate::{
    db::RunQuery,
    workflow::{
        model::Graph,
        records::{Item, Mapping, Run, WorkflowSpec},
        validate::{Known, validate},
    },
};
use serde_json::{Value, json};

fn step(id: &str, action: &str, agent: &str) -> Value {
    json!({ "id": id, "name": id, "kind": "system", "action": action, "agent": agent,
            "max_visits": 5 })
}

fn end(id: &str) -> Value {
    json!({ "id": id, "name": id, "kind": "terminal", "result": "success" })
}

fn edge(from: &str, to: &str) -> Value {
    json!({ "id": format!("{from}-{to}"), "from": from, "to": to })
}

fn approval() -> Value {
    json!({ "id": "approve", "name": "Approve", "kind": "human", "request": "approval",
            "prompt": "Post it?" })
}

/// Publish the workflow `name` and give it to the project's label of that name.
fn map(fake: &Fake, name: &str, nodes: &[Value], edges: &[Value]) {
    let graph = json!({ "start": nodes[0]["id"], "nodes": nodes, "edges": edges });
    let graph: Graph = serde_json::from_value(graph).unwrap();
    assert_eq!(validate(&graph, &Known::agents(&|_| true)), []);
    let spec = WorkflowSpec {
        name: name.into(),
        description: String::new(),
    };
    let store = &fake.svc.store;
    let flow = store.create_workflow("me/app", &spec, &graph).unwrap();
    store.publish(&flow.id, 1).unwrap();
    let project = fake.svc.settings.project("me/app").unwrap();
    let mut mappings = store.mappings(project).unwrap();
    mappings.push(Mapping {
        item: Item::run_by(&graph),
        label: name.into(),
        workflow_id: flow.id,
    });
    store.set_mappings("me/app", &mappings).unwrap();
}

/// Map `security` to two reviewers, each a step, and one post.
fn map_two_steps(fake: &Fake) {
    let nodes = [
        step("design", "review", "claude"),
        step("security", "review", "other"),
        step("post", "post_review", ""),
        end("done"),
    ];
    let edges = [
        edge("design", "security"),
        edge("security", "post"),
        edge("post", "done"),
    ];
    map(fake, "security", &nodes, &edges);
}

/// Map `gated` to a review that a person approves before it is posted, and
/// that waits for new commits when they do not.
pub(super) fn map_gated(fake: &Fake) {
    let nodes = [
        step("review", "review", ""),
        approval(),
        step("post", "post_review", ""),
        step("wait", "await_review", ""),
        end("done"),
    ];
    let mut rejected = edge("approve", "wait");
    rejected["on"] = json!("failed");
    let edges = [
        edge("review", "approve"),
        edge("approve", "post"),
        rejected,
        edge("wait", "review"),
        edge("post", "done"),
    ];
    map(fake, "gated", &nodes, &edges);
}

pub(super) async fn push_labelled(fake: &Fake, number: u64, labels: &[&str]) {
    fake.push_pull(number, "parser.txt", "new").await;
    let labels: Vec<String> = labels.iter().map(|&l| l.to_owned()).collect();
    fake.update_pull(number, |p| p.labels.clone_from(&labels));
}

pub(super) fn run_of(fake: &Fake, ticket: &Ticket) -> Run {
    let query = RunQuery {
        ticket: Some(ticket.id),
        limit: 1,
        ..RunQuery::default()
    };
    fake.svc.store.runs(&query).unwrap().0.remove(0)
}

async fn answer(fake: &Fake, response: &Value) {
    let run = run_of(fake, &latest(fake));
    let store = &fake.svc.store;
    let open = store.interventions(None, Some(run.id), true).unwrap();
    crate::lifecycle::answer(&fake.svc, open[0].id, response, "me")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_label_picks_a_workflow_with_a_reviewer_for_each_step() {
    let (fake, scheduler) = reviewing(", verdict: true").await;
    map_two_steps(&fake);
    fake.verdicts(&[APPROVE, CHANGES]);
    push_labelled(&fake, 300, &["Security"]).await;
    settle(&scheduler).await;
    let posted = reviews(&fake);
    assert_eq!(posted.len(), 1, "one review of what both steps found");
    assert_eq!(posted[0].verdict, Verdict::RequestChanges);
    for name in ["## claude", "## other"] {
        assert!(posted[0].body.contains(name), "{}", posted[0].body);
    }
    let ticket = latest(&fake);
    assert_eq!(ticket.state, State::Done, "{:?}", ticket.reason);
    assert_eq!(run_of(&fake, &ticket).workflow_id, "security");
    fake.agrees(&ticket);
}

#[tokio::test]
async fn a_stopped_step_repeats_no_other_reviewer() {
    let (fake, scheduler) = reviewing("").await;
    map_two_steps(&fake);
    let blocked = r#"{"contract":2,"outcome":"blocked","summary":"Cannot tell"}"#;
    fake.verdicts(&[APPROVE, blocked]);
    push_labelled(&fake, 300, &["security"]).await;
    settle(&scheduler).await;
    let ticket = latest(&fake);
    assert_eq!(ticket.state, State::Blocked);
    guide(&fake.svc, ticket.id, "Look at the licence", "me")
        .await
        .unwrap();
    settle(&scheduler).await;
    let turns = fake.turns();
    let by = |who| turns.iter().filter(|t| t.starts_with(who)).count();
    assert_eq!((by("claude "), by("other ")), (1, 2), "{turns:?}");
    let posted = reviews(&fake);
    assert_eq!(posted.len(), 1);
    assert!(posted[0].body.contains("## claude"), "{}", posted[0].body);
}

/// A label may pick a workflow for issues, and another one for reviews.
#[tokio::test]
async fn only_a_workflow_that_reviews_runs_on_a_review() {
    let (fake, scheduler) = reviewing("").await;
    let objective = json!({ "objective": "Fix it" });
    let fix = json!({ "id": "fix", "name": "Fix", "kind": "agent", "contract": objective });
    map(&fake, "bug", &[fix, end("done")], &[edge("fix", "done")]);
    map_two_steps(&fake);
    push_labelled(&fake, 300, &["bug"]).await;
    settle(&scheduler).await;
    let run = run_of(&fake, &latest(&fake));
    assert_eq!(run.workflow_id, "builtin_review");
    push_labelled(&fake, 301, &["bug", "security"]).await;
    settle(&scheduler).await;
    assert_eq!(run_of(&fake, &latest(&fake)).workflow_id, "security");
    assert_eq!(reviews(&fake).len(), 2);
    // Nor does one that reviews run on an issue.
    fake.forge
        .update_issue(1, |i| i.labels = vec!["security".into()]);
    let ticket = fake.claim(1).await;
    let ticket = fake.drive(ticket).await;
    assert_eq!(run_of(&fake, &ticket).workflow_id, "default");
    let refused = crate::lifecycle::start_run(&fake.svc, ticket.id, "security", 1);
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("not there to review"), "{refused}");
}

#[tokio::test]
async fn nothing_is_posted_until_a_person_approves() {
    let (fake, scheduler) = reviewing("").await;
    map_gated(&fake);
    push_labelled(&fake, 300, &["gated"]).await;
    settle(&scheduler).await;
    assert_eq!(latest(&fake).state, State::Blocked);
    assert_eq!(reviews(&fake), []);
    assert_eq!(notified(&fake), [(Told::Approval, true)]);
    // Nor does its author read that one waits, or was rejected.
    assert!(fake.forge.state().comments.is_empty());
    answer(&fake, &json!({ "approved": false })).await;
    for _ in 0..3 {
        settle(&scheduler).await;
    }
    assert_eq!(latest(&fake).state, State::AwaitingReview);
    // The author has to push: nothing waits for the person any more.
    assert_eq!(notified(&fake), [(Told::Approval, false)]);
    assert_eq!(fake.turns().len(), 1, "no new commit, no new review");
    fake.push_pull(300, "parser.txt", "newer").await;
    fake.update_pull(300, |p| p.labels = vec!["gated".into()]);
    for _ in 0..3 {
        settle(&scheduler).await;
    }
    answer(&fake, &json!({ "approved": true })).await;
    settle(&scheduler).await;
    let posted = reviews(&fake);
    assert_eq!(posted.len(), 1);
    let head = agent_file(&fake, "reviewed");
    assert_eq!(posted[0].commit, head.trim());
    assert_eq!(latest(&fake).state, State::Done);
}

/// Map `rounds` to a review, and a person who decides on every later round.
fn map_asked_for_rounds(fake: &Fake) {
    let nodes = [
        step("review", "review", ""),
        step("post", "post_review", ""),
        step("wait", "await_review", ""),
        approval(),
        end("done"),
    ];
    let mut declined = edge("approve", "wait");
    declined["on"] = json!("failed");
    let mut ended = edge("post", "done");
    ended["on"] = json!("failed");
    let edges = [
        edge("review", "post"),
        edge("post", "wait"),
        edge("wait", "approve"),
        ended,
        edge("approve", "review"),
        declined,
    ];
    map(fake, "rounds", &nodes, &edges);
}

/// A person declines a later round: neither the push nor the request that
/// brought it asks again, and the next ones do.
#[tokio::test]
async fn a_declined_round_is_not_asked_about_again() {
    let (fake, scheduler) = reviewing_as_the_bot("").await;
    map_asked_for_rounds(&fake);
    push_labelled(&fake, 300, &["rounds"]).await;
    settle(&scheduler).await;
    assert_eq!(latest(&fake).state, State::AwaitingReview);
    let decline = json!({ "approved": false });
    for round in ["a push", "a request", "another push"] {
        if round == "a request" {
            fake.ask_review(300, "amaru-bot");
        } else {
            fake.push_pull(300, "parser.txt", round).await;
        }
        settle(&scheduler).await;
        settle(&scheduler).await;
        assert_eq!(latest(&fake).state, State::Blocked, "{round} asks");
        answer(&fake, &decline).await;
        for _ in 0..3 {
            settle(&scheduler).await;
        }
        assert_eq!(latest(&fake).state, State::AwaitingReview, "after {round}");
    }
    assert_eq!(reviews(&fake).len(), 1);
}

/// Map `first` to a review that a person decides on before each round, and that
/// waits when they say no.
fn map_asks_before_each_round(fake: &Fake) {
    let nodes = [
        approval(),
        step("review", "review", ""),
        step("post", "post_review", ""),
        step("wait", "await_review", ""),
        end("done"),
    ];
    let mut declined = edge("approve", "wait");
    declined["on"] = json!("failed");
    let edges = [
        edge("approve", "review"),
        declined,
        edge("review", "post"),
        edge("post", "done"),
        edge("wait", "approve"),
    ];
    map(fake, "first", &nodes, &edges);
}

/// A person declines the first round, before any reviewer started: only a later
/// push asks again.
#[tokio::test]
async fn a_first_round_declined_before_its_review_is_not_asked_about_again() {
    let (fake, scheduler) = reviewing_as_the_bot("").await;
    map_asks_before_each_round(&fake);
    push_labelled(&fake, 300, &["first"]).await;
    settle(&scheduler).await;
    assert_eq!(latest(&fake).state, State::Blocked);
    answer(&fake, &json!({ "approved": false })).await;
    for _ in 0..3 {
        settle(&scheduler).await;
    }
    assert_eq!(latest(&fake).state, State::AwaitingReview);
    fake.push_pull(300, "parser.txt", "more").await;
    settle(&scheduler).await;
    settle(&scheduler).await;
    assert_eq!(latest(&fake).state, State::Blocked, "a push asks");
    // One that comes while the person decides is not what they declined.
    fake.push_pull(300, "parser.txt", "meanwhile").await;
    answer(&fake, &json!({ "approved": false })).await;
    for _ in 0..3 {
        settle(&scheduler).await;
    }
    assert_eq!(latest(&fake).state, State::Blocked, "so did that one");
}

/// The first question is about the commit that was there when it was asked.
#[tokio::test]
async fn a_push_during_the_first_question_is_asked_about() {
    let (fake, scheduler) = reviewing_as_the_bot("").await;
    map_asks_before_each_round(&fake);
    push_labelled(&fake, 300, &["first"]).await;
    settle(&scheduler).await;
    assert_eq!(latest(&fake).state, State::Blocked);
    fake.push_pull(300, "parser.txt", "meanwhile").await;
    answer(&fake, &json!({ "approved": false })).await;
    for _ in 0..3 {
        settle(&scheduler).await;
    }
    assert_eq!(latest(&fake).state, State::Blocked, "asks about the push");
}

/// The review is out, and a person still has to end the ticket: a request made
/// meanwhile is not answered by that.
#[tokio::test]
async fn a_request_made_before_a_late_answer_is_not_lost() {
    let extra = ", requested_from: [amaru-bot]";
    let (fake, scheduler) = reviewing_as_the_bot(extra).await;
    let nodes = [
        step("review", "review", ""),
        step("post", "post_review", ""),
        approval(),
        end("done"),
    ];
    let edges = [
        edge("review", "post"),
        edge("post", "approve"),
        edge("approve", "done"),
    ];
    map(&fake, "late", &nodes, &edges);
    push_labelled(&fake, 300, &["late"]).await;
    fake.ask_review(300, "amaru-bot");
    settle(&scheduler).await;
    let first = latest(&fake);
    assert_eq!(first.state, State::Blocked);
    assert_eq!(reviews(&fake).len(), 1);
    // The times are to the second.
    let second = std::time::Duration::from_millis(1100);
    tokio::time::sleep(second).await;
    fake.ask_review(300, "amaru-bot");
    tokio::time::sleep(second).await;
    answer(&fake, &json!({ "approved": true })).await;
    settle(&scheduler).await;
    settle(&scheduler).await;
    assert_ne!(latest(&fake).id, first.id, "the request gets its review");
    assert_eq!(reviews(&fake).len(), 2);
}

/// Map `gated` to a review that goes back to its reviewer when a person rejects
/// it, and is posted when they approve.
fn map_sent_back(fake: &Fake) {
    let nodes = [
        step("review", "review", ""),
        approval(),
        step("post", "post_review", ""),
        end("done"),
    ];
    let mut again = edge("approve", "review");
    again["on"] = json!("failed");
    let edges = [
        edge("review", "approve"),
        edge("approve", "post"),
        again,
        edge("post", "done"),
    ];
    map(fake, "gated", &nodes, &edges);
}

/// Who rejects a review may send it back to its reviewer, who hears why and
/// has the review it is about.
#[tokio::test]
async fn a_rejected_review_is_written_again_with_what_was_wrong() {
    let (fake, scheduler) = reviewing("").await;
    map_sent_back(&fake);
    push_labelled(&fake, 300, &["gated"]).await;
    settle(&scheduler).await;
    assert_eq!(agent_file(&fake, "earlier"), "");
    let response = json!({ "approved": false, "comment": "You missed the licence" });
    answer(&fake, &response).await;
    settle(&scheduler).await;
    assert_eq!(agent_file(&fake, "earlier").trim(), "Finding by claude");
    let prompts = fake.prompts();
    let told = |p: &String| p.contains("You missed the licence");
    let told: Vec<bool> = prompts.iter().map(told).collect();
    assert_eq!(told, [false, true]);
    let earlier = |p: &String| p.contains("your-earlier-review.md");
    let earlier: Vec<bool> = prompts.iter().map(earlier).collect();
    assert_eq!(earlier, [false, true]);
    answer(&fake, &json!({ "approved": true })).await;
    settle(&scheduler).await;
    assert_eq!(reviews(&fake).len(), 1);
}

/// A step that starts again because the pull request could not be fetched says
/// the comment once.
#[tokio::test]
async fn a_failed_fetch_does_not_repeat_why_a_review_was_rejected() {
    let (fake, scheduler) = reviewing("").await;
    map_sent_back(&fake);
    push_labelled(&fake, 300, &["gated"]).await;
    settle(&scheduler).await;
    let pull = "refs/pull/300/head";
    let head = fake.upstream_git(&["rev-parse", pull]).await.unwrap();
    let gone = ["update-ref", "-d", pull];
    fake.upstream_git(&gone).await.unwrap();
    let response = json!({ "approved": false, "comment": "You missed the licence" });
    answer(&fake, &response).await;
    for _ in 0..2 {
        settle(&scheduler).await;
    }
    assert_eq!(fake.prompts().len(), 1, "there is nothing to review yet");
    let back = ["update-ref", pull, head.trim()];
    fake.upstream_git(&back).await.unwrap();
    settle(&scheduler).await;
    let prompts = fake.prompts();
    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts[1].matches("You missed the licence").count(), 1);
}

/// A rejection that nothing follows stops the ticket, and only the page says so.
#[tokio::test]
async fn a_rejection_is_not_said_on_the_pull_request() {
    let (fake, scheduler) = reviewing("").await;
    let nodes = [
        step("review", "review", ""),
        approval(),
        step("post", "post_review", ""),
        end("done"),
    ];
    let edges = [
        edge("review", "approve"),
        edge("approve", "post"),
        edge("post", "done"),
    ];
    map(&fake, "gated", &nodes, &edges);
    push_labelled(&fake, 300, &["gated"]).await;
    settle(&scheduler).await;
    let response = json!({ "approved": false, "comment": "Not good enough" });
    answer(&fake, &response).await;
    settle(&scheduler).await;
    let ticket = latest(&fake);
    assert_eq!(ticket.state, State::Blocked);
    assert!(ticket.reason.unwrap().contains("Not good enough"));
    assert!(fake.forge.state().comments.is_empty());
    assert_eq!(reviews(&fake), []);
}

/// Map `loop` to two reviewers, and a wait and another review when the second one
/// is blocked.
fn map_loop(fake: &Fake) {
    let mut blocked = edge("security", "wait");
    blocked["on"] = json!("blocked");
    let nodes = [
        step("design", "review", "claude"),
        step("security", "review", "other"),
        step("post", "post_review", ""),
        step("wait", "await_review", ""),
        step("again", "review", "claude"),
        step("post_again", "post_review", ""),
        end("done"),
    ];
    let edges = [
        edge("design", "security"),
        edge("security", "post"),
        blocked,
        edge("wait", "again"),
        edge("again", "post_again"),
        edge("post", "done"),
        edge("post_again", "done"),
    ];
    map(fake, "loop", &nodes, &edges);
}

/// A blocked reviewer whose workflow then waits is not asked about the same
/// commit again, and what comes after the wait is about the newest one.
#[tokio::test]
async fn a_wait_ends_the_round_even_without_a_post() {
    let (fake, scheduler) = reviewing("").await;
    map_loop(&fake);
    let result = r#"{"contract":2,"outcome":"blocked","summary":"Cannot tell"}"#;
    fake.verdicts(&[APPROVE, result]);
    push_labelled(&fake, 300, &["loop"]).await;
    for _ in 0..3 {
        settle(&scheduler).await;
    }
    assert_eq!(latest(&fake).state, State::AwaitingReview);
    assert_eq!(fake.turns().len(), 2);
    let newest = fake.push_pull(300, "parser.txt", "newer").await;
    for _ in 0..2 {
        settle(&scheduler).await;
    }
    let posted = reviews(&fake);
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].commit, newest);
    assert!(!posted[0].body.contains("## "), "{}", posted[0].body);
}

/// Guidance starts a stopped step over: who had finished gets the review that
/// the guidance is about.
#[tokio::test]
async fn guidance_gives_a_finished_reviewer_its_review_back() {
    let (fake, scheduler) = reviewing(", agents: [claude, other]").await;
    let blocked = r#"{"contract":2,"outcome":"blocked","summary":"Cannot tell"}"#;
    fake.verdicts(&[APPROVE, blocked]);
    fake.push_pull(300, "parser.txt", "new").await;
    settle(&scheduler).await;
    let ticket = latest(&fake);
    assert_eq!(ticket.state, State::Blocked);
    guide(&fake.svc, ticket.id, "Look at the licence", "me")
        .await
        .unwrap();
    settle(&scheduler).await;
    let prompts = fake.prompts();
    let earlier = |p: &String| p.contains("your-earlier-review.md");
    let earlier: Vec<bool> = prompts.iter().map(earlier).collect();
    assert_eq!(earlier, [false, false, true, false], "the other wrote none");
    assert_eq!(reviews(&fake).len(), 1);
}

/// Directions are for the round they were given in, also when it ended without
/// a post.
#[tokio::test]
async fn a_wait_ends_the_directions_of_its_round() {
    let (fake, scheduler) = reviewing("").await;
    map_loop(&fake);
    let blocked = r#"{"contract":2,"outcome":"blocked","summary":"Cannot tell"}"#;
    fake.verdicts(&[blocked, APPROVE, blocked]);
    push_labelled(&fake, 300, &["loop"]).await;
    settle(&scheduler).await;
    let ticket = latest(&fake);
    assert_eq!(ticket.state, State::Blocked);
    guide(&fake.svc, ticket.id, "Look at the licence", "me")
        .await
        .unwrap();
    for _ in 0..3 {
        settle(&scheduler).await;
    }
    assert_eq!(latest(&fake).state, State::AwaitingReview);
    fake.push_pull(300, "parser.txt", "newer").await;
    for _ in 0..2 {
        settle(&scheduler).await;
    }
    let prompts = fake.prompts();
    let told = |p: &String| p.contains("Look at the licence");
    let told: Vec<bool> = prompts.iter().map(told).collect();
    assert_eq!(told, [false, true, true, false]);
}

/// The project's reviewer has no part in a workflow whose steps all name theirs.
#[tokio::test]
async fn a_running_review_needs_the_reviewers_its_steps_name() {
    let (fake, scheduler) = reviewing("").await;
    let nodes = [
        step("review", "review", "other"),
        step("post", "post_review", ""),
        end("done"),
    ];
    let edges = [edge("review", "post"), edge("post", "done")];
    map(&fake, "licence", &nodes, &edges);
    let blocked = r#"{"contract":2,"outcome":"blocked","summary":"Cannot tell"}"#;
    fake.verdicts(&[blocked]);
    push_labelled(&fake, 300, &["licence"]).await;
    settle(&scheduler).await;
    let ticket = latest(&fake);
    let project = fake.svc.settings.project("me/app").unwrap();
    let agents = fake.svc.ticket_agents(project, &ticket).unwrap();
    assert_eq!(agents, ["other"]);
}

/// The project's own review workflow takes over what the settings select, with
/// no label of its own, and keeps the project's values.
#[tokio::test]
async fn another_workflow_reviews_what_the_settings_select() {
    let (fake, scheduler) = reviewing(", labels: [needs-review], verdict: true").await;
    let nodes = [
        step("read", "review", ""),
        step("post", "post_review", ""),
        end("done"),
    ];
    let edges = [edge("read", "post"), edge("post", "done")];
    map(&fake, "own", &nodes, &edges);
    let any = Mapping {
        item: Item::PullRequest,
        label: String::new(),
        workflow_id: "own".into(),
    };
    fake.svc.store.set_mappings("me/app", &[any]).unwrap();
    fake.verdicts(&[CHANGES]);
    push_labelled(&fake, 300, &["needs-review"]).await;
    push_labelled(&fake, 301, &["bug"]).await;
    settle(&scheduler).await;
    let ticket = latest(&fake);
    assert_eq!(ticket.number, 300, "the intake still chooses what comes in");
    assert_eq!(run_of(&fake, &ticket).workflow_id, "own");
    let posted = reviews(&fake);
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].verdict, Verdict::RequestChanges);
}

/// A workflow that asks a person before it reviews, and ends when they decline.
fn map_ask_first(fake: &Fake) {
    let nodes = [
        approval(),
        step("review", "review", ""),
        step("post", "post_review", ""),
        end("done"),
        end("declined"),
    ];
    let mut no = edge("approve", "declined");
    no["on"] = json!("failed");
    let edges = [
        edge("approve", "review"),
        no,
        edge("review", "post"),
        edge("post", "done"),
    ];
    map(fake, "ask-first", &nodes, &edges);
}

/// A workflow that asks a person first may end without a review, and GitHub
/// keeps the request then. Neither it nor one made while the person decided
/// asks again; one made after that does.
#[tokio::test]
async fn a_declined_review_stays_declined() {
    let extra = ", requested_from: [amaru-bot]";
    let (fake, scheduler) = reviewing_as_the_bot(extra).await;
    map_ask_first(&fake);
    push_labelled(&fake, 300, &["ask-first"]).await;
    fake.ask_review(300, "amaru-bot");
    // The times are to the second, and the ticket is claimed at once.
    let at = |at: &str| {
        let asked = (300, "amaru-bot".to_owned(), at.to_owned());
        fake.forge.state().review_requests = vec![asked];
    };
    at("2026-01-01T00:00:00Z");
    settle(&scheduler).await;
    let first = latest(&fake);
    assert_eq!(first.state, State::Blocked, "it asks a person first");
    let claimed = fake.svc.store.last_event(first.id, "CLAIMED").unwrap();
    let claimed = chrono::DateTime::parse_from_rfc3339(&claimed.unwrap().at).unwrap();
    // The person takes until the next seconds, and the request comes meanwhile.
    tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
    answer(&fake, &json!({ "approved": false })).await;
    let meanwhile = (claimed + chrono::Duration::seconds(1)).to_rfc3339();
    for asked in ["2026-01-01T00:00:00Z", &meanwhile] {
        at(asked);
        settle(&scheduler).await;
        settle(&scheduler).await;
        assert_eq!(latest(&fake).id, first.id, "asked at {asked}");
        assert_eq!(latest(&fake).state, State::Done);
    }
    fake.ask_review(300, "amaru-bot");
    settle(&scheduler).await;
    assert_ne!(latest(&fake).id, first.id, "a new request asks again");
}

/// The author answers the review while a round runs, after its reviewer read
/// the pull request: the answer starts the next round, and a person who
/// declines that one is not asked about it again.
#[tokio::test]
async fn an_answer_written_during_a_round_starts_the_next() {
    let (fake, scheduler) = reviewing_as_the_bot(", max_rounds: 3").await;
    map_gated(&fake);
    push_labelled(&fake, 300, &["gated"]).await;
    settle(&scheduler).await;
    assert_eq!(latest(&fake).state, State::Blocked, "the reviewer read it");
    let mut root = super::review_feedback("line-1");
    root.author = "amaru-bot".into();
    root.thread_root = Some(1);
    let answer = Feedback {
        id: "line-2".into(),
        author: "contributor".into(),
        ..root.clone()
    };
    fake.forge.state().feedback.extend([root, answer]);
    answer_approval(&fake, false).await;
    settle(&scheduler).await;
    settle(&scheduler).await;
    assert_eq!(latest(&fake).state, State::Blocked, "the answer asks");
    let store = &fake.svc.store;
    let rounds = store.events_of_kind(latest(&fake).id, "ROUND_REQUESTED");
    let last = rounds.unwrap().pop().unwrap().payload;
    assert_eq!(last["because"], "replies");
    answer_approval(&fake, false).await;
    for _ in 0..3 {
        settle(&scheduler).await;
    }
    assert_eq!(latest(&fake).state, State::AwaitingReview, "asked once");
    assert_eq!(reviews(&fake), []);
}

async fn answer_approval(fake: &Fake, approved: bool) {
    answer(fake, &json!({ "approved": approved })).await;
}
