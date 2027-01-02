use super::*;
use crate::{
    lifecycle::{poll_review, tests::drive},
    testing::Fake,
    ticket::State,
};

const RUN: u64 = 42;

fn failed(id: &str, run: Option<u64>) -> Feedback {
    Feedback {
        id: id.into(),
        kind: FeedbackKind::FailedCheck,
        author: "ci".into(),
        author_is_bot: false,
        body: "Check 'ci' failed".into(),
        path: None,
        line: None,
        node_id: None,
        thread_node_id: None,
        outdated: None,
        thread_root: None,
        thread_resolved: false,
        on_pr: None,
        ci_run: run,
        review: None,
        url: None,
        written_at: None,
    }
}

/// CI ends attempt `attempt` of `run` with the failed check `id`.
fn fails(fake: &Fake, id: &str, run: u64, attempt: u64) {
    let ended = CiRun {
        status: CiStatus::Completed,
        attempt,
    };
    fake.forge.state().ci_runs.insert(run, ended);
    fake.forge.add_feedback(failed(id, Some(run)));
}

async fn in_review() -> (Fake, Ticket) {
    let fake = Fake::new("").await;
    let ticket = drive(&fake, fake.claim(1).await).await;
    assert_eq!(ticket.state, State::AwaitingReview);
    (fake, ticket)
}

/// The ticket as stored, as the scheduler reads it for each poll.
fn stored(fake: &Fake, ticket: &Ticket) -> Ticket {
    fake.svc.store.get(ticket.id).unwrap().unwrap()
}

fn events(fake: &Fake, ticket: &Ticket, kind: &str) -> usize {
    let found = fake.svc.store.events_of_kind(ticket.id, kind);
    found.unwrap().len()
}

#[tokio::test]
async fn a_job_that_passes_the_second_time_costs_no_turn() {
    let (fake, ticket) = in_review().await;
    let turns = fake.prompts().len();
    fails(&fake, "check-1", RUN, 1);
    // The second poll finds the run going, and nothing failed.
    for _ in 0..2 {
        let ticket = poll_review(&fake.svc, stored(&fake, &ticket))
            .await
            .unwrap();
        assert_eq!(ticket.state, State::AwaitingReview);
        assert_eq!(ticket.review_rounds, 0);
    }
    assert_eq!(fake.forge.state().reruns, [RUN]);
    assert_eq!(events(&fake, &ticket, "CI_RERUN"), 1);
    assert_eq!(fake.prompts().len(), turns);
}

#[tokio::test]
async fn a_job_that_fails_twice_starts_one_round() {
    let (fake, ticket) = in_review().await;
    fails(&fake, "check-1", RUN, 1);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    fails(&fake, "check-2", RUN, 2);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AddressingReview);
    let ticket = drive(&fake, ticket).await;
    assert_eq!(ticket.review_rounds, 1);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AwaitingReview, "handled");
    assert_eq!(fake.forge.state().reruns, [RUN]);
}

/// One job failed while the others still run: GitHub takes no re-run yet.
#[tokio::test]
async fn waits_for_the_run_to_end_before_it_starts_the_jobs_again() {
    let (fake, ticket) = in_review().await;
    fails(&fake, "check-1", RUN, 1);
    let running = CiRun {
        status: CiStatus::Running,
        attempt: 1,
    };
    fake.forge.state().ci_runs.insert(RUN, running);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AwaitingReview);
    assert!(fake.forge.state().reruns.is_empty());

    let ended = CiRun {
        status: CiStatus::Completed,
        attempt: 1,
    };
    fake.forge.state().ci_runs.insert(RUN, ended);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AwaitingReview);
    assert_eq!(fake.forge.state().reruns, [RUN]);
}

#[tokio::test]
async fn a_review_that_comes_with_the_failure_is_not_delayed() {
    let (fake, ticket) = in_review().await;
    fails(&fake, "check-1", RUN, 1);
    fake.forge.add_feedback(Feedback {
        kind: FeedbackKind::Review,
        author: "me".into(),
        ..failed("review-7", None)
    });
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AddressingReview);
    assert!(fake.forge.state().reruns.is_empty());
}

#[tokio::test]
async fn a_check_of_another_app_goes_to_the_agent_at_once() {
    let (fake, ticket) = in_review().await;
    fails(&fake, "check-1", RUN, 1);
    fake.forge.add_feedback(failed("check-2", None));
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AddressingReview);
    assert!(fake.forge.state().reruns.is_empty());
}

#[tokio::test]
async fn a_refused_rerun_goes_to_the_agent_and_is_told_once() {
    let (fake, ticket) = in_review().await;
    let refusal = "Resource not accessible by personal access token (HTTP 403)";
    fake.forge.state().rerun_error = Some(refusal.into());
    fails(&fake, "check-1", RUN, 1);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AddressingReview);
    let ticket = drive(&fake, ticket).await;
    fake.forge.state().feedback.clear();
    fails(&fake, "check-2", RUN + 1, 1);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AddressingReview);
    assert_eq!(events(&fake, &ticket, "CI_RERUN_SKIPPED"), 1);
}

/// GitHub may list the old failure for a while after it took the re-run.
#[tokio::test]
async fn waits_while_github_still_shows_the_first_attempt() {
    let (fake, ticket) = in_review().await;
    fails(&fake, "check-1", RUN, 1);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    fails(&fake, "check-1", RUN, 1);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AwaitingReview);
    assert_eq!(fake.forge.state().reruns, [RUN]);
}

