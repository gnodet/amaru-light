//! The gates on deleting a merged ticket's branch, through the real path:
//! a ticket driven to its pull request, merged on the fake forge, and seen
//! merged by `poll_review`.

use super::*;
use crate::{
    forge::Forge,
    lifecycle::poll_review,
    testing::Fake,
    ticket::{BranchName, State},
    workflow::{
        builtin::DEFAULT_ID,
        records::{Item, Mapping},
    },
};

const BRANCH: &str = "amaru/1-add-a-feature";

fn deleted(fake: &Fake) -> Vec<(String, String)> {
    fake.forge.state().deleted_branches.clone()
}

fn pair(repo: &str, branch: &str) -> Vec<(String, String)> {
    vec![(repo.to_owned(), branch.to_owned())]
}

fn event(fake: &Fake, ticket: &Ticket, kind: &str) -> Option<serde_json::Value> {
    let events = fake.svc.store.events(ticket.id, 0).unwrap();
    events
        .into_iter()
        .find(|e| e.kind == kind)
        .map(|e| e.payload)
}

/// The branch the ticket still owes a delete, as stored.
fn owed(fake: &Fake, ticket: &Ticket) -> Option<String> {
    let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
    stored.branch_to_delete.map(|b| b.branch)
}

/// Drive issue #`number` to its pull request, merge it, and poll it.
async fn merged(fake: &Fake, number: u64) -> Ticket {
    let ticket = fake.drive(fake.claim(number).await).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    fake.forge.merge().await;
    let ticket = Box::pin(poll_review(&fake.svc, ticket)).await.unwrap();
    assert_eq!(ticket.state, State::Done);
    ticket
}

#[tokio::test]
async fn deletes_the_branch_from_the_fork_it_was_pushed_to() {
    let fake = Fake::with_project("", "fork: bot/app\n").await;
    let ticket = merged(&fake, 1).await;
    assert_eq!(deleted(&fake), pair("bot/app", BRANCH));
    let payload = event(&fake, &ticket, "BRANCH_DELETED").unwrap();
    assert_eq!(payload["gone_already"], false);
    let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
    assert!(
        stored.branch_to_delete.is_none(),
        "nothing owed after the delete"
    );
    // Nothing is tried again on later polls.
    delete_owed(&fake.svc, &[]).await.unwrap();
    assert_eq!(deleted(&fake).len(), 1);
}

#[tokio::test]
async fn deletes_the_branch_from_the_repository_itself_without_a_fork() {
    let fake = Fake::new("").await;
    merged(&fake, 1).await;
    assert_eq!(deleted(&fake), pair("me/app", BRANCH));
}

#[tokio::test]
async fn a_branch_gone_already_counts_as_deleted() {
    let fake = Fake::new("").await;
    // Upstream deletes head branches itself: the branch is gone already.
    fake.forge.state().deleted_branches = pair("me/app", BRANCH);
    let ticket = merged(&fake, 1).await;
    let payload = event(&fake, &ticket, "BRANCH_DELETED").unwrap();
    assert_eq!(payload["gone_already"], true);
    assert!(event(&fake, &ticket, "BRANCH_DELETE_FAILED").is_none());
    let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
    assert!(stored.branch_to_delete.is_none());
}

#[tokio::test]
async fn keeps_the_branch_when_the_project_says_so() {
    let fake = Fake::with_project("", "delete_merged_branches: false\n").await;
    let ticket = merged(&fake, 1).await;
    assert!(deleted(&fake).is_empty());
    assert!(ticket.branch_to_delete.is_none());
    assert!(event(&fake, &ticket, "BRANCH_DELETED").is_none());
}

#[tokio::test]
async fn a_failed_delete_is_tried_again_on_the_next_poll() {
    let fake = Fake::new("").await;
    fake.forge.state().delete_branch_errors = vec!["Bad Gateway (HTTP 502)".into()];
    let ticket = merged(&fake, 1).await;
    let payload = event(&fake, &ticket, "BRANCH_DELETE_FAILED").unwrap();
    assert!(payload["error"].as_str().unwrap().contains("HTTP 502"));
    assert_eq!(payload["will_retry"], true);
    assert!(ticket.worktree.is_none(), "the ticket was let go");
    assert_eq!(owed(&fake, &ticket).as_deref(), Some(BRANCH));
    delete_owed(&fake.svc, &[]).await.unwrap();
    assert_eq!(deleted(&fake), pair("me/app", BRANCH));
    assert_eq!(owed(&fake, &ticket), None);
}

