//! A person adopts a pull request that Amaru reviews.

use super::*;
use crate::{db::FollowUpStatus, forge::FeedbackKind, ticket::AdoptMode};

const ON_A_LINE: &str = r#"{"contract":2,"outcome":"completed","summary":"It breaks","outputs":{"verdict":"request_changes","comments":[
    {"path":"parser.txt","line":1,"body":"This never ends"}]}}"#;

fn adopt(mode: AdoptMode) -> ClaimOpts<'static> {
    ClaimOpts {
        adopt_mode: Some(mode),
        ..ClaimOpts::default()
    }
}

/// What GitHub lists after the reviews the fake took: each as a review from the
/// bot's account, and its line notes as threads of their own.
fn as_github_lists(fake: &Fake) {
    let mut state = fake.forge.state();
    let posted: Vec<NewReview> = state.reviews.iter().map(|(_, r)| r.clone()).collect();
    for (n, review) in posted.iter().enumerate() {
        let of = |id: String, kind, body: &str| Feedback {
            id,
            kind,
            author: "amaru-bot".into(),
            body: body.into(),
            path: None,
            line: None,
            ..review_feedback("")
        };
        state.feedback.push(of(
            format!("review-{n}"),
            FeedbackKind::Review,
            &review.body,
        ));
        for (i, note) in review.comments.iter().enumerate() {
            let mut line = of(
                format!("line-{n}{i}"),
                FeedbackKind::LineComment,
                &note.body,
            );
            (line.path, line.line) = (Some(note.path.clone()), Some(note.line));
            state.feedback.push(line);
        }
    }
}

/// A review of pull request 300 that posted a round with a line note, and
/// waits for the next push.
async fn reviewed() -> (Fake, Arc<Scheduler>, Ticket) {
    let (fake, scheduler) = reviewing(", max_rounds: 2, verdict: true").await;
    fake.forge.state().login = Some("amaru-bot".into());
    fake.verdicts(&[ON_A_LINE]);
    fake.push_pull(300, "parser.txt", "new").await;
    settle(&scheduler).await;
    assert_eq!(reviews(&fake).len(), 1);
    as_github_lists(&fake);
    let review = latest(&fake);
    assert_eq!(review.state, State::AwaitingReview);
    (fake, scheduler, review)
}

/// Claim the reviewed pull request 300 in a takeover: the review ends with a
/// link to the new ticket, which holds the review's findings to fix.
async fn taken_over(fake: &Fake, review: &Ticket) -> Ticket {
    let claimed = claim(&fake.svc, "me/app#300", adopt(AdoptMode::Takeover)).await;
    let Claimed::Queued(new) = claimed.unwrap() else {
        unreachable!("the review hands the pull request over");
    };
    let review = fake.svc.store.get(review.id).unwrap().unwrap();
    assert_eq!(review.state, State::Cancelled);
    assert_eq!(review.adopted_in(), Some(new.id));
    let reason = review.reason.clone().unwrap();
    assert_eq!(reason, format!("adopted in ticket {}", new.id));
    let link = (new.adopted_review(), new.goal());
    assert_eq!(link, (Some(review.id), Goal::Implement));
    let handed = fake.svc.store.follow_ups(new.id).unwrap();
    let bodies: Vec<&str> = handed.iter().map(|f| f.feedback.body.as_str()).collect();
    assert_eq!(bodies.len(), 2, "the review and its line note: {bodies:?}");
    let on_line = bodies.iter().any(|b| b.contains("This never ends"));
    assert!(on_line, "{bodies:?}");
    assert!(handed.iter().all(|f| f.status == FollowUpStatus::Fix));
    *new
}

/// The review ends with a link to the new ticket, which starts by fixing what
/// the review found; the intake does not review the pull request again.
#[tokio::test]
async fn a_takeover_ends_the_review_and_fixes_its_findings() {
    let (fake, scheduler, review) = Box::pin(reviewed()).await;
    let new = taken_over(&fake, &review).await;
    // Asked again, the claim answers with the new ticket.
    let again = claim(&fake.svc, "me/app#300", adopt(AdoptMode::Takeover)).await;
    let Claimed::Exists(same) = again.unwrap() else {
        unreachable!("the pull request has its ticket");
    };
    assert_eq!(same.id, new.id);
    let started = fake.prompts().len();
    let worked = fake.drive(new).await;
    // Its first turn fixes the findings, before any check runs.
    let prompt = fake.prompts().get(started).cloned().unwrap_or_default();
    let fixes = prompt.contains("received this feedback");
    assert!(fixes, "{:?}: {prompt}", worked.reason);
    assert!(prompt.contains("This never ends"), "{prompt}");
    fake.push_pull(300, "parser.txt", "newer").await;
    settle(&scheduler).await;
    assert_eq!(reviews(&fake).len(), 1, "nothing reviews it any more");
    let tickets = fake.svc.store.recent(10).unwrap();
    let reviewing = tickets.iter().filter(|t| t.goal() == Goal::Review);
    assert!(reviewing.map(|t| t.state).all(State::is_terminal));
}

/// A babysit the daemon cannot push for is refused before anything changes.
#[tokio::test]
async fn a_babysit_without_push_access_leaves_the_review_running() {
    let project = "fork: bot/app\npr_review: {enabled: true, quiet_period: 0, max_rounds: 2}\n";
    let fake = Fake::with_project("", project).await;
    let scheduler = super::super::super::tests::scheduler(&fake, Intake::Autonomous);
    fake.forge.state().pushable_repos = vec!["bot/app".into()];
    settle(&scheduler).await;
    fake.push_pull(300, "parser.txt", "new").await;
    settle(&scheduler).await;
    settle(&scheduler).await;
    let review = latest(&fake);
    assert_eq!(review.goal(), Goal::Review);
    let error = claim(&fake.svc, "me/app#300", adopt(AdoptMode::Babysit)).await;
    let error = error.unwrap_err().to_string();
    assert!(error.contains("use takeover instead"), "{error}");
    let after = fake.svc.store.get(review.id).unwrap().unwrap();
    assert_eq!((after.state, after.adopted_in()), (review.state, None));
    assert_eq!(fake.svc.store.recent(5).unwrap().len(), 1, "no new ticket");
}

/// A review that waits for a person to approve its post is handed over: the
/// approval no longer posts it.
#[tokio::test]
async fn a_handoff_during_a_round_posts_nothing_more() {
    let (fake, scheduler) = reviewing("").await;
    super::workflows::map_gated(&fake);
    super::workflows::push_labelled(&fake, 300, &["gated"]).await;
    settle(&scheduler).await;
    let review = latest(&fake);
    assert_eq!(review.state, State::Blocked, "{:?}", review.reason);
    let run = super::workflows::run_of(&fake, &review);
    let claimed = claim(&fake.svc, "me/app#300", adopt(AdoptMode::Babysit)).await;
    assert!(matches!(claimed.unwrap(), Claimed::Queued(_)));
    let store = &fake.svc.store;
    assert!(
        store
            .interventions(None, Some(run.id), true)
            .unwrap()
            .is_empty()
    );
    assert!(store.active_run(review.id).unwrap().is_none());
    for _ in 0..3 {
        settle(&scheduler).await;
    }
    assert_eq!(reviews(&fake), [], "the review was never posted");
    let review = store.get(review.id).unwrap().unwrap();
    assert_eq!(review.state, State::Cancelled);
}
