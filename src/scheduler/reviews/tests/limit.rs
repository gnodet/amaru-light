//! The most reviews of a project at work at once (`pr_review.max_open`).

use super::*;

/// The numbers of the pull requests the project has a review ticket for.
fn reviewed(fake: &Fake) -> Vec<u64> {
    let tickets = fake.svc.store.recent(10).unwrap();
    let mut numbers: Vec<u64> = tickets.iter().map(|t| t.number).collect();
    numbers.sort_unstable();
    numbers
}

fn of(fake: &Fake, number: u64) -> Ticket {
    let tickets = fake.svc.store.recent(10).unwrap();
    tickets.into_iter().find(|t| t.number == number).unwrap()
}

/// At the limit the intake takes the oldest pull request first and leaves the
/// other for a later poll; a review that waits for its author makes room.
#[tokio::test]
async fn the_oldest_is_reviewed_first_and_the_next_once_it_waits() {
    let (fake, scheduler) = reviewing(", max_open: 1, max_rounds: 2").await;
    fake.push_pull(301, "parser.txt", "later").await;
    fake.push_pull(300, "parser.txt", "first").await;
    scheduler.claim_reviews().await.unwrap();
    scheduler.claim_reviews().await.unwrap();
    assert_eq!(reviewed(&fake), [300], "one at work");
    assert_eq!(of(&fake, 300).state, State::Queued);
    settle(&scheduler).await;
    assert_eq!(of(&fake, 300).state, State::AwaitingReview);
    settle(&scheduler).await;
    assert_eq!(
        reviewed(&fake),
        [300, 301],
        "the waiting one does not count"
    );
}

/// A person may always claim a review, which then counts; the next round of a
/// review that waited is not held back by the limit either.
#[tokio::test]
async fn a_claim_and_a_next_round_go_past_the_limit() {
    let (fake, scheduler) = reviewing(", max_open: 1, max_rounds: 2, labels: [review]").await;
    fake.push_pull(300, "parser.txt", "one").await;
    fake.update_pull(300, |p| p.labels = vec!["review".into()]);
    settle(&scheduler).await;
    assert_eq!(of(&fake, 300).state, State::AwaitingReview);
    // No label: only a person asks for this one.
    fake.push_pull(301, "parser.txt", "mine").await;
    let claimed = claim(&fake.svc, "me/app#301", review_only()).await.unwrap();
    assert!(matches!(claimed, Claimed::Queued(_)));
    fake.push_pull(302, "parser.txt", "more").await;
    fake.update_pull(302, |p| p.labels = vec!["review".into()]);
    scheduler.claim_reviews().await.unwrap();
    assert_eq!(reviewed(&fake), [300, 301], "the claimed review counts");
    fake.push_pull(300, "parser.txt", "two").await;
    let polled = crate::lifecycle::poll_review(&fake.svc, of(&fake, 300)).await;
    let polled = polled.unwrap();
    assert_eq!(of(&fake, 301).state, State::Queued, "at the limit");
    assert_ne!(polled.state, State::AwaitingReview, "round 2 starts");
    settle(&scheduler).await;
    settle(&scheduler).await;
    let round = reviews(&fake)
        .into_iter()
        .filter(|r| r.body.contains("round 2"));
    assert_eq!(round.count(), 1, "#300 had its second round");
}
