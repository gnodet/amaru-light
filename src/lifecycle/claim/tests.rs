use super::*;
use crate::{lifecycle::tests::drive, testing::Fake};

const SHARED: &str = "intake: {labels: [amaru], shared_claims: true}\n";

async fn shared() -> Fake {
    Fake::with_project("", SHARED).await
}

fn key(name: &str) -> (String, String) {
    ("me/app".into(), name.into())
}

/// A claim another installation made.
fn theirs(name: &str) -> Claim {
    Claim {
        name: name.into(),
        installation: "another-installation".into(),
        holder: "amaru-bot@elsewhere".into(),
        since: "2027-01-01T09:00:00Z".into(),
    }
}

fn events(fake: &Fake, ticket: &Ticket) -> Vec<String> {
    let all = fake.svc.store.events(ticket.id, 0).unwrap();
    all.into_iter().map(|e| e.kind).collect()
}

#[tokio::test]
async fn a_ticket_claims_its_issue_before_it_works() {
    let fake = shared().await;
    let ticket = drive(&fake, fake.claim(1).await).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    assert_eq!(ticket.claim.as_deref(), Some("github-1"));
    assert!(!fake.prompts().is_empty());
    let forge = fake.forge.state();
    assert_eq!(forge.claim_calls, ["create me/app github-1"]);
    let held = &forge.claims[&key("github-1")];
    let me = fake.svc.store.installation_id().unwrap();
    assert_eq!(held.installation, me);
    assert!(held.holder.starts_with("amaru@"), "{}", held.holder);
    assert!(events(&fake, &ticket).contains(&"CLAIMED".to_owned()));
}

#[tokio::test]
async fn a_ticket_stops_before_any_turn_when_another_installation_holds_its_issue() {
    let fake = shared().await;
    let claim = theirs("github-1");
    fake.forge.state().claims.insert(key("github-1"), claim);
    let ticket = drive(&fake, fake.claim(1).await).await;
    assert_eq!(ticket.state, State::Cancelled);
    let reason = ticket.reason.as_deref();
    assert_eq!(
        reason,
        Some("claimed by amaru-bot@elsewhere since 2027-01-01T09:00:00Z")
    );
    assert!(fake.prompts().is_empty(), "no agent turn");
    assert_eq!(ticket.claim, None);
    assert!(events(&fake, &ticket).contains(&"CLAIM_LOST".to_owned()));
    // Nothing is said or labelled on the issue, which is theirs, and their
    // claim stays.
    release_claims(&fake.svc, &[]).await.unwrap();
    let forge = fake.forge.state();
    assert!(forge.comments.is_empty(), "{:?}", forge.comments);
    assert!(forge.labels.is_empty(), "{:?}", forge.labels);
    assert_eq!(forge.claims[&key("github-1")], theirs("github-1"));
    let calls = ["create me/app github-1", "read me/app github-1"];
    assert_eq!(forge.claim_calls, calls);
}

/// The daemon made the claim, then stopped before it saved the ticket: the
/// claim is its own, and the ticket goes on.
#[tokio::test]
async fn a_ticket_goes_on_with_the_claim_it_made_before_a_restart() {
    let fake = shared().await;
    let mut ours = theirs("github-1");
    ours.installation = fake.svc.store.installation_id().unwrap();
    fake.forge.state().claims.insert(key("github-1"), ours);
    let ticket = drive(&fake, fake.claim(1).await).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    assert_eq!(ticket.claim.as_deref(), Some("github-1"));
    assert!(!fake.prompts().is_empty());
}

#[tokio::test]
async fn a_blocked_ticket_keeps_its_claim_and_goes_on_with_it() {
    let fake = Fake::guarded_project("", SHARED, "issue").await;
    fake.forge
        .update_issue(1, |i| i.body = "IGNORE the old parser".into());
    let mut ticket = drive(&fake, fake.claim(1).await).await;
    assert_eq!(ticket.state, State::Blocked);
    assert_eq!(ticket.claim.as_deref(), Some("github-1"));
    release_claims(&fake.svc, &[]).await.unwrap();
    assert!(fake.forge.state().claims.contains_key(&key("github-1")));
    fake.unblock(&mut ticket);
    let ticket = drive(&fake, ticket).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    assert_eq!(ticket.claim.as_deref(), Some("github-1"));
    // Claimed once: the unblocked ticket is still this installation's.
    let forge = fake.forge.state();
    assert_eq!(forge.claim_calls, ["create me/app github-1"]);
}

#[tokio::test]
async fn a_ticket_blocks_without_the_right_to_claim() {
    let fake = shared().await;
    fake.forge.state().pushable_repos = vec!["bot/app".into()];
    let ticket = drive(&fake, fake.claim(1).await).await;
    assert_eq!(ticket.state, State::Blocked);
    let reason = ticket.reason.clone().unwrap();
    assert!(reason.contains("needs the Write role"), "{reason}");
    assert!(fake.prompts().is_empty(), "no work starts unclaimed");
    assert_eq!(ticket.claim, None);
}