#[tokio::test]
async fn a_delete_that_keeps_failing_is_given_up() {
    let fake = Fake::new("").await;
    let error = "Resource not accessible by integration (HTTP 403)".to_owned();
    fake.forge.state().delete_branch_errors = vec![error; 4];
    let ticket = merged(&fake, 1).await;
    for _ in 0..3 {
        delete_owed(&fake.svc, &[]).await.unwrap();
    }
    let events = fake.svc.store.events(ticket.id, 0).unwrap();
    let failures: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "BRANCH_DELETE_FAILED")
        .map(|e| e.payload["will_retry"].clone())
        .collect();
    assert_eq!(failures, [true, true, false], "tried {MAX_ATTEMPTS} times");
    assert_eq!(owed(&fake, &ticket), None);
    assert_eq!(fake.forge.state().delete_branch_errors.len(), 1);
}

#[tokio::test]
async fn never_deletes_the_branch_of_an_adopted_pull_request() {
    let fake = Fake::new("").await;
    fake.create_pr_ref(100).await;
    fake.forge.add_pr(crate::forge::NewPullRequest {
        branch: "fix-bug".into(),
        base: "main".into(),
        title: "Fix a bug".into(),
        body: "Details".into(),
    });
    let opts = crate::actions::ClaimOpts {
        analyze: false,
        review: false,
        agent: None,
        adopt_mode: Some(crate::ticket::AdoptMode::Takeover),
        effort: None,
        plan: None,
        workflow: None,
    };
    let url = "https://github.com/me/app/pull/100";
    let crate::actions::Claimed::Queued(ticket) =
        crate::actions::claim(&fake.svc, url, opts).await.unwrap()
    else {
        unreachable!("a new pull request is adopted")
    };
    let ticket = fake.drive(*ticket).await;
    assert_eq!(ticket.origin, Origin::Adopted);
    fake.forge.merge().await;
    let ticket = Box::pin(poll_review(&fake.svc, ticket)).await.unwrap();
    assert_eq!(ticket.state, State::Done);
    assert!(deleted(&fake).is_empty(), "{:?}", deleted(&fake));
    assert!(ticket.branch_to_delete.is_none());
}

/// Issue #2 depends on #1: its ticket stacks on #1's branch. #1 merges.
async fn stacked_parent_merged(fake: &Fake) -> (Ticket, Ticket) {
    let first = fake.drive(fake.claim(1).await).await;
    fake.forge.set_blocked_by(2, vec![1]);
    let second = fake.drive(fake.claim(2).await).await;
    assert_eq!(second.base.as_deref(), Some(BRANCH));
    fake.forge.merge_at(0).await;
    let first = Box::pin(poll_review(&fake.svc, first)).await.unwrap();
    assert_eq!(first.state, State::Done);
    (first, second)
}

#[tokio::test]
async fn waits_for_a_stacked_ticket_to_retarget() {
    let fake = Fake::new("").await;
    let (first, second) = Box::pin(stacked_parent_merged(&fake)).await;
    // The dependent still targets the branch: deleting it would close its
    // pull request.
    assert!(deleted(&fake).is_empty());
    assert!(event(&fake, &first, "BRANCH_DELETE_DEFERRED").is_some());
    assert_eq!(owed(&fake, &first).as_deref(), Some(BRANCH));
    delete_owed(&fake.svc, &[]).await.unwrap();
    assert!(deleted(&fake).is_empty(), "still in use");
    // The dependent retargets onto main from its own job.
    let second = Box::pin(poll_review(&fake.svc, second)).await.unwrap();
    let second = fake.drive(second).await;
    assert_eq!(second.base.as_deref(), Some("main"));
    // A job still running on the merged ticket keeps it for itself.
    delete_owed(&fake.svc, &[first.id]).await.unwrap();
    assert!(deleted(&fake).is_empty());
    delete_owed(&fake.svc, &[]).await.unwrap();
    assert_eq!(deleted(&fake), pair("me/app", BRANCH));
    assert_eq!(owed(&fake, &first), None);
    let events = fake.svc.store.events(first.id, 0).unwrap();
    let deferrals = events.iter().filter(|e| e.kind == "BRANCH_DELETE_DEFERRED");
    assert_eq!(deferrals.count(), 1, "recorded once, not on every poll");
}