#[tokio::test]
async fn a_request_that_fails_for_a_passing_reason_is_made_again() {
    let (fake, ticket) = in_review().await;
    fake.forge.state().rerun_error = Some("API rate limit exceeded (HTTP 403)".into());
    fails(&fake, "check-1", RUN, 1);
    for _ in 0..2 {
        assert!(
            poll_review(&fake.svc, stored(&fake, &ticket))
                .await
                .is_err()
        );
    }
    assert_eq!(events(&fake, &ticket, "CI_RERUN_FAILED"), 1);
    assert_eq!(events(&fake, &ticket, "CI_RERUN_SKIPPED"), 0);
    fake.forge.state().rerun_error = None;
    let ticket = poll_review(&fake.svc, stored(&fake, &ticket))
        .await
        .unwrap();
    assert_eq!(ticket.state, State::AwaitingReview);
    assert_eq!(fake.forge.state().reruns, [RUN]);
    assert_eq!(events(&fake, &ticket, "CI_RERUN"), 1);
}

/// GitHub took the request, and its answer got lost.
#[tokio::test]
async fn a_run_that_is_already_going_again_is_waited_for() {
    let (fake, ticket) = in_review().await;
    fake.forge.state().rerun_error = Some("This workflow is already running (HTTP 403)".into());
    fails(&fake, "check-1", RUN, 1);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AwaitingReview);
    assert_eq!(events(&fake, &ticket, "CI_RERUN"), 1);
    assert_eq!(events(&fake, &ticket, "CI_RERUN_SKIPPED"), 0);
}

#[tokio::test]
async fn an_account_that_may_not_write_asks_for_no_rerun() {
    let (fake, ticket) = in_review().await;
    fake.svc.rights.clear();
    {
        let mut state = fake.forge.state();
        state.pushable_repos = vec!["bot/app".into()];
        state.triage_repos = vec!["me/app".into()];
    }
    fails(&fake, "check-1", RUN, 1);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AddressingReview);
    assert!(fake.forge.state().reruns.is_empty());
    // The settings say that it takes write access: no event on every ticket.
    assert_eq!(events(&fake, &ticket, "CI_RERUN_SKIPPED"), 0);
}

#[test]
fn each_run_gets_one_second_try() {
    let now = Utc::now();
    let run = |status, attempt| CiRun { status, attempt };
    let (seconds, minutes) = (now - Duration::seconds(30), now - Duration::minutes(11));
    let (just_now, long_ago) = (Some(Asked::Taken(seconds)), Some(Asked::Taken(minutes)));
    let ended = CiStatus::Completed;
    assert_eq!(next(run(ended, 1), None, now), Next::Rerun);
    // GitHub does not show the second attempt yet, or never will.
    assert_eq!(next(run(ended, 1), just_now, now), Next::Wait);
    assert_eq!(next(run(ended, 1), long_ago, now), Next::Fix);
    assert_eq!(next(run(ended, 2), just_now, now), Next::Fix);
    // A request that failed is made again, but not for ever.
    let failed = |at| Some(Asked::Failed(at));
    assert_eq!(next(run(ended, 1), failed(seconds), now), Next::Rerun);
    assert_eq!(next(run(ended, 1), failed(minutes), now), Next::Fix);
    // A person ran it again before the daemon looked.
    assert_eq!(next(run(ended, 2), None, now), Next::Fix);
    assert_eq!(next(run(CiStatus::Running, 1), None, now), Next::Wait);
    assert_eq!(next(run(CiStatus::Running, 2), long_ago, now), Next::Wait);
    // It waits for a person's approval, maybe for days.
    assert_eq!(next(run(CiStatus::Held, 1), None, now), Next::Fix);
}

/// A wait for reviewers whose comment is gone ends while a failed job gets its
/// second try: the page does not say that reviewers are still commenting.
#[tokio::test]
async fn a_rerun_ends_a_wait_whose_comments_are_gone() {
    let fake = Fake::with_project("", "review: {reviewers: [me], quiet_period: 10m}\n").await;
    let ticket = drive(&fake, fake.claim(1).await).await;
    fake.forge.add_feedback(Feedback {
        id: "line-7".into(),
        kind: FeedbackKind::LineComment,
        author: "me".into(),
        ..failed("line-7", None)
    });
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert!(ticket.review_quiet.wait.is_some());
    fake.forge.state().feedback.clear();
    fails(&fake, "check-1", RUN, 1);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AwaitingReview);
    assert_eq!(fake.forge.state().reruns, [RUN]);
    assert_eq!(ticket.review_quiet.wait, None);
    let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
    assert_eq!(stored.review_quiet.wait, None);
}

#[tokio::test]
async fn the_jobs_of_a_pull_request_inside_the_fork_start_again_there() {
    let fake = Fake::with_project("", "fork: bot/app\npromote: on_ready\n").await;
    let ticket = drive(&fake, fake.claim(1).await).await;
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    assert_eq!(ticket.pr_repo(), Some("bot/app"));
    fake.forge.state().ci_runs_repo = Some("bot/app".into());
    fails(&fake, "check-1", RUN, 1);
    let ticket = poll_review(&fake.svc, ticket).await.unwrap();
    assert_eq!(ticket.state, State::AwaitingReview);
    assert_eq!(ticket.review_rounds, 0);
    assert_eq!(fake.forge.state().reruns, [RUN]);
}
