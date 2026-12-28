use crate::{
    changes::Notice,
    scheduler::{
        Intake, Scheduler,
        tests::{api, comment, kinds, review_feedback, settle, states},
    },
    testing::{Fake, told},
    ticket::{State, Ticket},
};
use chrono::Utc;
use std::{path::PathBuf, sync::Arc, time::Duration};

fn failing(fake: &Fake) -> PathBuf {
    fake.dir.path().join("agent/fail")
}

fn ticket(fake: &Fake) -> Ticket {
    fake.svc.store.recent(1).unwrap().remove(0)
}

fn rests_ended(fake: &Fake) -> usize {
    let kinds = kinds(fake, ticket(fake).id);
    kinds.iter().filter(|k| *k == "REST_ENDED").count()
}

/// A scheduler whose tickets rest an hour after each error.
fn patient(fake: &Fake) -> Arc<Scheduler> {
    let mut scheduler = Scheduler::new(Arc::clone(&fake.svc), Intake::Autonomous);
    scheduler.retry_pauses = vec![Duration::from_secs(3600); 4];
    Arc::new(scheduler)
}

/// Issue 1 at rest after its first turn failed, with an agent that works again.
async fn at_rest(fake: &Fake) -> Arc<Scheduler> {
    fake.forge.update_issue(1, |_| {});
    std::fs::write(failing(fake), "").unwrap();
    let scheduler = patient(fake);
    settle(&scheduler).await;
    assert!(scheduler.resting(ticket(fake).id));
    std::fs::remove_file(failing(fake)).unwrap();
    scheduler
}

/// Issue 1 at rest after the turn for a first review failed.
async fn at_rest_in_review(fake: &Fake) -> Arc<Scheduler> {
    fake.forge.update_issue(1, |_| {});
    let scheduler = patient(fake);
    settle(&scheduler).await;
    assert_eq!(states(fake), [(1, State::AwaitingReview)]);
    std::fs::write(failing(fake), "").unwrap();
    fake.forge.add_feedback(review_feedback("line-1"));
    settle(&scheduler).await;
    assert!(scheduler.resting(ticket(fake).id));
    scheduler
}

#[tokio::test]
async fn guidance_ends_the_rest() {
    let fake = Fake::new("").await;
    let scheduler = at_rest(&fake).await;
    let id = ticket(&fake).id;
    crate::actions::guide(&fake.svc, id, "Try it again", "web")
        .await
        .unwrap();
    settle(&scheduler).await;
    assert_eq!(states(&fake), [(1, State::AwaitingReview)]);
    assert!(fake.prompts().last().unwrap().contains("Try it again"));
}

#[tokio::test]
async fn only_a_reviewers_comment_ends_the_rest() {
    let fake = Fake::new("").await;
    let scheduler = at_rest(&fake).await;
    let say = |c| fake.forge.state().issue_comments.push(c);
    say(comment("1", "stranger", "Me too"));
    say(comment("2", "me", "Amaru stopped on this"));
    let mut old = comment("3", "me", "Said before it was tried");
    old.1.created_at = "2020-01-01T00:00:00Z".into();
    say(old);
    settle(&scheduler).await;
    assert!(scheduler.resting(ticket(&fake).id));
    assert_eq!(rests_ended(&fake), 0);

    say(comment("4", "me", "The service is back"));
    settle(&scheduler).await;
    assert_eq!(states(&fake), [(1, State::AwaitingReview)]);
    let prompts = fake.prompts();
    let last = prompts.last().unwrap();
    assert!(last.contains("The service is back"), "{last}");
    assert!(!last.contains("Me too"), "{last}");
}

#[tokio::test]
async fn a_new_review_ends_the_rest() {
    let fake = Fake::new("").await;
    let scheduler = at_rest_in_review(&fake).await;
    std::fs::remove_file(failing(&fake)).unwrap();
    let mut stranger = review_feedback("line-2");
    stranger.author = "stranger".into();
    fake.forge.add_feedback(stranger);
    settle(&scheduler).await;
    // The round it rests in is no news, and neither is a stranger's comment.
    assert!(scheduler.resting(ticket(&fake).id));

    fake.forge.add_feedback(review_feedback("line-3"));
    settle(&scheduler).await;
    assert!(!scheduler.resting(ticket(&fake).id));
    assert_eq!(rests_ended(&fake), 1);
    let handled = ticket(&fake).handled_feedback;
    assert!(handled.contains(&"line-3".to_owned()), "{handled:?}");
}