#[tokio::test]
async fn an_owed_delete_is_dropped_when_the_setting_is_turned_off() {
    let fake = Fake::new("").await;
    let (first, _second) = Box::pin(stacked_parent_merged(&fake)).await;
    let mut settings = (*fake.svc.settings).clone();
    settings.projects[0].delete_merged_branches = false;
    let svc = Services {
        settings: std::sync::Arc::new(settings),
        ..(*fake.svc).clone()
    };
    delete_owed(&svc, &[]).await.unwrap();
    assert!(deleted(&fake).is_empty());
    assert_eq!(owed(&fake, &first), None);
}

#[tokio::test]
async fn a_workflow_driven_ticket_deletes_its_branch_too() {
    let fake = Fake::new("").await;
    let mapping = Mapping {
        item: Item::Issue,
        label: String::new(),
        workflow_id: DEFAULT_ID.into(),
    };
    fake.svc.store.set_mappings("me/app", &[mapping]).unwrap();
    let ticket = merged(&fake, 1).await;
    assert!(fake.svc.store.active_run(ticket.id).unwrap().is_none());
    assert_eq!(deleted(&fake), pair("me/app", BRANCH));
}

#[tokio::test]
async fn a_jira_ticket_deletes_its_branch_too() {
    let fake = Fake::jira().await;
    let ticket = merged(&fake, 1).await;
    let branch = ticket.branch.clone().unwrap();
    assert_eq!(deleted(&fake), pair("me/app", &branch));
}

/// The stacked child polls the merge and retargets onto main from its job.
async fn retargeted(fake: &Fake, child: Ticket) -> Ticket {
    let child = Box::pin(poll_review(&fake.svc, child)).await.unwrap();
    let child = fake.drive(child).await;
    assert_eq!(child.base.as_deref(), Some("main"));
    child
}

#[tokio::test]
async fn keeps_the_branch_while_the_forge_refuses_the_retarget() {
    let fake = Fake::new("").await;
    let (first, second) = Box::pin(stacked_parent_merged(&fake)).await;
    fake.forge.state().retarget_error = Some("Bad Gateway (HTTP 502)".into());
    let second = retargeted(&fake, second).await;
    // The pull request still targets the parent's branch on the forge.
    assert_eq!(
        second.retarget_pending.as_deref().map(BranchName::as_str),
        Some(BRANCH)
    );
    delete_owed(&fake.svc, &[]).await.unwrap();
    assert!(deleted(&fake).is_empty(), "deleting it would close the PR");
    // Still refused on the next poll: still kept.
    let second = Box::pin(poll_review(&fake.svc, second)).await.unwrap();
    delete_owed(&fake.svc, &[]).await.unwrap();
    assert!(deleted(&fake).is_empty());
    // The forge accepts it on a later poll; then the branch goes.
    fake.forge.state().retarget_error = None;
    let second = Box::pin(poll_review(&fake.svc, second)).await.unwrap();
    assert_eq!(second.retarget_pending, None);
    let pr = second.pr_number().unwrap();
    assert_eq!(fake.forge.state().retargets, [(pr, "main".to_owned())]);
    delete_owed(&fake.svc, &[]).await.unwrap();
    assert_eq!(deleted(&fake), pair("me/app", BRANCH));
    assert_eq!(owed(&fake, &first), None);
}

