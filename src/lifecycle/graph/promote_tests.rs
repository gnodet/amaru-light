//! Fork-first tickets: the pull request inside the fork, Promote, the
//! approval of the drafts and the upstream pull request, with the fake forge,
//! the fake agent CLI and real git.

use super::*;
use crate::{
    actions,
    db::RunQuery,
    forge::{Forge, Target},
    lifecycle::poll_review,
    testing::{Ending, Fake},
    ticket::{PrRef, Ticket},
    workflow::{
        builtin::{CONTRIBUTOR_ID, DEFAULT_ID},
        records::{InterventionKind, Mapping},
    },
};
use serde_json::json;

const PROMOTE: &str = "fork: bot/app\npromote: on_ready\n";
const BRANCH: &str = "amaru/1-add-a-feature";
const DRAFT: &str = r#"{"contract":2,"outcome":"completed","summary":"Drafted the upstream texts","outputs":{"pr_body":"Adds the feature the issue asks for."}}"#;

async fn fork_first() -> Fake {
    Fake::with_project("", PROMOTE).await
}

fn last_run(fake: &Fake, ticket: &Ticket) -> Run {
    let query = RunQuery {
        ticket: Some(ticket.id),
        limit: 1,
        ..RunQuery::default()
    };
    fake.svc.store.runs(&query).unwrap().0.remove(0)
}

fn stored(fake: &Fake, ticket: &Ticket) -> Ticket {
    fake.svc.store.get(ticket.id).unwrap().unwrap()
}

fn own_pr(fake: &Fake, ticket: &Ticket) -> Option<PrRef> {
    ticket.pr(fake.svc.settings.project("me/app").unwrap())
}

fn pr(repo: &str, number: u64) -> Option<PrRef> {
    let repo = repo.to_owned();
    Some(PrRef { repo, number })
}

/// The open request of the ticket's run.
fn request(fake: &Fake, ticket: &Ticket) -> crate::workflow::records::Intervention {
    let run = last_run(fake, ticket);
    let mut open = fake
        .svc
        .store
        .interventions(None, Some(run.id), true)
        .unwrap();
    assert_eq!(open.len(), 1, "{open:?}");
    open.remove(0)
}

/// Drive issue #1 to its pull request inside the fork.
async fn in_review(fake: &Fake) -> Ticket {
    let ticket = fake.drive(fake.claim(1).await).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    ticket
}

/// Press Promote, and drive the ticket to the approval of the drafts.
async fn to_approval(fake: &Fake, ticket: &Ticket) -> Ticket {
    actions::promote(&fake.svc, ticket.id, "me").unwrap();
    fake.step_results(&[DRAFT]);
    let ticket = fake.drive(stored(fake, ticket)).await;
    assert_eq!(ticket.state, State::Blocked, "{:?}", ticket.reason);
    ticket
}

/// Approve the drafts and drive the ticket on.
async fn approve(fake: &Fake, ticket: &Ticket) -> Ticket {
    let id = request(fake, ticket).id;
    answer(&fake.svc, id, &json!({"approved": true}), "me")
        .await
        .unwrap();
    fake.drive(stored(fake, ticket)).await
}

/// The pull request inside the fork: its target, base and body, and the
/// fork synced before it.
fn assert_opened_inside_the_fork(fake: &Fake) {
    let forge = fake.forge.state();
    let inside = Target {
        upstream: "bot/app".into(),
        fork: None,
    };
    assert_eq!(forge.pr_states[0].target, Some(inside));
    let synced = [("bot/app".to_owned(), "main".to_owned())];
    assert_eq!(forge.synced_forks, synced);
    let body = &forge.prs[0].body;
    assert!(body.starts_with("Refs me/app#1\n"), "{body}");
    let closing = body.contains("Closes") || body.contains("Fixes");
    assert!(!closing, "{body}");
    assert_eq!(forge.prs[0].base, "main");
    let note = &forge.comments.last().unwrap().1;
    let promised = "on the fork, to be promoted upstream once approved";
    assert!(note.contains(promised), "{note}");
}