/// The agent fails again each time: what a person said is no news then.
#[tokio::test]
async fn each_word_of_a_person_ends_one_rest() {
    let fake = Fake::new("").await;
    let scheduler = at_rest_in_review(&fake).await;
    let id = ticket(&fake).id;
    let reply = comment("1", "me", "Go on");
    fake.forge.state().issue_comments.push(reply);
    fake.forge.add_feedback(review_feedback("line-2"));
    crate::actions::guide(&fake.svc, id, "Try it again", "web")
        .await
        .unwrap();
    for _ in 0..6 {
        settle(&scheduler).await;
    }
    assert!(scheduler.resting(id));
    let ended = rests_ended(&fake);
    assert!((1..=3).contains(&ended), "{ended}");
    settle(&scheduler).await;
    assert_eq!(rests_ended(&fake), ended);
    assert_eq!(states(&fake), [(1, State::AddressingReview)]);
}

/// Another turn would only be refused too: the comment waits for the reset.
#[tokio::test]
async fn nothing_ends_the_wait_for_a_usage_limit() {
    let fake = Fake::new("").await;
    let scheduler = at_rest(&fake).await;
    let id = ticket(&fake).id;
    fake.limit(3_600, "");
    crate::actions::retry(&fake.svc, id).await.unwrap();
    settle(&scheduler).await;
    assert_eq!(fake.svc.store.usage_limits().unwrap().len(), 1);
    let failed = anyhow::anyhow!("no connection");
    let pauses = [Duration::from_secs(3600)];
    let now = crate::db::now();
    crate::scheduler::lock(&fake.svc.errors)
        .entry(id)
        .or_default()
        .add(&failed, &now, &pauses);
    let reply = comment("1", "me", "Go on");
    fake.forge.state().issue_comments.push(reply);
    let turns = fake.turns().len();
    settle(&scheduler).await;
    assert!(scheduler.resting(id));
    assert_eq!(fake.turns().len(), turns);
    let account = &fake.svc.store.usage_limits().unwrap()[0].account;
    assert!(fake.svc.store.clear_usage_limit(account).unwrap());
    settle(&scheduler).await;
    assert!(fake.prompts().last().unwrap().contains("Go on"));
}

/// The rest ends by itself before the next poll: the comment is taken too.
#[tokio::test]
async fn a_comment_at_the_end_of_the_rest_is_not_lost() {
    let fake = Fake::new("").await;
    fake.forge.update_issue(1, |_| {});
    std::fs::write(failing(&fake), "").unwrap();
    let mut scheduler = Scheduler::new(Arc::clone(&fake.svc), Intake::Autonomous);
    scheduler.retry_pauses = vec![Duration::ZERO; 4];
    let scheduler = Arc::new(scheduler);
    settle(&scheduler).await;
    std::fs::remove_file(failing(&fake)).unwrap();
    let reply = comment("1", "me", "The service is back");
    fake.forge.state().issue_comments.push(reply);
    let id = ticket(&fake).id;
    crate::actions::guide(&fake.svc, id, "Mind the docs", "web")
        .await
        .unwrap();
    // Another ticket's job ends first: that starts nothing unread.
    scheduler.dispatch(Utc::now()).unwrap();
    assert!(!scheduler.is_running(id));
    settle(&scheduler).await;
    let prompts = fake.prompts();
    let last = prompts.last().unwrap();
    assert!(last.contains("The service is back"), "{last}");
    assert!(last.contains("Mind the docs"), "{last}");
}

/// The planner has a session of its own, which a failed turn takes with it: the
/// next try is told again.
#[tokio::test]
async fn a_comment_outlives_the_try_that_fails_again() {
    let effort = "plan: on\n";
    let fake = Fake::with_project("", effort).await;
    let scheduler = at_rest(&fake).await;
    std::fs::write(failing(&fake), "").unwrap();
    let reply = comment("1", "me", "Use Postgres");
    fake.forge.state().issue_comments.push(reply);
    settle(&scheduler).await;
    let id = ticket(&fake).id;
    assert!(scheduler.resting(id));
    settle(&scheduler).await;
    assert_eq!(rests_ended(&fake), 1, "told once");

    std::fs::remove_file(failing(&fake)).unwrap();
    let before = fake.prompts().len();
    crate::actions::retry(&fake.svc, id).await.unwrap();
    settle(&scheduler).await;
    let prompts = fake.prompts();
    let told = |p: &String| p.contains("Use Postgres");
    assert!(prompts[before..].iter().any(told), "{prompts:#?}");
}

/// A comment on a Jira issue is never read, and the page must not ask for one.
#[tokio::test]
async fn asks_for_a_reviewer_only_where_one_is_heard() {
    let fake = Fake::jira().await;
    let _scheduler = at_rest(&fake).await;
    let mut resting = ticket(&fake);
    let heard =
        |t: &Ticket| serde_json::to_value(fake.svc.rests(t)).unwrap()["hears_reviewers"].clone();
    assert_eq!(heard(&resting), false);
    resting.pr_number = Some(7);
    assert_eq!(heard(&resting), true);
}