#[tokio::test]
async fn keeps_the_branch_while_the_retarget_call_is_in_flight() {
    let fake = Fake::new("").await;
    let (first, second) = Box::pin(stacked_parent_merged(&fake)).await;
    let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
    fake.forge.state().retarget_gate = Some(gate.clone());
    let id = second.id;
    let child = async { retargeted(&fake, second).await };
    let poller = async {
        // The child saved its new base and now waits on the forge.
        while fake.svc.store.get(id).unwrap().unwrap().base.as_deref() != Some("main") {
            tokio::task::yield_now().await;
        }
        delete_owed(&fake.svc, &[]).await.unwrap();
        let early = deleted(&fake);
        gate.add_permits(1);
        early
    };
    let (child, early) = tokio::join!(Box::pin(child), poller);
    assert!(early.is_empty(), "deleted while the retarget was in flight");
    assert_eq!(child.retarget_pending, None);
    delete_owed(&fake.svc, &[]).await.unwrap();
    assert_eq!(deleted(&fake), pair("me/app", BRANCH));
    assert_eq!(owed(&fake, &first), None);
}

#[tokio::test]
async fn a_cancelled_stacked_ticket_keeps_the_branch_its_pull_request_targets() {
    let fake = Fake::new("").await;
    let (first, second) = Box::pin(stacked_parent_merged(&fake)).await;
    // Cancelling leaves the child's pull request open, still on the branch.
    crate::actions::cancel(&fake.svc, second.id).await.unwrap();
    delete_owed(&fake.svc, &[]).await.unwrap();
    assert!(deleted(&fake).is_empty());
    assert_eq!(owed(&fake, &first).as_deref(), Some(BRANCH));
}

#[tokio::test]
async fn a_cancelled_claim_on_the_same_branch_keeps_its_work() {
    let fake = Fake::new("").await;
    let (first, child) = Box::pin(stacked_parent_merged(&fake)).await;
    // The issue is claimed again on the merged branch, then cancelled.
    let mut again = fake.claim(1).await;
    again.branch = Some(BRANCH.into());
    fake.svc.store.save(&mut again).unwrap();
    crate::actions::cancel(&fake.svc, again.id).await.unwrap();
    // The stacked child no longer holds it, the cancelled claim does.
    retargeted(&fake, child).await;
    delete_owed(&fake.svc, &[]).await.unwrap();
    assert!(deleted(&fake).is_empty(), "{:?}", deleted(&fake));
    assert_eq!(owed(&fake, &first).as_deref(), Some(BRANCH));
}

#[tokio::test]
async fn a_tickets_from_ticket_deletes_its_branch_too() {
    let fake = Fake::with_project("", "tickets_from: org/lib\n").await;
    let ticket = merged(&fake, 1).await;
    let branch = ticket.branch.clone().unwrap();
    assert_eq!(deleted(&fake), pair("me/app", &branch));
}

#[tokio::test]
async fn keeps_a_branch_a_stacked_pull_request_merged_into() {
    let fake = Fake::new("").await;
    let (first, second) = Box::pin(stacked_parent_merged(&fake)).await;
    // The child's pull request merges too before it retargets: it lands on
    // the parent's branch, not on main.
    fake.forge.merge_at(1).await;
    let second = Box::pin(poll_review(&fake.svc, second)).await.unwrap();
    assert_eq!(second.state, State::Done);
    delete_owed(&fake.svc, &[]).await.unwrap();
    let child_branch = second.branch.clone().unwrap();
    assert_eq!(deleted(&fake), pair("me/app", &child_branch));
    let payload = event(&fake, &first, "BRANCH_DELETE_SKIPPED").unwrap();
    assert_eq!(payload["branch"], BRANCH);
    assert_ne!(payload["tip"], payload["head"]);
    assert_eq!(owed(&fake, &first), None, "kept for good, not retried");
    // The branch, with the child's change, is still on the remote.
    let tip = fake.forge.branch_head("me/app", BRANCH).await.unwrap();
    assert_eq!(tip.as_deref(), payload["tip"].as_str());
}

#[tokio::test]
async fn a_cancelled_stacked_ticket_does_not_keep_a_fork_branch() {
    let fake = Fake::with_project("", "fork: bot/app\n").await;
    let (first, second) = Box::pin(stacked_parent_merged(&fake)).await;
    // Its pull request is based on upstream main, not on the fork branch.
    crate::actions::cancel(&fake.svc, second.id).await.unwrap();
    delete_owed(&fake.svc, &[]).await.unwrap();
    assert_eq!(deleted(&fake), pair("bot/app", BRANCH));
    assert_eq!(owed(&fake, &first), None);
}
