//! The scheduler with remote hosts: placement, waiting, and a host that
//! stops answering. The hub is driven by hand, as a host's polls would.

use super::run::Slot;
use super::{hosts::Place, *};
use crate::{
    host::{
        Hub,
        hub::Permit,
        protocol::{Answer, Done, Hello, Poll},
    },
    process::Exit,
    site::HostGone,
    testing::Fake,
    ticket::{State, Ticket},
};
use anyhow::Result;
use std::{collections::BTreeSet, pin::pin, time::Duration};
use tokio::task::JoinHandle;

async fn take_slot(scheduler: &Arc<Scheduler>, ticket: &Ticket) -> Result<Slot> {
    let seat = scheduler.seat(ticket);
    let (_stop, stop) = watch::channel(false);
    scheduler.seated(ticket, seat, stop).await
}

fn review_feedback(id: &str, body: &str) -> crate::forge::Feedback {
    crate::forge::Feedback {
        id: id.into(),
        kind: crate::forge::FeedbackKind::Review,
        author: "me".into(),
        author_is_bot: false,
        body: body.into(),
        path: None,
        line: None,
        node_id: None,
        thread_node_id: None,
        outdated: None,
        thread_root: None,
        thread_resolved: false,
        on_pr: None,
        ci_run: None,
        review: None,
        url: None,
    }
}

/// A scheduler of `fake`'s services with a hub.
fn hosted(fake: &Fake) -> (Arc<Hub>, Arc<Scheduler>) {
    hosted_with(fake, Intake::Manual)
}

/// A scheduler of `fake`'s services with a hub, taking work as `intake`.
fn hosted_with(fake: &Fake, intake: Intake) -> (Arc<Hub>, Arc<Scheduler>) {
    let hub = Hub::new();
    let mut svc = (*fake.svc).clone();
    svc.hub = Some(Arc::clone(&hub));
    let mut scheduler = Scheduler::new(Arc::new(svc), intake);
    scheduler.retry_pauses = vec![Duration::ZERO; 4];
    (hub, Arc::new(scheduler))
}

/// Host `name` says hello, and its agent is recorded as signed in, as the
/// check that follows a hello would.
fn hello(fake: &Fake, hub: &Hub, name: &str) -> String {
    let session = say_hello(hub, name);
    signed_in(fake, name);
    session
}

/// Record the agent as signed in on `host`, as a check would.
fn signed_in(fake: &Fake, host: &str) {
    fake.svc.sign_ins.record(
        &sign_in_key(Some(host), &the_agent(fake)),
        "default:claude",
        crate::login::Readiness {
            ready: true,
            detail: String::new(),
            checked_at: crate::db::now(),
            cloud_fingerprint: None,
        },
    );
}

/// Host `name` says hello; its sign-in is not checked.
fn say_hello(hub: &Hub, name: &str) -> String {
    let hello = Hello {
        protocol: 1,
        name: name.into(),
        instance: "i1".into(),
        root: "/root".into(),
        platform: "test".into(),
        version: "0".into(),
    };
    hub.hello(hello).unwrap().session
}

/// A host that answers every process it is asked to run with success, for
/// as long as the test lasts.
fn answering(hub: &Arc<Hub>, name: &str) -> tokio::task::JoinHandle<()> {
    let (hub, session) = (Arc::clone(hub), say_hello(hub, name));
    tokio::spawn(async move {
        loop {
            let poll = Poll {
                session: session.clone(),
                running: Vec::new(),
            };
            let Ok(answer) = hub.poll(poll, Duration::from_secs(1)).await else {
                return;
            };
            for call in answer.calls {
                let result = Ok(Answer::Exited {
                    exit: Exit::Code(0),
                    stderr: String::new(),
                });
                let done = Done {
                    session: session.clone(),
                    call: call.id,
                    result,
                };
                _ = hub.done(done);
            }
        }
    })
}

/// A host that says hello again as soon as it is asked for something: the
/// calls of its old session fail as lost.
fn restarting(hub: &Arc<Hub>, session: String) -> tokio::task::JoinHandle<()> {
    let hub = Arc::clone(hub);
    tokio::spawn(async move {
        loop {
            let poll = Poll {
                session: session.clone(),
                running: Vec::new(),
            };
            let answer = hub.poll(poll, Duration::from_millis(50)).await.unwrap();
            if !answer.calls.is_empty() {
                say_hello(&hub, "a");
                return;
            }
        }
    })
}

