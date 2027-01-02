//! Rounds that the author of a reviewed pull request starts by answering the
//! review, and the wait for the author to finish (`pr_review.quiet_period`).

use super::*;
use crate::forge::FeedbackKind;

/// What `author` wrote in the thread that line comment `root` started.
fn in_thread(id: u64, root: u64, author: &str) -> Feedback {
    Feedback {
        id: format!("line-{id}"),
        thread_root: Some(root),
        author: author.into(),
        ..review_feedback("")
    }
}

/// The review's own comment on a line, as `amaru-bot` posted it.
fn the_reviews_thread() -> Feedback {
    in_thread(1, 1, "amaru-bot")
}

fn add(fake: &Fake, feedback: Vec<Feedback>) {
    fake.forge.state().feedback.extend(feedback);
}

fn payloads(fake: &Fake, kind: &str) -> Vec<serde_json::Value> {
    let events = fake
        .svc
        .store
        .events_of_kind(latest(fake).id, kind)
        .unwrap();
    events.into_iter().map(|e| e.payload).collect()
}

/// The author answers a finding without pushing: the next round reads the
/// answer, about the same commit, once. Neither another poll nor a restart
/// asks again.
#[tokio::test]
async fn an_answer_of_the_author_starts_a_round_about_it() {
    let (fake, scheduler) = reviewing_as_the_bot(", max_rounds: 3").await;
    let head = fake.push_pull(300, "parser.txt", "one").await;
    settle(&scheduler).await;
    assert_eq!(reviews(&fake).len(), 1);
    assert_eq!(latest(&fake).state, State::AwaitingReview);
    add(
        &fake,
        vec![the_reviews_thread(), in_thread(2, 1, "contributor")],
    );
    settle(&scheduler).await;
    settle(&scheduler).await;
    let posted = reviews(&fake);
    assert_eq!(posted.len(), 2, "the answer starts round 2");
    assert_eq!(posted[1].commit, head);
    assert!(posted[1].body.contains("round 2"), "{}", posted[1].body);
    let prompt = fake.prompts().pop().unwrap();
    assert!(prompt.contains("no commit is new since"), "{prompt}");
    let round = payloads(&fake, "ROUND_REQUESTED").pop().unwrap();
    assert_eq!(round["because"], "replies");
    assert_eq!(round["replies"], serde_json::json!(["line-2"]));
    settle(&scheduler).await;
    let again = restarted(&fake);
    settle(&again).await;
    settle(&again).await;
    assert_eq!(reviews(&fake).len(), 2, "the answer had its round");
    assert_eq!(latest(&fake).state, State::AwaitingReview);
}

/// What is no answer of the author to the review.
fn not_answers() -> Vec<Feedback> {
    let conversation = Feedback {
        id: "comment-9".into(),
        kind: FeedbackKind::Comment,
        path: None,
        line: None,
        ..in_thread(9, 9, "contributor")
    };
    let check = Feedback {
        id: "check-10".into(),
        kind: FeedbackKind::FailedCheck,
        thread_root: None,
        ..in_thread(10, 10, "ci")
    };
    vec![
        the_reviews_thread(),
        in_thread(2, 1, "someone"),
        in_thread(3, 1, "amaru-bot"),
        in_thread(4, 4, "someone"),
        in_thread(5, 4, "contributor"),
        conversation,
        check,
    ]
}

/// Only the author's answers in the threads of the review count: a reply of
/// someone else, a comment on the conversation, a failed check, the bot's own
/// comment, and the author's reply in a thread of someone else start nothing.
#[tokio::test]
async fn only_the_authors_answers_to_the_review_start_a_round() {
    let (fake, scheduler) = reviewing_as_the_bot(", max_rounds: 3").await;
    fake.push_pull(300, "parser.txt", "one").await;
    settle(&scheduler).await;
    assert_eq!(reviews(&fake).len(), 1);
    add(&fake, not_answers());
    for _ in 0..3 {
        settle(&scheduler).await;
    }
    assert_eq!(reviews(&fake).len(), 1, "nothing starts a round");
    assert_eq!(latest(&fake).state, State::AwaitingReview);
    assert_eq!(latest(&fake).review_quiet.wait, None);
}

/// Push back the times of the latest ticket's wait for its author by `since`
/// and `last` minutes: the clock moved on.
fn waited(fake: &Fake, (since, last): (i64, i64)) {
    let mut ticket = latest(fake);
    let wait = ticket.review_quiet.wait.as_mut().unwrap();
    wait.since -= chrono::Duration::minutes(since);
    wait.last -= chrono::Duration::minutes(last);
    fake.svc.store.save(&mut ticket).unwrap();
}

fn waits_until(fake: &Fake) -> Option<chrono::DateTime<chrono::Utc>> {
    let project = fake.svc.settings.project("me/app").unwrap();
    crate::lifecycle::waits_for_reviewers(project, &latest(fake))
}

