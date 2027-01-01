//! Reviews posted from a second account (`review_token_env`), and reviews of the
//! bot's own pull requests (`pr_review.own`).

use super::*;
use crate::{settings::Settings, ticket::Origin};

/// The daemon reviews from `amaru-review`, with `pr_review` set to `extra`.
async fn apart(extra: &str) -> (Fake, Arc<Scheduler>) {
    let project = format!("pr_review: {{enabled: true, quiet_period: 0{extra}}}\n");
    let fake = Fake::reviewing_apart(&project).await;
    let scheduler = scheduler(&fake, Intake::Autonomous);
    settle(&scheduler).await;
    (fake, scheduler)
}

/// Pull request 300, which the bot opened.
async fn the_bots_own(fake: &Fake) {
    fake.push_pull(300, "parser.txt", "new").await;
    fake.update_pull(300, |p| p.author = "amaru-bot".into());
}

/// Only the review goes out from the second account: the fake takes its
/// verdict because that account did not open the pull request.
#[tokio::test]
async fn the_second_account_posts_the_review() {
    let (fake, scheduler) = apart(", verdict: true").await;
    fake.verdicts(&[CHANGES]);
    fake.push_pull(300, "parser.txt", "new").await;
    settle(&scheduler).await;
    let posted = reviews(&fake);
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].verdict, Verdict::RequestChanges);
    assert_eq!(fake.forge.state().review_authors, ["amaru-review"]);
    assert_eq!(fake.svc.reviewing_login().await.unwrap(), "amaru-review");
    let calls = fake.forge.state().login_calls;
    fake.svc.reviewing_login().await.unwrap();
    assert_eq!(
        fake.forge.state().login_calls,
        calls,
        "its login is read once"
    );
}

/// Without `own`, the bot's pull requests are not reviewed; with it, they are,
/// with a verdict, since the second account did not open them.
#[tokio::test]
async fn the_bots_own_pull_request_is_reviewed_only_when_asked() {
    let (fake, scheduler) = apart(", verdict: true").await;
    the_bots_own(&fake).await;
    settle(&scheduler).await;
    assert_eq!(reviews(&fake), [], "pr_review.own is off");
    let (fake, scheduler) = apart(", verdict: true, own: true").await;
    fake.verdicts(&[CHANGES]);
    the_bots_own(&fake).await;
    settle(&scheduler).await;
    let posted = reviews(&fake);
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].verdict, Verdict::RequestChanges);
}

/// A reviewing account that `review.reviewers` leaves out would post reviews
/// the ticket that opened the pull request never reads: none is started.
#[tokio::test]
async fn own_reviews_nothing_when_the_reviewer_is_not_one_of_the_reviewers() {
    let project =
        "review: {reviewers: [me]}\npr_review: {enabled: true, quiet_period: 0, own: true}\n";
    let fake = Fake::reviewing_apart(project).await;
    let scheduler = scheduler(&fake, Intake::Autonomous);
    settle(&scheduler).await;
    the_bots_own(&fake).await;
    settle(&scheduler).await;
    assert_eq!(reviews(&fake), []);
    assert!(fake.svc.store.recent(5).unwrap().is_empty());
}

/// With one account, a review of the bot's own pull request only comments:
/// GitHub refuses the author's verdict, as the fake does.
#[tokio::test]
async fn one_account_only_comments_on_its_own_pull_request() {
    let project = "pr_review: {verdict: true, quiet_period: 0}\n";
    let fake = Fake::with_project("", project).await;
    fake.forge.state().login = Some("amaru-bot".into());
    let mut settings = Settings::clone(&fake.svc.settings);
    settings.daemon.bot_login = Some("amaru-bot".into());
    let mut svc = Services::clone(&fake.svc);
    svc.settings = Arc::new(settings);
    fake.verdicts(&[CHANGES]);
    the_bots_own(&fake).await;
    let claimed = claim(&svc, "me/app#300", review_only()).await.unwrap();
    let Claimed::Queued(ticket) = claimed else {
        unreachable!("nothing has it yet");
    };
    let mut job = crate::lifecycle::Job::new(&svc, *ticket, None).unwrap();
    job.drive().await.unwrap();
    let posted = reviews(&fake);
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].verdict, Verdict::Comment);
    assert_eq!(fake.forge.state().review_authors, ["amaru-bot"]);
}

/// With `own`, the review of a pull request the bot opened runs beside the
/// ticket that opened it; never beside one that adopted someone's, and never
/// without `own`.
#[tokio::test]
async fn a_review_runs_beside_the_ticket_that_opened_the_pull_request() {
    for (own, origin, beside) in [
        (true, Origin::Autonomous, true),
        (true, Origin::Adopted, false),
        (false, Origin::Autonomous, false),
    ] {
        let extra = if own { ", own: true" } else { "" };
        let (fake, _) = apart(extra).await;
        the_bots_own(&fake).await;
        let mut work = fake.claim(1).await;
        work.work_on_pull(300);
        work.origin = origin;
        fake.svc.store.save(&mut work).unwrap();
        let claimed = claim(&fake.svc, "me/app#300", review_only()).await.unwrap();
        let what = format!("own: {own}, {origin:?}");
        assert_eq!(matches!(claimed, Claimed::Queued(_)), beside, "{what}");
        if let Claimed::Queued(review) = claimed {
            // Neither refuses the other when it goes on.
            let beside = fake
                .svc
                .reviews_beside_work(fake.svc.settings.project("me/app").unwrap());
            assert!(crate::db::may_share_pull(beside, &review, &work), "{what}");
        }
    }
}