/// Issues 1 to `n` of `me/app`, claimed.
async fn claimed(fake: &Fake, n: u64) -> Vec<Ticket> {
    let mut tickets = Vec::new();
    for number in 1..=n {
        fake.forge.update_issue(number, |_| {});
        tickets.push(fake.claim(number).await);
    }
    tickets
}

fn host_of(fake: &Fake, id: i64) -> Option<String> {
    fake.svc
        .store
        .get(id)
        .unwrap()
        .unwrap()
        .host()
        .map(str::to_owned)
}

/// Record `key` as signed out, as a failed check would.
/// The agent new work of the fake project needs.
fn the_agent(fake: &Fake) -> String {
    let project = fake.svc.settings.project("me/app").unwrap();
    fake.svc.project_agents(project).unwrap().remove(0)
}

fn sign_out(fake: &Fake, key: &str) {
    fake.svc.sign_ins.record(
        key,
        "default:claude",
        crate::login::Readiness {
            ready: false,
            detail: "signed out".into(),
            checked_at: crate::db::now(),
            cloud_fingerprint: None,
        },
    );
}

fn events(fake: &Fake, id: i64, kind: &str) -> usize {
    let all = fake.svc.store.events(id, 0).unwrap();
    all.iter().filter(|e| e.kind == kind).count()
}

/// Whether `future` is still waiting after a second.
async fn waits<F: std::future::Future + Unpin>(future: &mut F) -> bool {
    tokio::time::timeout(Duration::from_secs(1), future)
        .await
        .is_err()
}

#[tokio::test]
async fn two_tickets_go_to_two_hosts_and_a_third_waits() {
    let fake = Fake::new("").await;
    let tickets = claimed(&fake, 3).await;
    let (hub, scheduler) = hosted(&fake);
    hello(&fake, &hub, "a");
    hello(&fake, &hub, "b");
    tokio::time::pause();

    let first = take_slot(&scheduler, &tickets[0]).await.unwrap();
    let second = take_slot(&scheduler, &tickets[1]).await.unwrap();
    let mut third = pin!(take_slot(&scheduler, &tickets[2]));
    assert!(waits(&mut third).await, "no host is free");

    assert_eq!(host_of(&fake, tickets[0].id).as_deref(), Some("a"));
    assert_eq!(host_of(&fake, tickets[1].id).as_deref(), Some("b"));
    assert_eq!(host_of(&fake, tickets[2].id), None);
    assert_eq!(events(&fake, tickets[0].id, "HOST_ASSIGNED"), 1);
    assert_eq!(events(&fake, tickets[2].id, "WAITING_FOR_SLOT"), 1);

    drop(first);
    let slot = third.await.unwrap();
    assert_eq!(host_of(&fake, tickets[2].id).as_deref(), Some("a"));
    drop((slot, second));
    // The host is free again, and the ticket keeps it.
    assert_eq!(
        hub.hosts().iter().filter(|h| !h.tickets.is_empty()).count(),
        0
    );
}

#[tokio::test]
async fn a_ticket_waits_for_its_own_host_while_the_other_is_free() {
    let fake = Fake::new("").await;
    let mut ticket = claimed(&fake, 1).await.remove(0);
    ticket.set_host(Some("a"));
    fake.svc.store.save(&mut ticket).unwrap();
    let (hub, scheduler) = hosted(&fake);
    hello(&fake, &hub, "a");
    hello(&fake, &hub, "b");
    let busy = hub.reserve(99, Some("a"), &|_| true, &|_| 1).unwrap();
    tokio::time::pause();

    let mut slot = pin!(take_slot(&scheduler, &ticket));
    assert!(waits(&mut slot).await, "its host is busy");
    let b = hub.hosts().into_iter().find(|h| h.name == "b").unwrap();
    assert!(b.tickets.is_empty(), "the other host is not taken for it");

    drop(busy);
    let slot = slot.await.unwrap();
    assert_eq!(hub.hosts()[0].tickets, [ticket.id]);
    drop(slot);
}

