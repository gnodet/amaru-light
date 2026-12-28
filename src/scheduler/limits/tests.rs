//! Tickets on an account that ran out of usage, through the scheduler.

use crate::{
    db::UsageLimit,
    forge::{Feedback, FeedbackKind},
    scheduler::{
        Intake, Scheduler,
        tests::{add_project, kinds, open, scheduler, settle, states},
    },
    testing::Fake,
    ticket::{State, Ticket},
};
use chrono::{Duration, Utc};
use std::sync::Arc;

const HOUR: u32 = 3_600;

fn feedback() -> Feedback {
    Feedback {
        id: "line-7".into(),
        kind: FeedbackKind::LineComment,
        author: "me".into(),
        author_is_bot: false,
        body: "please rename".into(),
        path: Some("feature.txt".into()),
        line: Some(1),
        node_id: Some("node-line-7".into()),
        thread_node_id: Some("PRRT-line-7".into()),
        outdated: None,
        thread_root: None,
        thread_resolved: false,
        on_pr: None,
        ci_run: None,
        review: None,
        url: None,
    }
}

/// Issue 1 with its pull request open, in the session `sess-1`.
async fn in_review(fake: &Fake) -> Arc<Scheduler> {
    fake.forge.update_issue(1, |_| {});
    let scheduler = scheduler(fake, Intake::Autonomous);
    settle(&scheduler).await;
    assert_eq!(states(fake), [(1, State::AwaitingReview)]);
    scheduler
}

fn ticket(fake: &Fake) -> Ticket {
    open(fake, 1).unwrap()
}

fn the_limit(fake: &Fake) -> UsageLimit {
    let mut limits = fake.svc.store.usage_limits().unwrap();
    assert_eq!(limits.len(), 1, "{limits:?}");
    limits.remove(0)
}

/// What the operator's "Try now" does.
fn try_now(fake: &Fake) {
    let account = the_limit(fake).account;
    assert!(fake.svc.store.clear_usage_limit(&account).unwrap());
}

fn count(kinds: &[String], kind: &str) -> usize {
    kinds.iter().filter(|k| *k == kind).count()
}