/// The first review does not wait. Later, a push and an answer wait until
/// the author did neither for the quiet period, also across a restart, and
/// one round reads both.
#[tokio::test]
async fn the_next_round_waits_until_the_author_is_done() {
    let (fake, scheduler) = reviewing_as_the_bot(", max_rounds: 3, quiet_period: 10m").await;
    fake.push_pull(300, "parser.txt", "one").await;
    settle(&scheduler).await;
    assert_eq!(reviews(&fake).len(), 1, "the first review does not wait");
    let head = fake.push_pull(300, "parser.txt", "two").await;
    settle(&scheduler).await;
    assert_eq!(reviews(&fake).len(), 1, "waits for more");
    let first = latest(&fake).review_quiet.wait.unwrap();
    assert_eq!(first.seen, ["commits".to_owned(), format!("head:{head}")]);
    let until = waits_until(&fake).unwrap();
    assert_eq!(until, first.last + chrono::Duration::minutes(10));
    let waits = payloads(&fake, "ROUND_WAITS");
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0]["author"], true);

    answer_while_waiting(&fake, &scheduler, &first).await;
    let again = restarted(&fake);
    waited(&fake, (10, 10));
    settle(&again).await;
    settle(&again).await;
    let posted = reviews(&fake);
    assert_eq!(posted.len(), 2, "one round for the push and the answer");
    assert_eq!(posted[1].commit, head);
    let round = payloads(&fake, "ROUND_REQUESTED").pop().unwrap();
    assert_eq!(round["because"], "commits");
    assert_eq!(round["replies"], serde_json::json!(["line-2"]));
    assert_eq!(waits_until(&fake), None);
}

/// Five minutes into the wait that `first` began, the author answers the
/// review: the wait keeps its start and moves its end, and a restart keeps it.
async fn answer_while_waiting(
    fake: &Fake,
    scheduler: &Arc<Scheduler>,
    first: &crate::ticket::ReviewWait,
) {
    waited(fake, (5, 5));
    add(
        fake,
        vec![the_reviews_thread(), in_thread(2, 1, "contributor")],
    );
    settle(scheduler).await;
    assert_eq!(reviews(fake).len(), 1, "the answer starts the wait again");
    let moved = latest(fake).review_quiet.wait.unwrap();
    assert_eq!(moved.since, first.since - chrono::Duration::minutes(5));
    assert!(moved.last > first.last, "{moved:?}");
    assert_eq!(payloads(fake, "ROUND_WAITS").len(), 2);
    settle(&restarted(fake)).await;
    assert_eq!(reviews(fake).len(), 1);
    assert_eq!(latest(fake).review_quiet.wait.unwrap(), moved, "kept");
    assert_eq!(payloads(fake, "ROUND_WAITS").len(), 2, "nothing new");
}

/// An author who keeps pushing gets the round an hour after the first push.
#[tokio::test]
async fn an_hour_ends_the_wait_however_often_the_author_pushes() {
    let (fake, scheduler) = reviewing_as_the_bot(", max_rounds: 3, quiet_period: 10m").await;
    fake.push_pull(300, "parser.txt", "one").await;
    settle(&scheduler).await;
    fake.push_pull(300, "parser.txt", "two").await;
    settle(&scheduler).await;
    waited(&fake, (55, 0));
    fake.push_pull(300, "parser.txt", "three").await;
    settle(&scheduler).await;
    assert_eq!(reviews(&fake).len(), 1);
    let since = latest(&fake).review_quiet.wait.unwrap().since;
    assert_eq!(waits_until(&fake), Some(since + chrono::Duration::hours(1)));
    waited(&fake, (6, 0));
    settle(&scheduler).await;
    settle(&scheduler).await;
    assert_eq!(reviews(&fake).len(), 2, "the hour is over");
}

/// A review requested from the bot is how the author says they are done: the
/// round starts at once.
#[tokio::test]
async fn a_requested_review_does_not_wait_for_the_author() {
    let (fake, scheduler) = reviewing_as_the_bot(", max_rounds: 3, quiet_period: 10m").await;
    fake.push_pull(300, "parser.txt", "one").await;
    settle(&scheduler).await;
    let head = fake.push_pull(300, "parser.txt", "two").await;
    settle(&scheduler).await;
    assert!(latest(&fake).review_quiet.wait.is_some());
    fake.ask_review(300, "amaru-bot");
    settle(&scheduler).await;
    settle(&scheduler).await;
    let posted = reviews(&fake);
    assert_eq!(posted.len(), 2);
    assert_eq!(posted[1].commit, head);
    assert_eq!(latest(&fake).review_quiet.wait, None);
}

/// A scheduler of its own, as the daemon has after a restart.
fn restarted(fake: &Fake) -> Arc<Scheduler> {
    scheduler(fake, Intake::Autonomous)
}

/// alice's answer `id` in the review's thread, written `minutes` ago as
/// GitHub says.
fn answer_written(id: u64, minutes: i64) -> Feedback {
    let at = chrono::Utc::now() - chrono::Duration::minutes(minutes);
    Feedback {
        written_at: Some(at.to_rfc3339()),
        ..in_thread(id, 1, "contributor")
    }
}

/// The wait counts from when GitHub says an answer was written, not from when
/// the daemon first saw it: one written before the quiet period starts the
/// round at once, a recent one waits for the rest of it.
#[tokio::test]
async fn an_answer_waits_from_when_it_was_written() {
    let (fake, scheduler) = reviewing_as_the_bot(", max_rounds: 3, quiet_period: 10m").await;
    fake.push_pull(300, "parser.txt", "one").await;
    settle(&scheduler).await;
    add(&fake, vec![the_reviews_thread(), answer_written(2, 4)]);
    settle(&scheduler).await;
    assert_eq!(reviews(&fake).len(), 1, "six minutes are left");
    let wait = latest(&fake).review_quiet.wait.unwrap();
    let left = waits_until(&fake).unwrap() - chrono::Utc::now();
    assert!(left <= chrono::Duration::minutes(6), "{left} {wait:?}");
    assert!(left > chrono::Duration::minutes(5), "{left} {wait:?}");
    // That one is gone, and another one was written long ago.
    fake.forge.state().feedback.clear();
    add(&fake, vec![the_reviews_thread(), answer_written(3, 20)]);
    settle(&scheduler).await;
    settle(&scheduler).await;
    assert_eq!(reviews(&fake).len(), 2, "written long enough ago");
}