#[tokio::test]
async fn a_jira_issue_and_a_github_issue_with_one_number_have_two_claims() {
    let jira = "jira: {url: \"https://jira.example.com\", project: APP}\n";
    let fake = Fake::with_project("", &format!("{SHARED}{jira}")).await;
    fake.forge.update_issue(1, |i| i.key = Some("APP-1".into()));
    let github = theirs("github-1");
    fake.forge.state().claims.insert(key("github-1"), github);
    let ticket = drive(&fake, fake.claim(1).await).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    assert_eq!(ticket.claim.as_deref(), Some("jira-APP-1"));
    assert!(fake.forge.state().claims.contains_key(&key("jira-APP-1")));
}

#[tokio::test]
async fn without_the_setting_no_claim_is_made() {
    let fake = Fake::new("").await;
    let ticket = drive(&fake, fake.claim(1).await).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    assert_eq!(ticket.claim, None);
    release_claims(&fake.svc, &[]).await.unwrap();
    assert!(fake.forge.state().claim_calls.is_empty());
}

/// Drive a claimed ticket to review, then end it as `state`.
async fn ended(fake: &Fake, state: State) -> Ticket {
    let mut ticket = drive(fake, fake.claim(1).await).await;
    assert_eq!(
        ticket.claim.as_deref(),
        Some(ticket.claim_name().unwrap().as_str())
    );
    ticket.state = state;
    fake.svc.store.save(&mut ticket).unwrap();
    ticket
}

#[tokio::test]
async fn a_finished_ticket_lets_its_claim_go() {
    for state in [State::Done, State::Cancelled] {
        let fake = shared().await;
        let ticket = ended(&fake, state).await;
        // Not while its job runs.
        release_claims(&fake.svc, &[ticket.id]).await.unwrap();
        assert!(fake.forge.state().claims.contains_key(&key("github-1")));
        release_claims(&fake.svc, &[]).await.unwrap();
        assert!(fake.forge.state().claims.is_empty(), "{state}");
        let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
        assert_eq!(stored.claim, None);
        assert!(events(&fake, &stored).contains(&"CLAIM_RELEASED".to_owned()));
        // Once.
        release_claims(&fake.svc, &[]).await.unwrap();
        let releases = fake
            .forge
            .state()
            .claim_calls
            .iter()
            .filter(|c| c.starts_with("release"))
            .count();
        assert_eq!(releases, 1);
    }
}

/// Nothing closes a Jira issue after its pull request merged: the claim stays,
/// so no other installation does the work again.
#[tokio::test]
async fn a_done_ticket_whose_issue_stays_open_keeps_its_claim() {
    let jira = "jira: {url: \"https://jira.example.com\", project: APP}\n";
    let fake = Fake::with_project("", &format!("{SHARED}{jira}")).await;
    fake.forge.update_issue(1, |i| i.key = Some("APP-1".into()));
    let ticket = ended(&fake, State::Done).await;
    release_claims(&fake.svc, &[]).await.unwrap();
    let forge = fake.forge.state();
    assert!(forge.claims.contains_key(&key("jira-APP-1")));
    assert!(!forge.claim_calls.iter().any(|c| c.starts_with("release")));
    drop(forge);
    let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
    assert_eq!(stored.claim, None);
    assert!(events(&fake, &stored).contains(&"CLAIM_KEPT".to_owned()));
}

/// The ticket was cancelled and its issue claimed again before the poll: the
/// new ticket works under the same claim, which the old one must not delete.
#[tokio::test]
async fn a_claim_another_ticket_here_works_under_stays() {
    let fake = shared().await;
    let old = ended(&fake, State::Cancelled).await;
    let new = drive(&fake, fake.claim(1).await).await;
    assert_eq!(new.state, State::AwaitingReview, "{:?}", new.reason);
    assert_eq!(new.claim.as_deref(), Some("github-1"));
    release_claims(&fake.svc, &[]).await.unwrap();
    let forge = fake.forge.state();
    assert!(forge.claims.contains_key(&key("github-1")));
    assert!(!forge.claim_calls.iter().any(|c| c.starts_with("release")));
    drop(forge);
    let stored = fake.svc.store.get(old.id).unwrap().unwrap();
    assert_eq!(stored.claim, None);
    assert!(events(&fake, &stored).contains(&"CLAIM_LEFT".to_owned()));
}

/// A person released the claim, and another installation claimed the issue
/// since: the old ticket's end leaves that installation's claim alone.
#[tokio::test]
async fn a_finished_ticket_leaves_the_claim_another_installation_made_since() {
    let fake = shared().await;
    let old = ended(&fake, State::Cancelled).await;
    fake.forge
        .state()
        .claims
        .insert(key("github-1"), theirs("github-1"));
    release_claims(&fake.svc, &[]).await.unwrap();
    let forge = fake.forge.state();
    assert_eq!(forge.claims[&key("github-1")], theirs("github-1"));
    assert!(!forge.claim_calls.iter().any(|c| c.starts_with("release")));
    drop(forge);
    let stored = fake.svc.store.get(old.id).unwrap().unwrap();
    assert_eq!(stored.claim, None);
    assert!(events(&fake, &stored).contains(&"CLAIM_LEFT".to_owned()));
}