/// Poll until the pull request waits for a review again; with `restart`,
/// each poll is by a daemon that just started. The agent refuses a turn that
/// starts too early, so a wait that is too short shows as one turn more.
async fn until_reviewed(fake: &Fake, mut scheduler: Arc<Scheduler>, restart: bool) {
    for _ in 0..150 {
        if ticket(fake).state == State::AwaitingReview {
            return;
        }
        if restart {
            scheduler = crate::scheduler::tests::scheduler(fake, Intake::Autonomous);
        }
        settle(&scheduler).await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert_eq!(ticket(fake).state, State::AwaitingReview);
}

/// A limit hit in a review round: one refused turn, a wait, and one turn that
/// resumes the session.
async fn a_round_waits_for_the_reset(restart: bool) {
    let fake = Fake::new("").await;
    let scheduler = in_review(&fake).await;
    let before = fake.turns().len();
    fake.limit(4, "");
    fake.forge.add_feedback(feedback());
    settle(&scheduler).await;
    settle(&scheduler).await;
    let waiting = ticket(&fake);
    assert_eq!(waiting.state, State::AddressingReview);
    assert_eq!(waiting.session_id.as_deref(), Some("sess-1"));
    assert_eq!(waiting.review_rounds, 0);

    until_reviewed(&fake, scheduler, restart).await;
    let turns = fake.turns();
    assert_eq!(turns.len(), before + 2, "{turns:?}");
    assert!(fake.resumed_every_turn_after_the_first(), "{turns:?}");
    let done = ticket(&fake);
    assert_eq!(done.review_rounds, 1);
    let kinds = kinds(&fake, done.id);
    assert_eq!(count(&kinds, "AGENT_LIMITED"), 1, "{kinds:?}");
    for never in ["ERROR", "SESSION_LOST", "BLOCKED"] {
        assert_eq!(count(&kinds, never), 0, "{never}: {kinds:?}");
    }
    assert!(fake.svc.store.usage_limits().unwrap().is_empty());
}

#[tokio::test]
async fn a_review_round_waits_for_the_reset_and_resumes_its_session() {
    Box::pin(a_round_waits_for_the_reset(false)).await;
}

#[tokio::test]
async fn a_restart_waits_for_the_reset_too() {
    Box::pin(a_round_waits_for_the_reset(true)).await;
}

/// The reset falls inside a poll, while it reads the ticket's issue: the poll
/// that starts the ticket forgets the limit too.
#[tokio::test]
async fn a_reset_inside_a_poll_ends_the_limit_as_the_ticket_starts() {
    let fake = Fake::new("").await;
    fake.claim(1).await;
    fake.limit(3, "");
    let scheduler = scheduler(&fake, Intake::Manual);
    settle(&scheduler).await;
    let limit = the_limit(&fake);
    assert_eq!(waits_for(&fake, 1), Some(limit.clone()));

    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    fake.forge.state().issue_gate = Some(Arc::clone(&gate));
    let reset = async {
        while fake.forge.state().issue_waits == 0 || limit.holds() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        fake.forge.state().issue_gate = None;
        gate.add_permits(1);
    };
    tokio::join!(settle(&scheduler), reset);
    assert_eq!(states(&fake), [(1, State::AwaitingReview)]);
    assert!(fake.svc.store.usage_limits().unwrap().is_empty());
}

/// A profile signed in with an account of its own.
fn work_profile(fake: &Fake) -> String {
    use crate::agents::{AccountSpec, ProfileSpec, SignInMethod};
    let account = AccountSpec {
        name: "Work".into(),
        driver: crate::settings::DriverKind::Claude,
        method: SignInMethod::Browser,
    };
    fake.svc.store.create_account(&account).unwrap();
    let profile = ProfileSpec {
        name: "Engineer".into(),
        role: "senior-software-engineer".into(),
        runtime: "claude".into(),
        model: None,
        reasoning_effort: None,
        account: Some("work".into()),
        resources: vec![],
        mcp_servers: vec![],
    };
    fake.svc.store.create_profile(&profile).unwrap().key
}

async fn claim_for(fake: &Fake, number: u64, agent: &str) {
    let id = fake.claim(number).await.id;
    crate::actions::choose_agent(&fake.svc, id, agent, "web").unwrap();
}

fn waits_for(fake: &Fake, number: u64) -> Option<UsageLimit> {
    let project = fake.svc.settings.project("me/app").unwrap();
    let ticket = open(fake, number).unwrap();
    fake.svc.waits_for_limit(project, &ticket).unwrap()
}

#[tokio::test]
async fn a_limit_stops_every_ticket_on_the_login_and_no_other() {
    let fake = Fake::new("").await;
    let first = fake.claim(1).await;
    fake.limit(HOUR, "");
    let scheduler = scheduler(&fake, Intake::Autonomous);
    settle(&scheduler).await;
    assert_eq!(fake.turns().len(), 1);
    assert_eq!(kinds(&fake, first.id).last().unwrap(), "AGENT_LIMITED");

    // The runtime "other" uses the same sign-in, the profile its own.
    claim_for(&fake, 2, "other").await;
    claim_for(&fake, 3, &work_profile(&fake)).await;
    // New work for the project's own agent is not taken either.
    fake.forge.update_issue(4, |_| {});
    for _ in 0..3 {
        settle(&scheduler).await;
    }
    let state = |n| open(&fake, n).map(|t| t.state);
    assert_eq!(state(2), Some(State::Queued));
    assert_eq!(state(3), Some(State::AwaitingReview));
    assert_eq!(state(4), None);
    let config = fake.config_dirs();
    assert!(config[1..].iter().all(|d| d.ends_with("accounts/work")));
    assert_eq!(waits_for(&fake, 2), Some(the_limit(&fake)));
    assert_eq!(waits_for(&fake, 3), None);

    fake.buy_usage();
    try_now(&fake);
    // #1 and #2 take both slots again: #4 is claimed once they are done.
    settle(&scheduler).await;
    settle(&scheduler).await;
    let all = [1, 2, 3, 4].map(|n| (n, State::AwaitingReview));
    assert_eq!(states(&fake), all);
}

/// Tickets that wait for a usage limit leave their place in the intake's
/// budget: a project whose agent signs in elsewhere goes on claiming.
#[tokio::test]
async fn tickets_stopped_by_a_limit_leave_the_intake_to_another_login() {
    let fake = Fake::new("").await;
    fake.limit(HOUR, "");
    fake.claim(1).await;
    fake.claim(2).await;
    let scheduler = scheduler(&fake, Intake::Manual);
    settle(&scheduler).await;
    assert_eq!(waits_for(&fake, 1), Some(the_limit(&fake)));
    assert_eq!(waits_for(&fake, 2), Some(the_limit(&fake)));

    let scheduler = self::scheduler(&fake, Intake::Autonomous);
    add_project(&scheduler, "me/web", &work_profile(&fake));
    // #1 and #2 have the working label: the fake forge offers 3 and 4 to
    // me/web, and to me/app, whose agent may not work.
    fake.forge.update_issue(3, |_| {});
    fake.forge.update_issue(4, |_| {});
    settle(&scheduler).await;
    let recent = fake.svc.store.recent(50).unwrap();
    let web = recent.iter().filter(|t| t.repo == "me/web").count();
    assert_eq!(web, 2, "both slots go to me/web: {recent:?}");
}

/// With self review off its step takes no turn, so that it and the publish
/// after it go on while the agent has no usage left.
#[tokio::test]
async fn a_self_review_that_is_off_waits_for_no_limit() {
    let fake = Fake::new("").await;
    let mut job = crate::lifecycle::Job::new(&fake.svc, fake.claim(1).await, None).unwrap();
    job.stop_at("self_review").await;
    drop(job);
    let hit = crate::agent::Limit {
        message: "You hit your limit".into(),
        resets_at: None,
    };
    let resolved = fake.svc.resolve("claude").unwrap();
    fake.svc.record_limit(&resolved, &hit).unwrap();
    assert_eq!(waits_for(&fake, 1), None);
    settle(&scheduler(&fake, Intake::Manual)).await;
    assert_eq!(states(&fake), [(1, State::AwaitingReview)]);
}

/// An account can be named after its email: the page shows that, while
/// events, errors and the log do not.
#[tokio::test]
async fn an_email_as_the_accounts_name_stays_on_the_page() {
    let fake = Fake::new("").await;
    let agent = work_profile(&fake);
    let email = "person@example.com";
    fake.svc.store.rename_account("work", email).unwrap();
    claim_for(&fake, 1, &agent).await;
    let hit = crate::agent::Limit {
        message: "You hit your limit".into(),
        resets_at: None,
    };
    let resolved = fake.svc.resolve(&agent).unwrap();
    let limit = fake.svc.record_limit(&resolved, &hit).unwrap();
    assert_eq!(limit.name, email);
    let ticket = ticket(&fake);
    let id = ticket.id;
    let mut job = crate::lifecycle::Job::new(&fake.svc, ticket, None).unwrap();
    let error = Box::pin(job.drive()).await.unwrap_err();
    assert!(error.is::<crate::lifecycle::UsageLimited>(), "{error:#}");
    assert!(
        error.to_string().starts_with("[email hidden] hit"),
        "{error}"
    );
    let events = fake.svc.store.events(id, 0).unwrap();
    let limited = events.iter().find(|e| e.kind == "AGENT_LIMITED").unwrap();
    assert_eq!(limited.payload["account"], "[email hidden]");
}

/// The log says which limit it was, and its reset once: not in the CLI's time
/// zone too.
#[tokio::test]
async fn the_error_of_a_limited_turn_has_the_reset_once() {
    let fake = Fake::new("").await;
    let agent = work_profile(&fake);
    claim_for(&fake, 1, &agent).await;
    let resets = chrono::Utc::now() + chrono::Duration::hours(2);
    let hit = crate::agent::Limit {
        message: "You've hit your 5-hour limit · resets 5:01am (Asia/Tokyo)".into(),
        resets_at: Some(resets),
    };
    let resolved = fake.svc.resolve(&agent).unwrap();
    fake.svc.record_limit(&resolved, &hit).unwrap();
    let mut job = crate::lifecycle::Job::new(&fake.svc, ticket(&fake), None).unwrap();
    let error = Box::pin(job.drive()).await.unwrap_err().to_string();
    let until = fake.svc.settings.daemon.local_time(resets);
    let end = format!("goes on at {until}: You've hit your 5-hour limit");
    assert!(error.ends_with(&end), "{error}");
}

/// Nor is it in the reason a ticket is blocked for, which the issue shows.
#[tokio::test]
async fn an_email_as_the_accounts_name_is_not_in_a_refusal() {
    let fake = Fake::new("").await;
    fake.store_project("me/other");
    work_profile(&fake);
    let store = &fake.svc.store;
    store.rename_account("work", "person@example.com").unwrap();
    store
        .set_account_projects("work", &["me/other".to_owned()])
        .unwrap();
    let project = fake.svc.settings.project("me/app").unwrap();
    let why = fake.svc.account_refusal(project, "work").unwrap().unwrap();
    assert_eq!(why, "[email hidden] is only for me/other, not me/app");
}

#[tokio::test]
async fn a_ticket_moved_to_another_account_starts() {
    let fake = Fake::new("").await;
    let id = fake.claim(1).await.id;
    fake.limit(HOUR, "");
    let scheduler = scheduler(&fake, Intake::Manual);
    settle(&scheduler).await;
    assert_eq!(kinds(&fake, id).last().unwrap(), "AGENT_LIMITED");
    crate::actions::choose_agent(&fake.svc, id, &work_profile(&fake), "web").unwrap();
    assert_eq!(waits_for(&fake, 1), None);
    settle(&scheduler).await;
    assert_eq!(fake.turns().len(), 2);
    assert_eq!(states(&fake), [(1, State::AwaitingReview)]);
}

/// `amaru agent` runs in a process of its own, which shares only the
/// database with the daemon; so does a choice made while the turn that is
/// about to be refused still runs, once the daemon has taken note of it.
#[tokio::test]
async fn a_ticket_moved_from_the_command_line_starts() {
    let fake = Fake::new("").await;
    let id = fake.claim(1).await.id;
    fake.limit(HOUR, "");
    let scheduler = scheduler(&fake, Intake::Manual);
    settle(&scheduler).await;
    crate::actions::choose_agent(&fake.svc, id, &work_profile(&fake), "command line").unwrap();
    crate::scheduler::lock(&fake.svc.retries).clear();
    settle(&scheduler).await;
    assert_eq!(states(&fake), [(1, State::AwaitingReview)]);
}

/// The operator tries before the reset, and the account is still out of
/// usage: one more refused turn, and the wait goes on.
#[tokio::test]
async fn a_limit_without_a_reset_time_is_tried_again_after_a_while() {
    let fake = Fake::new("").await;
    std::fs::write(fake.dir.path().join("agent/limit-untold"), "").unwrap();
    fake.limit(HOUR, "");
    let ticket = fake.claim(1).await;
    let scheduler = scheduler(&fake, Intake::Manual);
    for turns in 1..=6 {
        settle(&scheduler).await;
        settle(&scheduler).await;
        assert_eq!(fake.turns().len(), turns);
        let limit = the_limit(&fake);
        assert_eq!(limit.resets_at, None);
        let wait = limit.until - Utc::now();
        assert!(wait > Duration::minutes(25) && wait <= Duration::minutes(30));
        try_now(&fake);
    }
    let kinds = kinds(&fake, ticket.id);
    assert_eq!(count(&kinds, "AGENT_LIMITED"), 6);
    assert_eq!(count(&kinds, "ERROR"), 0, "{kinds:?}");
    fake.buy_usage();
    settle(&scheduler).await;
    assert_eq!(states(&fake), [(1, State::AwaitingReview)]);
}

#[tokio::test]
async fn only_a_session_the_agent_worked_in_is_kept() {
    for midway in [false, true] {
        let fake = Fake::new("").await;
        if midway {
            std::fs::write(fake.dir.path().join("agent/limit-midway"), "").unwrap();
        }
        fake.limit(HOUR, "");
        fake.claim(1).await;
        let scheduler = scheduler(&fake, Intake::Manual);
        settle(&scheduler).await;
        let kept = ticket(&fake).session_id;
        assert_eq!(kept.as_deref(), midway.then_some("sess-1"));
        fake.buy_usage();
        try_now(&fake);
        settle(&scheduler).await;
        assert_eq!(states(&fake), [(1, State::AwaitingReview)]);
        assert_eq!(fake.turns()[1].contains("--resume sess-1"), midway);
        assert!(!fake.turns()[1].contains("sess-refused"));
    }
}

#[tokio::test]
async fn guidance_the_limit_refused_is_given_again() {
    let fake = Fake::new("").await;
    let scheduler = in_review(&fake).await;
    let id = ticket(&fake).id;
    fake.limit(HOUR, "");
    crate::actions::guide(&fake.svc, id, "Add guided.txt", "web")
        .await
        .unwrap();
    settle(&scheduler).await;
    assert_eq!(count(&kinds(&fake, id), "AGENT_LIMITED"), 1);
    let pending = fake.svc.store.pending_guidance(id).unwrap();
    assert_eq!(pending.len(), 1);

    fake.buy_usage();
    try_now(&fake);
    settle(&scheduler).await;
    assert_eq!(states(&fake), [(1, State::AwaitingReview)]);
    assert!(fake.svc.store.pending_guidance(id).unwrap().is_empty());
    let told = fake.prompts();
    let told = told.iter().filter(|p| p.contains("Add guided.txt"));
    assert_eq!(told.count(), 2, "the refused turn, and the one after it");
    assert!(fake.resumed_every_turn_after_the_first());
}

#[tokio::test]
async fn a_second_opinion_the_limit_refused_is_asked_for_again() {
    let fake = Fake::new("test -f second.txt").await;
    fake.limit(HOUR, "You are a second engineer");
    fake.claim(1).await;
    let scheduler = scheduler(&fake, Intake::Manual);
    settle(&scheduler).await;
    settle(&scheduler).await;
    assert_ne!(ticket(&fake).state, State::Blocked);
    assert_eq!(ticket(&fake).second_opinion, None);
    fake.buy_usage();
    try_now(&fake);
    settle(&scheduler).await;
    assert_eq!(states(&fake), [(1, State::AwaitingReview)]);
    assert_eq!(ticket(&fake).second_opinion.as_deref(), Some("other"));
}

/// Another failure of a resumed session, also with exit code 1, still means
/// that the session is lost: the ticket goes on in a new one at once.
#[tokio::test]
async fn a_failed_resume_without_a_limit_is_a_lost_session() {
    let fake = Fake::new("").await;
    let scheduler = in_review(&fake).await;
    std::fs::write(fake.dir.path().join("agent/lose-session"), "").unwrap();
    fake.forge.add_feedback(feedback());
    settle(&scheduler).await;
    let ticket = ticket(&fake);
    assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
    assert_eq!(count(&kinds(&fake, ticket.id), "SESSION_LOST"), 1);
    assert!(fake.svc.store.usage_limits().unwrap().is_empty());
}

/// A turn that stalled is the same round when it runs again.
#[tokio::test]
async fn a_stalled_round_counts_once() {
    let fake = Fake::with_project("", "idle_timeout: 5s\n").await;
    let scheduler = in_review(&fake).await;
    std::fs::write(fake.dir.path().join("agent/stall"), "").unwrap();
    fake.forge.add_feedback(feedback());
    settle(&scheduler).await;
    assert_eq!(count(&kinds(&fake, ticket(&fake).id), "ERROR"), 1);
    assert_eq!(ticket(&fake).review_rounds, 0);
    settle(&scheduler).await;
    assert_eq!(ticket(&fake).state, State::AwaitingReview);
    assert_eq!(ticket(&fake).review_rounds, 1);
}

/// A round too many stops the ticket where it is, not where it implements.
#[tokio::test]
async fn a_ticket_out_of_review_rounds_is_blocked_in_its_review() {
    let fake = Fake::with_project("", "review: {reviewers: [me], max_rounds: 0}\n").await;
    let scheduler = in_review(&fake).await;
    let turns = fake.turns().len();
    fake.forge.add_feedback(feedback());
    settle(&scheduler).await;
    let ticket = fake.svc.store.recent(1).unwrap().remove(0);
    assert_eq!(ticket.state, State::Blocked);
    assert_eq!(fake.turns().len(), turns);
    let reason = ticket.reason.unwrap();
    assert!(reason.contains("still open after 0 rounds"), "{reason}");
    assert_eq!(ticket.blocked_from, Some(State::AddressingReview));
    let events = fake.svc.store.events(ticket.id, 0).unwrap();
    let last = events.iter().rfind(|e| e.kind == "STATE").unwrap();
    assert_eq!(last.payload["from"], "ADDRESSING_REVIEW", "{last:?}");
}

/// Too many errors in a review round say so too.
#[tokio::test]
async fn a_ticket_that_keeps_failing_is_blocked_in_its_review() {
    let fake = Fake::new("").await;
    let scheduler = in_review(&fake).await;
    std::fs::write(fake.dir.path().join("agent/fail"), "").unwrap();
    fake.forge.add_feedback(feedback());
    for _ in 0..5 {
        settle(&scheduler).await;
    }
    let ticket = fake.svc.store.recent(1).unwrap().remove(0);
    assert_eq!(ticket.state, State::Blocked);
    assert_eq!(ticket.review_rounds, 0);
    assert_eq!(ticket.blocked_from, Some(State::AddressingReview));
}

/// Only the job finds out that a publish step needs an agent, for a rebase. The
/// page shows what stopped it, and refused turns do not use up the two rebase
/// turns, whatever makes the ticket try again too early.
#[tokio::test]
async fn a_refused_rebase_is_shown_and_not_counted() {
    let fake = Fake::new("").await;
    let mut job = crate::lifecycle::Job::new(&fake.svc, fake.claim(1).await, None).unwrap();
    job.stop_at("publish").await;
    drop(job);
    fake.upstream_commit("feature.txt", "theirs\n").await;
    fake.limit(HOUR, "Rebase");
    for starts in 1..=3 {
        // A daemon that starts again knows the limit, not what it stopped.
        crate::scheduler::lock(&fake.svc.limit_stops).clear();
        let scheduler = scheduler(&fake, Intake::Manual);
        settle(&scheduler).await;
        settle(&scheduler).await;
        assert_eq!(waits_for(&fake, 1), Some(the_limit(&fake)));
        let ticket = ticket(&fake);
        assert_eq!(count(&kinds(&fake, ticket.id), "AGENT_LIMITED"), starts);
        assert_eq!(ticket.rebase_turns, 0);
    }
    fake.buy_usage();
    try_now(&fake);
    settle(&scheduler(&fake, Intake::Manual)).await;
    assert_eq!(states(&fake), [(1, State::AwaitingReview)]);
    let kinds = kinds(&fake, ticket(&fake).id);
    assert_eq!(count(&kinds, "REBASE_GIVEN_UP"), 0, "{kinds:?}");
}

/// A ticket on a profile whose account ran out goes on once the profile has
/// another account.
#[tokio::test]
async fn a_ticket_starts_when_its_profile_gets_another_account() {
    let fake = Fake::new("").await;
    let key = work_profile(&fake);
    let store = &fake.svc.store;
    let profile = store.profile("engineer").unwrap().unwrap();
    let on = |account: Option<&str>| crate::agents::ProfileSpec {
        name: profile.name.clone(),
        role: profile.role.clone(),
        runtime: profile.runtime.clone(),
        model: None,
        reasoning_effort: None,
        account: account.map(Into::into),
        resources: vec![],
        mcp_servers: vec![],
    };
    store.update_profile(&profile.id, &on(None)).unwrap();
    claim_for(&fake, 1, &key).await;
    fake.limit(HOUR, "");
    let scheduler = scheduler(&fake, Intake::Manual);
    settle(&scheduler).await;
    settle(&scheduler).await;
    assert_eq!(fake.turns().len(), 1);
    assert!(waits_for(&fake, 1).is_some());
    store
        .update_profile(&profile.id, &on(Some("work")))
        .unwrap();
    settle(&scheduler).await;
    assert_eq!(states(&fake), [(1, State::AwaitingReview)]);
}

/// The self-review ran out of usage: another reviewer in the project's settings
/// takes the ticket on, with its own agent as it was.
#[tokio::test]
async fn a_ticket_starts_when_the_project_gets_another_reviewer() {
    let extra = "review: {self: other_agent, reviewer_agent: other}\n";
    let fake = Fake::with_project("", extra).await;
    fake.limit(HOUR, "Do not modify any file");
    fake.claim(1).await;
    settle(&scheduler(&fake, Intake::Manual)).await;
    assert_eq!(ticket(&fake).state, State::SelfReview);
    assert!(waits_for(&fake, 1).is_some());
    let mut settings = fake.svc.settings.as_ref().clone();
    settings.projects[0].review.reviewer_agent = Some(work_profile(&fake));
    let mut svc = crate::lifecycle::Services::clone(&fake.svc);
    svc.settings = Arc::new(settings);
    let project = svc.settings.project("me/app").unwrap();
    assert_eq!(svc.waits_for_limit(project, &ticket(&fake)).unwrap(), None);
}

/// Its workflow starts with a step for an agent on another account.
#[tokio::test]
async fn a_queued_ticket_waits_for_the_login_of_its_first_step_only() {
    let fake = Fake::new("").await;
    fake.claim(1).await;
    fake.limit(HOUR, "");
    settle(&scheduler(&fake, Intake::Manual)).await;
    let first_step = |agent: &str| {
        let graph = serde_json::json!({
            "start": "a",
            "nodes": [{"id": "a", "name": "a", "kind": "agent", "agent": agent,
                       "contract": {"objective": "Look around"}},
                      {"id": "done", "name": "done", "kind": "terminal", "result": "success"}],
            "edges": [{"id": "e1", "from": "a", "to": "done"}]
        });
        assign_workflow(&fake, graph);
    };
    fake.claim(2).await;
    first_step(&work_profile(&fake));
    assert_eq!(waits_for(&fake, 2), None);
    first_step("other");
    assert_eq!(waits_for(&fake, 2), Some(the_limit(&fake)));
}

fn assign_workflow(fake: &Fake, graph: serde_json::Value) {
    use crate::workflow::records::{Item, Mapping, WorkflowSpec};
    let spec = WorkflowSpec {
        name: "Look".into(),
        description: String::new(),
    };
    let store = &fake.svc.store;
    let graph = serde_json::from_value(graph).unwrap();
    let flow = store.create_workflow("me/app", &spec, &graph).unwrap();
    store.publish(&flow.id, 1).unwrap();
    let mapping = Mapping {
        item: Item::Issue,
        label: String::new(),
        workflow_id: flow.id,
    };
    store.set_mappings("me/app", &[mapping]).unwrap();
}

/// A discussion with an agent whose account may not run on the project is
/// refused at once, before it is created, as a claim is.
#[tokio::test]
async fn refuses_a_discussion_with_an_account_of_another_project() {
    let fake = Fake::new("").await;
    fake.store_project("me/other");
    let agent = work_profile(&fake);
    fake.svc
        .store
        .set_account_projects("work", &["me/other".to_owned()])
        .unwrap();
    let started =
        crate::actions::start_discussion(&fake.svc, "me/app", "Topic", "", Some(&agent)).await;
    let error = format!("{:#}", started.unwrap_err());
    assert!(error.contains("cannot run on me/app"), "{error}");
    assert!(fake.svc.store.recent(10).unwrap().is_empty());
}