#[tokio::test]
async fn a_fork_first_ticket_opens_its_pull_request_inside_the_fork() {
    let fake = fork_first().await;
    // The fork lags behind upstream: publishing brings its base up first.
    let target = Target {
        upstream: "me/app".into(),
        fork: Some("bot/app".into()),
    };
    fake.forge.ensure_fork(&target).await.unwrap();
    fake.upstream_commit("new.txt", "new\n").await;
    let ticket = in_review(&fake).await;
    assert!(ticket.fork_first() && !ticket.promoted());
    assert_eq!(last_run(&fake, &ticket).workflow_id, CONTRIBUTOR_ID);
    assert_eq!(own_pr(&fake, &ticket), pr("bot/app", 100));
    assert_opened_inside_the_fork(&fake);
    assert!(!fake.upstream_has(BRANCH).await);
}

/// The upstream pull request a promotion opened, and what it said.
fn assert_promoted_upstream(fake: &Fake) {
    let forge = fake.forge.state();
    let upstream = Target {
        upstream: "me/app".into(),
        fork: Some("bot/app".into()),
    };
    assert_eq!(forge.pr_states[1].target, Some(upstream));
    assert_eq!(forge.heads[1], format!("bot:{BRANCH}"));
    let body = &forge.prs[1].body;
    let opens = "Adds the feature the issue asks for.\n\nFixes #1\n";
    assert!(body.starts_with(opens), "{body}");
    assert_eq!(forge.pr_states[0].ending, Ending::Closed);
    assert!(forge.created_issues.is_empty());
    let opened = "Amaru opened me/app#101 for this issue.".to_owned();
    assert!(forge.comments.contains(&(1, opened)));
    let closed = "Promoted to me/app#101.".to_owned();
    assert!(forge.comments.contains(&(100, closed)));
}

#[tokio::test]
async fn shows_the_drafts_and_opens_nothing_before_the_approval() {
    let fake = fork_first().await;
    let ticket = to_approval(&fake, &in_review(&fake).await).await;
    let asked = request(&fake, &ticket);
    assert_eq!(asked.kind, InterventionKind::Approval);
    let shown = &asked.request["shown"]["prepare_upstream.pr_body"];
    assert_eq!(shown, "Adds the feature the issue asks for.");
    let drafting = fake.prompts().last().unwrap().clone();
    let conversation = "conversation on the pull request inside the fork";
    assert!(drafting.contains(conversation), "{drafting}");
    assert_eq!(fake.forge.state().prs.len(), 1, "nothing public yet");
}

#[tokio::test]
async fn promotes_after_the_approval_and_finishes_on_the_upstream_merge() {
    let fake = fork_first().await;
    let ticket = to_approval(&fake, &in_review(&fake).await).await;
    let ticket = approve(&fake, &ticket).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    assert!(ticket.promoted());
    assert_eq!(own_pr(&fake, &ticket), pr("me/app", 101));
    assert_promoted_upstream(&fake);
    fake.forge.merge().await;
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    sync_run(&fake.svc, &ticket).unwrap();
    assert_eq!(ticket.state, State::Done);
}

#[tokio::test]
async fn a_rejected_promotion_goes_back_to_the_fork_with_the_comment() {
    let fake = fork_first().await;
    let ticket = to_approval(&fake, &in_review(&fake).await).await;
    let id = request(&fake, &ticket).id;
    let no = json!({"approved": false, "comment": "Mention the migration first"});
    answer(&fake.svc, id, &no, "me").await.unwrap();
    let ticket = fake.drive(stored(&fake, &ticket)).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    let guided = fake.prompts().last().unwrap().clone();
    assert!(guided.contains("Mention the migration first"), "{guided}");
    assert!(!ticket.promoted());
    assert_eq!(own_pr(&fake, &ticket), pr("bot/app", 100));
    assert_eq!(fake.forge.state().prs.len(), 1);
    // A second Promote and approval take the work upstream; the second
    // request does not repeat the first notice word for word.
    let ticket = to_approval(&fake, &ticket).await;
    let reason = ticket.reason.clone().unwrap_or_default();
    assert!(
        reason.contains("waits for an approval (round 2)"),
        "{reason}"
    );
    let ticket = approve(&fake, &ticket).await;
    assert!(ticket.promoted(), "{:?}", ticket.reason);
    assert_eq!(fake.forge.state().prs.len(), 2);
}