#[tokio::test]
async fn placement_follows_the_ticket_and_the_hub() {
    let fake = Fake::new("").await;
    let mut ticket = claimed(&fake, 1).await.remove(0);
    let (hub, hosted) = hosted(&fake);
    let plain = Scheduler::new(Arc::clone(&fake.svc), Intake::Manual);
    assert_eq!(plain.place(&ticket), Place::Local, "no hub is local");
    assert_eq!(
        hosted.place(&ticket),
        Place::Local,
        "no host is online, so it runs here"
    );
    hello(&fake, &hub, "a");
    assert_eq!(hosted.place(&ticket), Place::Any, "a host could run it");
    sign_out(&fake, &sign_in_key(Some("a"), &the_agent(&fake)));
    assert_eq!(
        hosted.place(&ticket),
        Place::Local,
        "the only host is signed out"
    );
    ticket.worktree = Some("/work/tree".into());
    assert_eq!(
        hosted.place(&ticket),
        Place::Local,
        "it started before hosts"
    );
    ticket.set_host(Some("a"));
    assert_eq!(hosted.place(&ticket), Place::Host("a".into()));
}

/// A scheduler of `fake`'s services with a hub, whose own machine works on
/// `max_parallel` tickets.
fn hosted_with_slots(fake: &Fake, slots: usize) -> (Arc<Hub>, Arc<Scheduler>) {
    let hub = Hub::new();
    let mut svc = (*fake.svc).clone();
    let mut settings = (*svc.settings).clone();
    settings.daemon.max_parallel = slots;
    svc.settings = Arc::new(settings);
    svc.hub = Some(Arc::clone(&hub));
    let mut scheduler = Scheduler::new(Arc::new(svc), Intake::Autonomous);
    scheduler.retry_pauses = vec![Duration::ZERO; 4];
    (hub, Arc::new(scheduler))
}

/// `max_parallel: 0` makes the daemon an orchestrator: it keeps claiming
/// and looking after tickets, but every one of them runs on a host, and
/// none falls back to its own machine however long the hosts are away.
#[tokio::test]
async fn a_daemon_with_no_slots_leaves_every_ticket_to_the_hosts() {
    let fake = Fake::new("").await;
    fake.forge.update_issue(1, |_| {});
    let (hub, scheduler) = hosted_with_slots(&fake, 0);
    let project = fake.svc.settings.project("me/app").unwrap();

    // Signed in here, but the daemon works on no ticket of its own, so
    // only a host can answer for the project.
    assert!(
        !scheduler.can_work(project),
        "no slot here and no host: nothing can run"
    );
    hello(&fake, &hub, "mac");
    assert!(scheduler.can_work(project), "the host can run it");

    scheduler.claim_new().await.unwrap();
    let claimed = fake.svc.store.recent(10).unwrap();
    assert_eq!(claimed.len(), 1, "the issue is claimed");
    let ticket = fake.svc.store.get(claimed[0].id).unwrap().unwrap();
    assert_eq!(scheduler.place(&ticket), Place::Any, "it waits for a host");

    // The host goes away: the ticket still does not run here.
    sign_out(&fake, &sign_in_key(Some("mac"), &the_agent(&fake)));
    assert_eq!(
        scheduler.place(&ticket),
        Place::Any,
        "a daemon with no slots never takes it back"
    );
    assert!(!scheduler.can_work(project));
}

/// The same daemon with a slot of its own does take the work back, so the
/// two modes differ only by `max_parallel`.
#[tokio::test]
async fn a_daemon_with_a_slot_takes_the_work_the_hosts_cannot() {
    let fake = Fake::new("").await;
    fake.forge.update_issue(1, |_| {});
    let (hub, scheduler) = hosted_with_slots(&fake, 1);
    let project = fake.svc.settings.project("me/app").unwrap();
    hello(&fake, &hub, "mac");
    sign_out(&fake, &sign_in_key(Some("mac"), &the_agent(&fake)));

    assert!(scheduler.can_work(project), "its own machine is ready");
    scheduler.claim_new().await.unwrap();
    let claimed = fake.svc.store.recent(10).unwrap();
    let ticket = fake.svc.store.get(claimed[0].id).unwrap().unwrap();
    assert_eq!(
        scheduler.place(&ticket),
        Place::Local,
        "the host cannot take it, so it runs here"
    );
}