/// A comment read just as a person cancels the ticket does not bring it back.
#[tokio::test]
async fn a_comment_does_not_revive_a_cancelled_ticket() {
    let fake = Fake::new("").await;
    let scheduler = at_rest(&fake).await;
    let stale = ticket(&fake);
    crate::actions::cancel(&fake.svc, stale.id).await.unwrap();
    let reply = comment("1", "me", "Go on");
    fake.forge.state().issue_comments.push(reply);
    scheduler.hear(&stale).await.unwrap();
    assert_eq!(states(&fake), [(1, State::Cancelled)]);

    // And a retry does not leave it at rest.
    crate::actions::retry(&fake.svc, stale.id).await.unwrap();
    settle(&scheduler).await;
    assert!(!scheduler.resting(stale.id));
    assert_eq!(states(&fake), [(1, State::AwaitingReview)]);
}

/// A rest without a connection is not one after an error of the ticket's.
#[tokio::test]
async fn says_that_the_ticket_rests_for_a_connection() {
    let fake = Fake::new("").await;
    fake.forge.update_issue(1, |_| {});
    let scheduler = patient(&fake);
    fake.claim(1).await;
    fake.forge.state().outage = Some("error connecting to api.github.com");
    settle(&scheduler).await;
    let shown = serde_json::to_value(fake.svc.rests(&ticket(&fake))).unwrap();
    assert_eq!(shown["offline"], true);
    assert_eq!(shown["errors"], 0);
}

#[tokio::test]
async fn says_why_the_ticket_rests_and_until_when() {
    let fake = Fake::new("").await;
    let scheduler = at_rest(&fake).await;
    let mut resting = ticket(&fake);
    let shown = serde_json::to_value(fake.svc.rests(&resting)).unwrap();
    assert_eq!(shown["errors"], 1);
    assert_eq!(shown["offline"], false);
    assert_eq!(shown["hears_reviewers"], true);
    let error = shown["error"].as_str().unwrap();
    assert!(error.contains("API overloaded"), "{error}");
    let until: chrono::DateTime<chrono::Utc> = shown["until"].as_str().unwrap().parse().unwrap();
    let left = until - chrono::Utc::now();
    assert!((3_500..=3_600).contains(&left.num_seconds()), "{left}");

    resting.state = State::Cancelled;
    assert!(fake.svc.rests(&resting).is_none());
    let id = resting.id;
    crate::actions::retry(&fake.svc, id).await.unwrap();
    settle(&scheduler).await;
    assert!(fake.svc.rests(&ticket(&fake)).is_none());
}

/// What the page shows of the ticket's rest.
async fn shown(fake: &Fake) -> serde_json::Value {
    let path = format!("/api/tickets/{}", ticket(fake).id);
    api(fake, &path).await["waits_after_error"].clone()
}

/// The page does not poll: it asks again only for what it is told of, and the
/// rest is not in the ticket's row.
#[tokio::test]
async fn tells_the_page_when_a_rest_starts_and_a_person_ends_it() {
    let fake = Fake::new("").await;
    let mut reader = fake.svc.store.changes().read(None);
    let scheduler = at_rest(&fake).await;
    let id = ticket(&fake).id;
    let row = Notice::Ticket { id };
    let events = fake.svc.store.events(id, 0).unwrap();
    let error = events.iter().find(|e| e.kind == "ERROR").unwrap().id;
    let all = told(&mut reader).await;
    let recorded = |n: &Notice| matches!(n, Notice::Events { last, .. } if *last == error);
    let at = all.iter().position(recorded).unwrap();
    assert!(all[at..].contains(&row), "{all:?}");
    assert_eq!(shown(&fake).await["errors"], 1);

    // A person says something.
    crate::actions::guide(&fake.svc, id, "Try it again", "web")
        .await
        .unwrap();
    told(&mut reader).await;
    scheduler.hear(&ticket(&fake)).await.unwrap();
    assert!(told(&mut reader).await.contains(&row));
    assert!(shown(&fake).await.is_null());
}

/// Its time is over, or a person asks for a retry.
#[tokio::test]
async fn tells_the_page_when_a_rest_is_over() {
    let fake = Fake::new("").await;
    let scheduler = at_rest(&fake).await;
    let id = ticket(&fake).id;
    let row = Notice::Ticket { id };
    let mut reader = fake.svc.store.changes().read(None);
    told(&mut reader).await;
    scheduler.end_rested(id);
    assert_eq!(told(&mut reader).await, std::slice::from_ref(&row));
    assert!(shown(&fake).await.is_null());

    let failed = anyhow::anyhow!("no connection");
    crate::scheduler::lock(&fake.svc.errors)
        .entry(id)
        .or_default()
        .add(&failed, &crate::db::now(), &[Duration::from_secs(3600); 4]);
    assert!(!shown(&fake).await.is_null());
    crate::actions::retry(&fake.svc, id).await.unwrap();
    told(&mut reader).await;
    scheduler.drain_retries();
    assert_eq!(told(&mut reader).await, [row]);
    assert!(shown(&fake).await.is_null());
}