/// Promote stops after one forge call, then runs again: whatever the call,
/// one upstream pull request, and the fork one closed once.
async fn promotes_once_when(fault: &'static str) {
    let fake = fork_first().await;
    let ticket = to_approval(&fake, &in_review(&fake).await).await;
    fake.forge.state().fail_once.push(fault);
    let id = request(&fake, &ticket).id;
    answer(&fake.svc, id, &json!({"approved": true}), "me")
        .await
        .unwrap();
    let ticket = stored(&fake, &ticket);
    let mut job = crate::lifecycle::Job::new(&fake.svc, ticket, None).unwrap();
    let first = job.drive().await;
    let ticket = fake.drive(stored(&fake, job.ticket())).await;
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert!(ticket.promoted(), "{fault}: {first:?} {:?}", ticket.reason);
    assert_eq!(own_pr(&fake, &ticket), pr("me/app", 101), "{fault}");
    let forge = fake.forge.state();
    assert_eq!(forge.prs.len(), 2, "{fault}: one upstream pull request");
    assert_eq!(forge.pr_states[0].ending, Ending::Closed, "{fault}");
    let closes = forge
        .comments
        .iter()
        .filter(|c| c.1.starts_with("Promoted to"))
        .count();
    assert_eq!(closes, 1, "{fault}: the fork pull request closed once");
    let opened = "Amaru opened me/app#101 for this issue.";
    let told = forge.comments.iter().filter(|c| c.1 == opened).count();
    assert_eq!(told, 1, "{fault}: the issue told once");
    let promotion = ticket.promotion().unwrap();
    assert!(promotion.fork_pr_closed && promotion.announced, "{fault}");
}

#[tokio::test]
async fn promotes_once_after_a_failure_at_each_forge_call() {
    let faults = [
        "open_pr",
        "open_pr:after",
        "close_pr",
        "close_pr:after",
        "comment",
    ];
    for fault in faults {
        Box::pin(promotes_once_when(fault)).await;
    }
}

#[tokio::test]
async fn a_mapped_workflow_without_promote_blocks_a_fork_first_ticket() {
    let fake = fork_first().await;
    let mapping = Mapping {
        label: String::new(),
        workflow_id: DEFAULT_ID.into(),
    };
    fake.svc.store.set_mappings("me/app", &[mapping]).unwrap();
    let ticket = fake.drive(fake.claim(1).await).await;
    assert_eq!(ticket.state, State::Blocked);
    let reason = ticket.reason.clone().unwrap();
    assert!(
        reason.contains("workflow Default has no Promote step"),
        "{reason}"
    );
    assert!(fake.forge.state().prs.is_empty());
}

#[tokio::test]
async fn guidance_and_unblocking_do_not_approve_a_promotion() {
    let fake = fork_first().await;
    let ticket = to_approval(&fake, &in_review(&fake).await).await;
    actions::guide(&fake.svc, ticket.id, "Looks fine, ship it", "me")
        .await
        .unwrap();
    let ticket = fake.drive(stored(&fake, &ticket)).await;
    assert_eq!(ticket.state, State::Blocked);
    assert!(actions::resume(&fake.svc, ticket.id).await.is_err());
    assert_eq!(request(&fake, &ticket).kind, InterventionKind::Approval);
    assert_eq!(fake.forge.state().prs.len(), 1, "nothing opened upstream");
}

#[tokio::test]
async fn feedback_on_the_fork_pull_request_starts_a_review_round() {
    let fake = fork_first().await;
    let ticket = in_review(&fake).await;
    let mut item = crate::forge::Feedback {
        id: "line-7".into(),
        kind: crate::forge::FeedbackKind::LineComment,
        author: "me".into(),
        author_is_bot: false,
        body: "please rename".into(),
        path: Some("feature.txt".into()),
        line: Some(1),
        node_id: None,
        thread_node_id: None,
        thread_resolved: false,
        on_pr: None,
    };
    fake.forge.add_feedback(item.clone());
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AddressingReview);
    sync_run(&fake.svc, &ticket).unwrap();
    let ticket = fake.drive(ticket).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    assert_eq!(ticket.handled_feedback, ["line-7"]);
    item.id = "check-1".into();
    item.kind = crate::forge::FeedbackKind::FailedCheck;
    fake.forge.add_feedback(item);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AddressingReview);
    assert_eq!(own_pr(&fake, &ticket), pr("bot/app", 100));
}