#[tokio::test]
async fn work_is_claimed_with_no_host_online() {
    let fake = Fake::new("").await;
    fake.forge.update_issue(1, |_| {});
    let (hub, scheduler) = hosted_with(&fake, Intake::Autonomous);
    let project = fake.svc.settings.project("me/app").unwrap();
    // Hosts are capacity on top of the daemon's machine: a host that is
    // asleep does not stop an issue being claimed.
    assert!(scheduler.can_work(project), "the daemon's machine can work");
    scheduler.claim_new().await.unwrap();
    assert_eq!(fake.svc.store.recent(10).unwrap().len(), 1);

    // Signed out here, and no host: nowhere to run.
    sign_out(&fake, &the_agent(&fake));
    assert!(!scheduler.can_work(project));
    // A host where the agent is signed in takes over.
    hello(&fake, &hub, "a");
    assert!(scheduler.can_work(project));
    // A host where it is signed out too does not count.
    sign_out(&fake, &sign_in_key(Some("a"), &the_agent(&fake)));
    assert!(!scheduler.can_work(project));
}

/// A host that cannot run the agent at all — the CLI is missing there, as
/// a Linux path sent to a Mac is — used to stop the daemon taking any work
/// for every project, although its own machine was signed in.
#[tokio::test]
async fn a_host_without_the_cli_does_not_stop_the_daemon() {
    let fake = Fake::new("").await;
    fake.forge.update_issue(1, |_| {});
    let (hub, scheduler) = hosted_with(&fake, Intake::Autonomous);
    let project = fake.svc.settings.project("me/app").unwrap();
    hello(&fake, &hub, "mac");
    sign_out(&fake, &sign_in_key(Some("mac"), &the_agent(&fake)));

    assert!(scheduler.can_work(project), "the daemon's machine is ready");
    scheduler.claim_new().await.unwrap();
    let claimed = fake.svc.store.recent(10).unwrap();
    assert_eq!(claimed.len(), 1, "the issue is claimed");
    let ticket = fake.svc.store.get(claimed[0].id).unwrap().unwrap();
    assert_eq!(
        scheduler.place(&ticket),
        Place::Local,
        "it runs here, not on the host that cannot take it"
    );
    assert!(scheduler.can_run(project, &ticket));
}

#[tokio::test]
async fn a_ticket_runs_only_where_its_host_is_signed_in() {
    let fake = Fake::new("").await;
    let mut ticket = claimed(&fake, 1).await.remove(0);
    let (hub, scheduler) = hosted(&fake);
    let project = fake.svc.settings.project("me/app").unwrap();
    assert!(
        scheduler.can_run(project, &ticket),
        "no host online, so it runs here"
    );
    hello(&fake, &hub, "a");
    assert!(scheduler.can_run(project, &ticket));
    ticket.set_host(Some("b"));
    assert!(!scheduler.can_run(project, &ticket), "its host is offline");
    hello(&fake, &hub, "b");
    assert!(scheduler.can_run(project, &ticket));
}

#[tokio::test]
async fn a_host_that_is_lost_leaves_the_error_count_at_zero() {
    let fake = Fake::new("").await;
    let mut ticket = claimed(&fake, 1).await.remove(0);
    ticket.set_host(Some("a"));
    fake.svc.store.save(&mut ticket).unwrap();
    let (hub, scheduler) = hosted(&fake);
    let session = hello(&fake, &hub, "a");
    let restart = restarting(&hub, session);
    let (_stop, cancel) = watch::channel(false);
    let error = Box::pin(scheduler.drive(ticket.clone(), cancel, true, None))
        .await
        .unwrap_err();
    restart.await.unwrap();

    assert!(error.is::<HostGone>(), "{error:#}");
    assert!(lock(&scheduler.errors).get(&ticket.id).is_none());
    assert_eq!(events(&fake, ticket.id, "WAITING_FOR_HOST"), 1);
    assert_eq!(events(&fake, ticket.id, "ERROR"), 0);
    let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
    assert_ne!(stored.state, State::Blocked);
}

