//! An agent's usage limit (#313): the ticket keeps its session, and neither
//! a review round nor a new session is spent on a turn that did no work.

use super::{drive, feedback, has_event};
use crate::lifecycle::{AgentLimited, Job, poll_review};
use crate::testing::Fake;
use crate::ticket::{State, Ticket};

/// A ticket whose pull request got a review, ready to address it.
async fn reviewed(fake: &Fake) -> Ticket {
    let ticket = drive(fake, fake.claim(1).await).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    fake.forge.add_feedback(feedback("line-7", "me"));
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AddressingReview);
    ticket
}

/// Drive the ticket once, expecting it to stop with an error; the stored
/// ticket and the error.
async fn fails(fake: &Fake, ticket: Ticket) -> (Ticket, anyhow::Error) {
    let id = ticket.id;
    let mut job = Job::new(&fake.svc, ticket, None).unwrap();
    let error = Box::pin(job.drive()).await.unwrap_err();
    drop(job);
    (fake.svc.store.get(id).unwrap().unwrap(), error)
}

fn mark(fake: &Fake, name: &str) {
    std::fs::write(fake.dir.path().join("agent").join(name), "").unwrap();
}

fn unmark(fake: &Fake, name: &str) {
    std::fs::remove_file(fake.dir.path().join("agent").join(name)).unwrap();
}

#[tokio::test]
async fn a_usage_limit_keeps_the_session_and_spends_no_round() {
    let fake = Fake::new("").await;
    let ticket = Box::pin(reviewed(&fake)).await;
    let (session, pin) = (ticket.session_id.clone(), ticket.session_pin.clone());
    assert_eq!(session.as_deref(), Some("sess-1"));
    let turns = fake.turns().len();
    mark(&fake, "limited");
    let (ticket, error) = fails(&fake, ticket).await;
    let limited = error.downcast_ref::<AgentLimited>().expect("a usage limit");
    assert_eq!(limited.resets_at.format("%H:%M").to_string(), "20:40");
    // One launch: the resume that hit the limit, and no new session after it.
    assert_eq!(fake.turns().len(), turns + 1);
    assert!(fake.turns()[turns].contains("--resume sess-1"));
    assert_eq!(ticket.state, State::AddressingReview);
    assert_eq!(ticket.session_id, session);
    assert_eq!(ticket.session_pin, pin);
    assert_eq!(ticket.review_rounds, 0);
    assert!(has_event(&fake, &ticket, "AGENT_LIMITED"));
    assert!(!has_event(&fake, &ticket, "SESSION_LOST"));
    // The limit is the sign-in's, kept in the store.
    let limits = fake.svc.store.usage_limits().unwrap();
    assert_eq!(limits.len(), 1, "{limits:?}");
    assert!(
        limits
            .values()
            .all(|l| l.agent == "claude" && l.reset_known)
    );
    // After the reset, the ticket goes on in its own session.
    unmark(&fake, "limited");
    let ticket = drive(&fake, ticket).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    assert!(fake.turns()[turns + 1].contains("--resume sess-1"));
    assert_eq!(ticket.review_rounds, 1);
}

#[tokio::test]
async fn a_limited_turn_records_no_cost() {
    let fake = Fake::new("").await;
    let ticket = Box::pin(reviewed(&fake)).await;
    let costs = fake.svc.store.ticket_costs(ticket.id).unwrap().len();
    mark(&fake, "limited");
    let (ticket, _) = fails(&fake, ticket).await;
    assert_eq!(fake.svc.store.ticket_costs(ticket.id).unwrap().len(), costs);
    let events = fake.svc.store.events(ticket.id, 0).unwrap();
    let turn = events.iter().rfind(|e| e.kind == "AGENT_TURN").unwrap();
    assert_eq!(turn.payload["limited"], true);
    assert_eq!(turn.payload["cost_usd"], serde_json::Value::Null);
}

#[tokio::test]
async fn an_ordinary_failure_of_a_resumed_session_is_still_a_lost_session() {
    let fake = Fake::new("").await;
    let ticket = Box::pin(reviewed(&fake)).await;
    let turns = fake.turns().len();
    mark(&fake, "lose-session");
    let ticket = drive(&fake, ticket).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    assert!(has_event(&fake, &ticket, "SESSION_LOST"));
    assert!(!has_event(&fake, &ticket, "AGENT_LIMITED"));
    // The resume failed, and a new session took the context pack.
    assert!(fake.turns()[turns].contains("--resume sess-1"));
    assert!(!fake.turns()[turns + 1].contains("--resume"));
    assert!(fake.prompts()[turns + 1].contains("can no longer be resumed"));
    assert_eq!(ticket.review_rounds, 1);
}

/// A failed turn is tried again as the same round: with one round allowed,
/// a crash before the round's turn ran must not block the ticket.
#[tokio::test]
async fn a_failed_turn_spends_no_review_round() {
    let review = "review: {reviewers: [me], max_rounds: 1}\n";
    let fake = Fake::with_project("", review).await;
    let ticket = Box::pin(reviewed(&fake)).await;
    mark(&fake, "fail");
    let (ticket, error) = fails(&fake, ticket).await;
    assert!(format!("{error:#}").contains("API overloaded"), "{error:#}");
    assert_eq!(ticket.review_rounds, 0);
    unmark(&fake, "fail");
    let ticket = drive(&fake, ticket).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    assert_eq!(ticket.review_rounds, 1);
    // The next round is over the limit, and stops before its turn.
    let turns = fake.turns().len();
    fake.forge.add_feedback(feedback("line-9", "me"));
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    let ticket = drive(&fake, ticket).await;
    assert_eq!(ticket.state, State::Blocked);
    assert_eq!(fake.turns().len(), turns, "no turn ran");
    let reason = ticket.reason.unwrap_or_default();
    assert!(reason.contains("still open after 1 rounds"), "{reason}");
}