#[tokio::test]
async fn a_merge_inside_the_fork_does_not_finish_the_ticket() {
    let fake = fork_first().await;
    let ticket = in_review(&fake).await;
    fake.forge.merge().await;
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    sync_run(&fake.svc, &ticket).unwrap();
    assert_eq!(ticket.state, State::AwaitingReview);
    let reason = ticket.reason.clone().unwrap();
    assert!(reason.contains("merged inside the fork"), "{reason}");
    // Promote still takes the work upstream.
    let ticket = approve(&fake, &to_approval(&fake, &ticket).await).await;
    assert!(ticket.promoted(), "{:?}", ticket.reason);
    assert_eq!(ticket.reason, None);
}

#[tokio::test]
async fn a_closed_fork_pull_request_ends_the_ticket() {
    let fake = fork_first().await;
    let ticket = in_review(&fake).await;
    fake.forge.close();
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::Cancelled);
}

#[tokio::test]
async fn promote_refuses_what_it_cannot_promote() {
    let fake = fork_first().await;
    let ticket = fake.claim(1).await;
    let error = actions::promote(&fake.svc, ticket.id, "me").unwrap_err();
    assert!(error.to_string().contains("QUEUED"), "{error}");
    let ticket = fake.drive(ticket).await;
    let mut stacked = stored(&fake, &ticket);
    stacked.stacked_on = Some(2);
    fake.svc.store.save(&mut stacked).unwrap();
    let mut parent = fake.claim(2).await;
    parent.state = State::AwaitingReview;
    fake.svc.store.save(&mut parent).unwrap();
    let error = actions::promote(&fake.svc, ticket.id, "me").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("me/app#2, which is AWAITING_REVIEW"),
        "{error}"
    );
    parent.state = State::Done;
    fake.svc.store.save(&mut parent).unwrap();
    actions::promote(&fake.svc, ticket.id, "me").unwrap();
    let error = actions::promote(&fake.svc, ticket.id, "me").unwrap_err();
    assert!(error.to_string().contains("IMPLEMENTING"), "{error}");
}

#[tokio::test]
async fn promote_refuses_a_ticket_that_is_not_fork_first_or_promoted_already() {
    let fake = Fake::with_project("", "fork: bot/app\n").await;
    let ticket = fake.drive(fake.claim(1).await).await;
    let error = actions::promote(&fake.svc, ticket.id, "me").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("does not work on the fork first"),
        "{error}"
    );
    let fake = fork_first().await;
    let ticket = approve(&fake, &to_approval(&fake, &in_review(&fake).await).await).await;
    let error = actions::promote(&fake.svc, ticket.id, "me").unwrap_err();
    assert!(error.to_string().contains("promoted already"), "{error}");
}

#[tokio::test]
async fn an_issue_with_an_open_pull_request_is_adopted_and_works_upstream() {
    let fake = fork_first().await;
    fake.create_pr_ref(50).await;
    let existing = crate::forge::PullRequest {
        number: 50,
        url: "https://example.com/pr/50".into(),
        open: true,
        merged: false,
        author: String::new(),
        head_sha: "ext".into(),
        head_ref: "fix-branch".into(),
        head_repo: "me/app".into(),
        maintainer_can_modify: false,
        mergeable: None,
        updated_at: String::new(),
        review_comments: 0,
    };
    fake.forge.add_external_pr(1, existing);
    let mut ticket = fake.claim(1).await;
    assert!(ticket.fork_first());
    ticket.impl_data_mut_or_err().unwrap().adopt_mode = Some(crate::ticket::AdoptMode::Babysit);
    fake.svc.store.save(&mut ticket).unwrap();
    let ticket = fake.drive(ticket).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    assert!(!ticket.fork_first());
    assert_eq!(own_pr(&fake, &ticket), pr("me/app", 50));
    let run = last_run(&fake, &ticket);
    assert_eq!(run.workflow_id, crate::workflow::builtin::ADOPT_ID);
}

/// A fork-first ticket that reaches the classic pipeline, as one started
/// before workflows existed, stops instead of publishing upstream.
#[tokio::test]
async fn the_classic_pipeline_refuses_a_fork_first_ticket() {
    let fake = fork_first().await;
    let mut ticket = fake.claim(1).await;
    ticket.state = State::Publishing;
    ticket.branch = Some(BRANCH.into());
    ticket.base = Some("main".into());
    fake.svc.store.save(&mut ticket).unwrap();
    let ticket = fake.drive(ticket).await;
    assert_eq!(ticket.state, State::Blocked);
    let reason = ticket.reason.clone().unwrap();
    assert!(
        reason.contains("only a workflow with a Promote step"),
        "{reason}"
    );
    assert!(fake.forge.state().prs.is_empty());
}
