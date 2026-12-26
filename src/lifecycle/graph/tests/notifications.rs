//! The notifications of workflow tickets driven through their steps: one
//! unresolved alert per cause, worded as the ticket is, resolved when the
//! ticket goes on.

use super::*;
use crate::{db::NotificationFilter, notify::Severity};

/// `(title, severity, resolved)` of each notification, oldest first.
fn told(fake: &Fake) -> Vec<(String, Severity, bool)> {
    let mut list: Vec<_> = fake
        .svc
        .store
        .notifications(NotificationFilter::All, None, 50)
        .unwrap()
        .into_iter()
        .map(|n| (n.title, n.severity, n.resolved_at.is_some()))
        .collect();
    list.reverse();
    list
}

fn row(title: &str, severity: Severity, resolved: bool) -> (String, Severity, bool) {
    (title.to_owned(), severity, resolved)
}

/// A failed run blocks the ticket: one alert for both, which unblocking
/// resolves; the run that recovers ends in one success.
#[tokio::test]
async fn a_failed_run_and_its_block_are_one_alert() {
    let fake = Fake::new("").await;
    let flow = json!({
        "start": "a",
        "nodes": [agent("a", &json!({"max_attempts": 1})), end("done", "success"), end("broken", "failure")],
        "edges": [edge("a", "done"), {"id": "f", "from": "a", "to": "broken", "on": "failed"}]
    });
    fake.step_results(&[r#"{"contract":2,"outcome":"failed","summary":"Cannot build it"}"#]);
    let mut ticket = run_flow(&fake, &flow).await;
    assert_eq!(ticket.state, State::Blocked);
    let alert = "me/app#1 is blocked";
    assert_eq!(told(&fake), [row(alert, Severity::ActionRequired, false)]);
    fake.unblock(&mut ticket);
    assert_eq!(told(&fake), [row(alert, Severity::ActionRequired, true)]);
    let ticket = fake.drive(ticket).await;
    assert_eq!(ticket.state, State::Done);
    let done = row("me/app#1 is done", Severity::Success, false);
    assert_eq!(
        told(&fake),
        [row(alert, Severity::ActionRequired, true), done]
    );
}

/// A step's essential question opens an intervention and blocks the ticket:
/// one alert with the question's wording, resolved by the answer.
#[tokio::test]
async fn an_essential_question_is_one_alert_until_answered() {
    let fake = Fake::new("").await;
    fake.step_results(&[
        r#"{"contract":2,"outcome":"needs_input","summary":"Unsure","questions":[{"text":"Which API?","essential":true}]}"#,
    ]);
    let ticket = run_flow(&fake, &line()).await;
    assert_eq!(ticket.state, State::Blocked);
    let asked = "me/app#1 has a question";
    assert_eq!(told(&fake), [row(asked, Severity::ActionRequired, false)]);
    let run = last_run(&fake, &ticket);
    let request = open_request(&fake, &run);
    answer(&fake.svc, request.id, &json!({"answer": "Use v2"}), "me")
        .await
        .unwrap();
    let ticket = fake
        .drive(fake.svc.store.get(ticket.id).unwrap().unwrap())
        .await;
    assert_eq!(ticket.state, State::Done);
    let list = told(&fake);
    assert_eq!(list[0], row(asked, Severity::ActionRequired, true));
    assert_eq!(list.len(), 2, "{list:?}");
}

/// An approval rejected while the ticket waits for it leaves the ticket
/// blocked with the rejection as its reason: the open alert says so.
#[tokio::test]
async fn a_rejected_approval_rewords_the_alert() {
    let fake = Fake::new("").await;
    let ticket = run_flow(&fake, &approve_then_b()).await;
    assert_eq!(ticket.state, State::Blocked);
    let waits = "me/app#1 waits for an approval";
    assert_eq!(told(&fake), [row(waits, Severity::ActionRequired, false)]);
    let run = last_run(&fake, &ticket);
    let answered = reject(&fake, &run).await;
    let ticket = fake.drive(answered).await;
    assert_eq!(ticket.state, State::Blocked);
    let open = fake
        .svc
        .store
        .notifications(NotificationFilter::Unresolved, None, 50)
        .unwrap();
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0].title, "me/app#1 is blocked");
    assert_eq!(Some(&open[0].description), ticket.reason.as_ref());
    assert!(open[0].description.contains("Not this way"), "{open:?}");
}