#[tokio::test]
async fn a_host_that_stops_answering_does_not_delay_another_host() {
    let fake = Fake::new("").await;
    let (hub, scheduler) = hosted(&fake);
    say_hello(&hub, "silent");
    let _b = answering(&hub, "b");
    let names: BTreeSet<String> = ["claude".to_owned()].into();
    tokio::time::pause();

    let mut checks = tokio::task::JoinSet::new();
    for host in ["silent", "b"] {
        let (me, names) = (Arc::clone(&scheduler), names.clone());
        checks.spawn(async move { me.check_host(host, &names).await });
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let seen = fake.svc.sign_ins.all();
    assert!(seen.contains_key("b/claude"), "b was checked at once");
    assert!(!seen.contains_key("silent/claude"));
    assert!(checks.try_join_next().is_some(), "b is finished");
    assert!(checks.try_join_next().is_none(), "the silent host is not");

    // The silent host is given up after the quick wait, not the long one.
    let started = tokio::time::Instant::now();
    while checks.join_next().await.is_some() {}
    assert!(started.elapsed() < Duration::from_secs(60));
    assert!(!fake.svc.sign_ins.all().contains_key("silent/claude"));
}

#[tokio::test]
async fn the_context_of_a_finished_ticket_is_deleted() {
    let fake = Fake::new("").await;
    let mut tickets = claimed(&fake, 2).await;
    tickets[0].state = State::Done;
    fake.svc.store.save(&mut tickets[0]).unwrap();
    let (_hub, scheduler) = hosted(&fake);
    let root = fake.svc.settings.state_dir().join("host-context");
    for ticket in &tickets {
        std::fs::create_dir_all(root.join(ticket.id.to_string()).join("sub")).unwrap();
    }
    scheduler.sweep().await.unwrap();
    assert!(!root.join(tickets[0].id.to_string()).exists());
    assert!(root.join(tickets[1].id.to_string()).exists());
}

#[tokio::test]
async fn an_offline_host_gives_host_gone_not_the_server() {
    let fake = Fake::new("").await;
    let mut ticket = claimed(&fake, 1).await.remove(0);
    ticket.set_host(Some("a"));
    fake.svc.store.save(&mut ticket).unwrap();
    let (hub, scheduler) = hosted(&fake);
    hello(&fake, &hub, "a");
    tokio::time::pause();
    // Let the host go offline.
    tokio::time::advance(crate::host::hub::ONLINE).await;
    assert!(!hub.online("a"));

    let (_stop, cancel) = watch::channel(false);
    let error = Box::pin(scheduler.drive(ticket.clone(), cancel, true, None))
        .await
        .unwrap_err();
    assert!(error.is::<HostGone>(), "expected HostGone: {error:#}");
    assert_eq!(events(&fake, ticket.id, "WAITING_FOR_HOST"), 1);
    assert_eq!(events(&fake, ticket.id, "ERROR"), 0);
    let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
    assert_ne!(stored.state, State::Blocked);
}

/// A non-hosted scheduler that runs a ticket to AwaitingReview.
async fn awaiting(fake: &Fake) -> Ticket {
    fake.forge.update_issue(1, |_| {});
    let plain = Arc::new(Scheduler::new(Arc::clone(&fake.svc), Intake::Autonomous));
    plain.tick().await.unwrap();
    // The run makes real git commits and pushes: on a loaded machine it
    // takes well over ten seconds, so wait for it rather than for a count.
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    while !lock(&plain.running).is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the run did not end in two minutes"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let t = fake.svc.store.recent(1).unwrap().remove(0);
    assert_eq!(t.state, State::AwaitingReview);
    t
}

/// Assign a host to the ticket and build a hosted scheduler.
fn hosted_with_host(
    fake: &Fake,
    ticket: &mut Ticket,
    host: &str,
    seen: bool,
) -> (Arc<Hub>, Arc<Scheduler>) {
    ticket.set_host(Some(host));
    fake.svc.store.save(ticket).unwrap();
    let (hub, scheduler) = hosted(fake);
    if seen {
        hello(fake, &hub, host);
    }
    (hub, scheduler)
}

#[tokio::test]
async fn a_merged_pr_ends_the_ticket_even_when_the_host_is_offline() {
    let fake = Fake::new("").await;
    let mut ticket = awaiting(&fake).await;
    let (hub, scheduler) = hosted_with_host(&fake, &mut ticket, "a", true);
    fake.forge.merge().await;
    fake.forge.update_issue(1, |i| i.open = false);
    // Let the host go offline.
    tokio::time::pause();
    tokio::time::advance(crate::host::hub::ONLINE).await;
    assert!(!hub.online("a"));
    scheduler.tick().await.unwrap();
    let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
    assert_eq!(stored.state, State::Done);
}

#[tokio::test]
async fn a_merged_pr_ends_the_ticket_even_when_the_host_is_unknown() {
    let fake = Fake::new("").await;
    let mut ticket = awaiting(&fake).await;
    let (_hub, scheduler) = hosted_with_host(&fake, &mut ticket, "a", false);
    fake.forge.merge().await;
    fake.forge.update_issue(1, |i| i.open = false);
    scheduler.tick().await.unwrap();
    let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
    assert_eq!(stored.state, State::Done);
}

#[tokio::test]
async fn a_closed_issue_cancels_the_ticket_even_when_the_host_is_offline() {
    let fake = Fake::new("").await;
    let mut ticket = awaiting(&fake).await;
    let (hub, scheduler) = hosted_with_host(&fake, &mut ticket, "a", true);
    fake.forge.update_issue(1, |i| i.open = false);
    tokio::time::pause();
    tokio::time::advance(crate::host::hub::ONLINE).await;
    assert!(!hub.online("a"));
    scheduler.tick().await.unwrap();
    let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
    assert_eq!(stored.state, State::Cancelled);
}

#[tokio::test]
async fn new_feedback_moves_the_ticket_on_even_when_the_host_is_offline() {
    let fake = Fake::new("").await;
    let mut ticket = awaiting(&fake).await;
    let (hub, scheduler) = hosted_with_host(&fake, &mut ticket, "a", true);
    fake.forge.add_feedback(review_feedback("r1", "Fix this"));
    tokio::time::pause();
    tokio::time::advance(crate::host::hub::ONLINE).await;
    assert!(!hub.online("a"));
    scheduler.tick().await.unwrap();
    let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
    assert_eq!(stored.state, State::AddressingReview);
    assert_ne!(stored.state, State::Blocked);
    assert_eq!(events(&fake, ticket.id, "ERROR"), 0);
}

#[tokio::test]
async fn drain_and_claim_now_are_refused_when_hosts_are_enabled() {
    let fake = Fake::new("").await;
    let mut settings = (*fake.svc.settings).clone();
    let milestone = Intake::Milestone {
        repo: "me/app".into(),
        milestone: "v1".into(),
    };
    for intake in [&milestone, &Intake::Manual, &Intake::Autonomous] {
        assert!(refuse_without_web(&settings, intake).is_ok());
    }
    settings.daemon.hosts.enabled = true;
    for (intake, command) in [(&milestone, "drain"), (&Intake::Manual, "claim --now")] {
        let error = refuse_without_web(&settings, intake).unwrap_err();
        let said = format!("{error:#}");
        assert!(said.contains(command), "{said}");
        assert!(said.contains("needs the web page"), "{said}");
    }
}

#[tokio::test]
async fn a_ticket_that_does_not_use_a_worker_takes_neither_slot_nor_host() {
    let fake = Fake::with_project("", "checks:\n  - {name: ci, run: gh, remote: true}\n").await;
    let mut ticket = claimed(&fake, 1).await.remove(0);
    ticket.state = State::Checking;
    fake.svc.store.save(&mut ticket).unwrap();
    let (hub, scheduler) = hosted(&fake);
    hello(&fake, &hub, "a");

    let free_before = scheduler.slots.free();
    let slot = take_slot(&scheduler, &ticket).await.unwrap();
    assert!(slot.host().is_none(), "no host should be assigned");
    assert_eq!(
        scheduler.slots.free(),
        free_before,
        "no worker slot should be taken"
    );
    assert!(
        hub.hosts().iter().all(|h| h.tickets.is_empty()),
        "the host should not be taken"
    );
}

/// A ticket dispatched to wait for its own busy host, as `dispatch` does;
/// with the clock `paused` from then on.
async fn queued_for_busy_host(
    fake: &Fake,
    paused: bool,
) -> (Arc<Hub>, Arc<Scheduler>, Ticket, Permit, JoinHandle<()>) {
    let mut ticket = claimed(fake, 1).await.remove(0);
    let (hub, scheduler) = hosted_with_host(fake, &mut ticket, "a", false);
    // It answers the main loop's sign-in checks while it is online.
    let host = answering(&hub, "a");
    signed_in(fake, "a");
    let busy = hub.reserve(99, Some("a"), &|_| true, &|_| 1).unwrap();
    if paused {
        tokio::time::pause();
    }
    scheduler.dispatch().unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(scheduler.is_running(ticket.id), "it waits for its host");
    assert_eq!(events(fake, ticket.id, "WAITING_FOR_SLOT"), 1);
    (hub, scheduler, ticket, busy, host)
}

/// Wait, for up to `limit`, until the ticket's job has
/// ended.
async fn left_running(scheduler: &Scheduler, id: i64, limit: Duration) {
    for _ in 0..100 {
        if !scheduler.is_running(id) {
            break;
        }
        tokio::time::sleep(limit / 100).await;
    }
    assert!(!scheduler.is_running(id), "ticket {id} is still running");
}

/// A queued job that waits for its own host lets go of the ticket when that
/// host goes away, so the main loop can cancel it although the host is not
/// back.
#[tokio::test]
async fn a_ticket_queued_for_a_host_that_goes_away_can_be_cancelled() {
    let fake = Fake::new("").await;
    let (hub, scheduler, ticket, _busy, host) = queued_for_busy_host(&fake, true).await;
    // The host stops polling.
    host.abort();
    tokio::time::advance(crate::host::hub::ONLINE).await;
    assert!(!hub.online("a"));
    // The job looks again at least each poll.
    left_running(&scheduler, ticket.id, Duration::from_secs(10)).await;
    assert_eq!(
        events(&fake, ticket.id, "ERROR"),
        0,
        "not the ticket's fault"
    );

    fake.forge.update_issue(1, |i| i.open = false);
    scheduler.tick().await.unwrap();
    let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
    assert_eq!(stored.state, State::Cancelled);
}

/// A ticket cancelled while its job waits for a busy host lets go of the
/// queue at once, instead of holding its place until the host is free.
#[tokio::test]
async fn a_ticket_queued_for_a_busy_host_stops_when_cancelled() {
    let fake = Fake::new("").await;
    // In real time: the host stays online for the whole test.
    let (hub, scheduler, ticket, busy, _host) = queued_for_busy_host(&fake, false).await;
    crate::actions::cancel(&fake.svc, ticket.id).await.unwrap();
    // The wake tells the job to stop, as the web page's cancel does; it lets
    // go of the ticket.
    scheduler.queue_wake(ticket.id);
    scheduler.maintain_woken().await;
    left_running(&scheduler, ticket.id, Duration::from_millis(500)).await;
    assert!(hub.online("a"), "the host never went away");
    drop(busy);
    assert!(
        hub.hosts().iter().all(|h| h.tickets.is_empty()),
        "the cancelled ticket took no host"
    );
    assert_eq!(host_of(&fake, ticket.id), Some("a".into()));
}

/// A host that just said hello gets no ticket before its sign-in is checked:
/// it may have no CLI, and a ticket placed there stays there. The wake that
/// its hello sends checks it, and then gives it the work.
#[tokio::test]
async fn a_new_host_takes_work_only_once_its_sign_in_is_checked() {
    let fake = Fake::new("").await;
    let ticket = claimed(&fake, 1).await.remove(0);
    let (hub, scheduler) = hosted_with_slots(&fake, 0);
    let _host = answering(&hub, "mac");
    let project = fake.svc.settings.project("me/app").unwrap();
    assert!(
        !scheduler.can_run(project, &ticket),
        "mac is not checked yet"
    );
    scheduler.dispatch().unwrap();
    assert!(!scheduler.is_running(ticket.id));
    assert_eq!(host_of(&fake, ticket.id), None);

    scheduler.queue_wake(ticket.id);
    scheduler.maintain_woken().await;
    let checked = fake
        .svc
        .sign_ins
        .found(&sign_in_key(Some("mac"), &the_agent(&fake)));
    assert!(checked.is_some_and(|r| r.ready), "the wake checked mac");
    for _ in 0..100 {
        if host_of(&fake, ticket.id).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(host_of(&fake, ticket.id).as_deref(), Some("mac"));
}

/// `settings` with host `name` running `slots` tickets at once.
fn with_slots(
    settings: &crate::settings::Settings,
    name: &str,
    slots: usize,
) -> crate::settings::Settings {
    let mut settings = settings.clone();
    let host = crate::settings::HostSettings {
        slots,
        ..Default::default()
    };
    settings.daemon.hosts.hosts.insert(name.into(), host);
    settings
}

/// A scheduler that follows `live`'s settings, with a hub, and host `a`
/// running `slots` tickets at once.
fn hosted_live(fake: &Fake, slots: usize) -> (Arc<Hub>, Arc<crate::live::Live>, Arc<Scheduler>) {
    let hub = Hub::new();
    let mut svc = (*fake.svc).clone();
    svc.settings = Arc::new(with_slots(&svc.settings, "a", slots));
    svc.hub = Some(Arc::clone(&hub));
    let live = crate::live::Live::new(svc);
    let mut scheduler = Scheduler::live(Arc::clone(&live), Intake::Manual);
    scheduler.retry_pauses = vec![Duration::ZERO; 4];
    (hub, live, Arc::new(scheduler))
}

/// A host with `slots: 2` runs two tickets at once through the scheduler,
/// and a third waits. A reload that lowers it to 1 while both run keeps
/// them, and the third gets the host only once neither holds it any more.
#[tokio::test]
async fn a_host_runs_as_many_tickets_as_its_slots_and_a_lowered_number_drops_none() {
    let fake = Fake::new("").await;
    let tickets = claimed(&fake, 3).await;
    let (hub, live, scheduler) = hosted_live(&fake, 2);
    hello(&fake, &hub, "a");
    tokio::time::pause();

    let first = take_slot(&scheduler, &tickets[0]).await.unwrap();
    let second = take_slot(&scheduler, &tickets[1]).await.unwrap();
    assert_eq!(host_of(&fake, tickets[1].id).as_deref(), Some("a"));
    assert_eq!(hub.hosts()[0].tickets, [tickets[0].id, tickets[1].id]);
    let mut third = pin!(take_slot(&scheduler, &tickets[2]));
    assert!(waits(&mut third).await, "both slots of the host are taken");

    // The settings are read again with one slot while both tickets run.
    live.reload_file(with_slots(&scheduler.svc().settings, "a", 1))
        .unwrap();
    assert_eq!(scheduler.svc().settings.daemon.hosts.slots("a"), 1);
    assert_eq!(
        hub.hosts()[0].tickets.len(),
        2,
        "no running ticket is dropped"
    );

    drop(first);
    assert!(
        waits(&mut third).await,
        "the host still holds one, its new number"
    );
    drop(second);
    let slot = third.await.unwrap();
    assert_eq!(host_of(&fake, tickets[2].id).as_deref(), Some("a"));
    assert_eq!(hub.hosts()[0].tickets, [tickets[2].id]);
    drop(slot);
}

/// A host lowered from 2 slots to 1 while two tickets run is still full
/// when one of them lets go: a waiting ticket that outranks them does not
/// make them give up their slots one by one for nothing. Once the host is
/// at its new number, the next ticket to change step gives way as usual.
#[tokio::test]
async fn a_host_over_its_lowered_slots_keeps_them_from_an_outranking_waiter() {
    let fake = Fake::new("").await;
    let tickets = claimed(&fake, 3).await;
    let (hub, live, scheduler) = hosted_live(&fake, 2);
    hello(&fake, &hub, "a");
    tokio::time::pause();

    let first = take_slot(&scheduler, &tickets[0]).await.unwrap();
    let second = take_slot(&scheduler, &tickets[1]).await.unwrap();
    let mut third = pin!(take_slot(&scheduler, &tickets[2]));
    assert!(waits(&mut third).await, "both slots of the host are taken");
    live.reload_file(with_slots(&scheduler.svc().settings, "a", 1))
        .unwrap();

    // The third ticket waits for the host and outranks any step at rank 0.
    assert!(
        !scheduler.outranked_on("a", 0),
        "with one slot let go the host would still hold its new number"
    );
    drop(first);
    assert!(
        waits(&mut third).await,
        "the host still holds one, its new number"
    );
    assert!(
        scheduler.outranked_on("a", 0),
        "the slot the holder lets go now is the one the waiter needs"
    );
    drop(second);
    let slot = third.await.unwrap();
    assert_eq!(hub.hosts()[0].tickets, [tickets[2].id]);
    drop(slot);
}
