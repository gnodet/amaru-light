//! The review decision and the notes in approvals.

use super::*;
use crate::{
    forge::{Submitted, Verdict},
    lifecycle::poll_review,
    ticket::{Decided, ReviewDecision, State as Stage, Ticket},
};

/// A ticket whose pull request `me` approved with the notes `line-7`, `line-8`
/// and `line-9`.
async fn approved(fake: &Fake) -> Ticket {
    let ticket = fake.drive(fake.claim(1).await).await;
    fake.forge.state().submitted.push(Submitted {
        author: "me".into(),
        body: String::new(),
        verdict: Verdict::Approve,
        dismissed: false,
        commit: "older".into(),
    });
    for id in ["line-7", "line-8", "line-9"] {
        let note = json!({ "id": id, "kind": "line_comment", "author": "me",
            "body": format!("Look at {id}"), "path": null, "line": null, "node_id": null,
            "thread_node_id": null, "thread_root": null, "on_pr": null, "outdated": null,
            "review": "approved" });
        let note = serde_json::from_value(note).unwrap();
        fake.forge.add_feedback(note);
    }
    poll_review(&fake.svc, ticket).await.unwrap()
}

#[tokio::test]
async fn a_person_decides_about_each_note() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let ticket = approved(&fake).await;
    let path = format!("/api/tickets/{}/follow-ups", ticket.id);
    let (_, all) = call(&app, get(&path)).await;
    assert_eq!(
        (&all["issues_in"], &all["can_fix"]),
        (&json!("me/app"), &json!(true))
    );
    let first = &all["follow_ups"][0];
    assert_eq!(
        (&first["status"], &first["title"]),
        (&json!("open"), &json!("Look at line-7"))
    );
    let id = |n: usize| all["follow_ups"][n]["id"].as_i64().unwrap();
    let act = |n, what: &str| format!("{path}/{}/{what}", id(n));
    let title = r#"{"title":"Look later"}"#;
    let (_, after) = call(&app, post(&act(0, "issue"), title)).await;
    assert_eq!(after["follow_ups"][0]["issue"], "me/app#501");
    let (_, after) = call(&app, post(&act(1, "fix"), "")).await;
    let fix = &after["follow_ups"][1];
    assert_eq!(
        (&fix["status"], &fix["round_over"]),
        (&json!("fix"), &json!(false))
    );
    let (_, after) = call(&app, post(&act(2, "dismiss"), "")).await;
    assert_eq!(after["follow_ups"][2]["status"], "dismissed");
    let (status, _) = call(&app, post(&act(2, "fix"), "")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(fake.forge.state().opened_issues.len(), 1);
}

#[tokio::test]
async fn shows_the_review_decision_and_filters_by_it() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let id = approved(&fake).await.id;
    seed_from(&fake, 2..=4);
    let store = &fake.svc.store;
    let others = [
        (2, Stage::AwaitingReview, None),
        (3, Stage::Done, Some(Decided::Approved)),
    ];
    for (number, state, verdict) in others {
        let mut ticket = store.get(number).unwrap().unwrap();
        ticket.work_on_pull(12);
        ticket.state = state;
        ticket.decision = verdict.map(|verdict| ReviewDecision {
            verdict,
            outdated: false,
        });
        store.save(&mut ticket).unwrap();
    }
    let (_, shown) = call(&app, get(&format!("/api/tickets/{id}"))).await;
    let decision = json!({ "verdict": "approved", "outdated": true });
    assert_eq!(shown["review_decision"], decision);
    for (decision, number) in [("approved", 1), ("waiting", 2)] {
        let path = format!("/api/tickets?page=1&decision={decision}");
        let (_, page) = call(&app, get(&path)).await;
        assert_eq!(page["total"], 1, "{decision}: {page}");
        assert_eq!(page["tickets"][0]["number"], number);
    }
    let (_, page) = call(&app, get("/api/tickets?page=1&decision=changes_requested")).await;
    assert_eq!(page["total"], 0);
}
