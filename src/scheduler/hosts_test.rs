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

/// At `max_parallel: 0` the daemon takes no new ticket: it keeps claiming
/// and looking after tickets, but every new one runs on a host, and none
/// falls back to its own machine however long the hosts are away.
#[tokio::test]
async fn a_daemon_with_no_slots_leaves_every_ticket_to_the_hosts() {
    let fake = Fake::new("").await;
    fake.forge.update_issue(1, |_| {});
    let (hub, scheduler) = hosted_with_slots(&fake, 0);
    let project = fake.svc.settings.project("me/app").unwrap();

    // Signed in here, but the daemon takes no new ticket of its own, so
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

/// A scheduler that follows `live`'s settings, with a hub and hosts on, and
/// the daemon's machine at `max_parallel`; its check (`check`) is the
/// project's.
async fn hosted_at(check: &str, max_parallel: usize) -> (Fake, Arc<Hub>, Arc<Scheduler>) {
    // The quiet period is off in the project file, not only in the fake's
    // settings: `set_policy` reads the settings again from the files.
    let review = "review: {reviewers: [me], quiet_period: 0s}\n";
    let fake = Fake::with_daemon(check, review, "hosts: {enabled: true}\n").await;
    let hub = Hub::new();
    let mut svc = (*fake.svc).clone();
    svc.hub = Some(Arc::clone(&hub));
    let live = crate::live::Live::new(svc);
    let mut scheduler = Scheduler::live(live, Intake::Autonomous);
    scheduler.retry_pauses = vec![Duration::ZERO; 4];
    let scheduler = Arc::new(scheduler);
    set_policy(
        &scheduler,
        serde_json::json!({ "max_parallel": max_parallel }),
    );
    (fake, hub, scheduler)
}

/// Change the stored policy as the settings page does, read the settings
/// again, and let the scheduler follow them, as its next dispatch does.
fn set_policy(scheduler: &Scheduler, changes: serde_json::Value) {
    let serde_json::Value::Object(changes) = changes else {
        unreachable!("the changes are an object");
    };
    crate::configure::save_policy(&scheduler.svc(), changes).unwrap();
    scheduler.live.reload().unwrap();
    scheduler.resize();
}

/// Wait, for up to two minutes, until `ready` holds.
async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    while !ready() {
        assert!(std::time::Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn state_of(fake: &Fake, id: i64) -> State {
    fake.svc.store.get(id).unwrap().unwrap().state
}

/// A check that says it runs, then waits for the gate file; the marker and
/// the gate.
fn gated_check(dir: &std::path::Path) -> (String, std::path::PathBuf, std::path::PathBuf) {
    let (marker, gate) = (dir.join("check-running"), dir.join("go"));
    let check = format!(
        "touch {}; while [ ! -f {} ]; do sleep 0.1; done",
        marker.display(),
        gate.display()
    );
    (check, marker, gate)
}

/// With hosts on and no host online, a ticket that started on the daemon's
/// machine has its worktree there. `max_parallel` lowered to 0 while it runs
/// its checks takes no new ticket, but this one goes through its next steps
/// to its pull request, and through a round of review feedback after that:
/// a ticket never moves to another machine, so it would be stuck otherwise.
#[tokio::test]
async fn at_zero_a_ticket_with_its_worktree_here_finishes_and_addresses_review() {
    let dir = tempfile::tempdir().unwrap();
    let (check, marker, gate) = gated_check(dir.path());
    let (fake, _hub, scheduler) = hosted_at(&check, 1).await;
    fake.forge.update_issue(1, |_| {});
    scheduler.tick().await.unwrap();
    until("the check runs", || marker.exists()).await;
    let ticket = fake.svc.store.recent(1).unwrap().remove(0);
    assert!(ticket.worktree.is_some() && ticket.host().is_none());

    set_policy(&scheduler, serde_json::json!({ "max_parallel": 0 }));
    // A second issue is not claimed: nothing takes a new ticket.
    fake.forge.update_issue(2, |_| {});
    scheduler.tick().await.unwrap();
    std::fs::write(&gate, "").unwrap();
    until("the ticket is in review", || {
        state_of(&fake, ticket.id) == State::AwaitingReview
    })
    .await;
    assert_eq!(fake.svc.store.recent(10).unwrap().len(), 1, "#2 waits");

    fake.forge
        .add_feedback(super::tests::review_feedback("line-7"));
    super::tests::settle(&scheduler).await;
    until("the feedback is addressed", || {
        let t = fake.svc.store.get(ticket.id).unwrap().unwrap();
        t.state == State::AwaitingReview && t.handled_feedback.contains(&"line-7".to_owned())
    })
    .await;
    // Only this ticket ever had a slot here.
    let granted = scheduler.slots.granted();
    assert!(granted.iter().all(|id| *id == ticket.id), "{granted:?}");
}

/// At `max_parallel: 0`, a ticket that has not started does not start on the
/// daemon's machine, even with every host offline: it waits for a host.
#[tokio::test]
async fn at_zero_a_new_ticket_waits_for_a_host_with_every_host_offline() {
    let (fake, _hub, scheduler) = hosted_at("", 0).await;
    let ticket = claimed(&fake, 1).await.remove(0);
    scheduler.tick().await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Nothing can take it: it is not started, and waits in the store.
    assert!(!scheduler.is_running(ticket.id));
    assert!(scheduler.slots.granted().is_empty(), "no local slot");
    assert!(scheduler.slots.queue().is_empty());
    assert_eq!(state_of(&fake, ticket.id), State::Queued);
    assert_eq!(host_of(&fake, ticket.id), None);
    let project = scheduler.svc().settings.project("me/app").unwrap().clone();
    assert!(!scheduler.can_work(&project), "no machine takes new work");
}

/// A host at `slots: 0` takes no new ticket, but its own go on there, one at
/// a time. A new ticket does not wait for it: the daemon's machine, which
/// has slots of its own, takes it, and at `max_parallel: 0` it waits for
/// another host.
#[tokio::test]
async fn a_host_at_zero_finishes_its_own_tickets_and_takes_no_new_one() {
    let fake = Fake::new("").await;
    let mut tickets = claimed(&fake, 3).await;
    let (hub, _live, scheduler) = hosted_live(&fake, 0);
    hello(&fake, &hub, "a");
    tokio::time::pause();
    for ticket in &mut tickets[..2] {
        ticket.set_host(Some("a"));
        fake.svc.store.save(ticket).unwrap();
    }
    let project = scheduler.svc().settings.project("me/app").unwrap().clone();
    assert!(
        scheduler.can_run(&project, &tickets[0]),
        "its host is there"
    );

    let first = take_slot(&scheduler, &tickets[0]).await.unwrap();
    assert_eq!(first.host(), Some("a"));
    let mut second = pin!(take_slot(&scheduler, &tickets[1]));
    assert!(waits(&mut second).await, "one at a time at 0");
    assert_eq!(
        scheduler.place(&tickets[2]),
        Place::Local,
        "the new ticket runs here, not on the host at 0"
    );
    drop(first);
    let second = second.await.unwrap();
    assert_eq!(second.host(), Some("a"));
    assert_eq!(hub.hosts()[0].tickets, [tickets[1].id]);
    drop(second);
    assert!(hub.hosts()[0].tickets.is_empty());
}

/// The same host, with the daemon's machine at `max_parallel: 0` too: a new
/// ticket waits for a host that takes new work, and nothing can claim.
#[tokio::test]
async fn a_new_ticket_does_not_go_to_a_host_at_zero() {
    let fake = Fake::new("").await;
    let tickets = claimed(&fake, 1).await;
    let hub = Hub::new();
    let mut svc = (*fake.svc).clone();
    let mut settings = with_slots(&svc.settings, "a", 0);
    settings.daemon.max_parallel = 0;
    settings.daemon.hosts.enabled = true;
    svc.settings = Arc::new(settings);
    svc.hub = Some(Arc::clone(&hub));
    let scheduler = Arc::new(Scheduler::new(Arc::new(svc), Intake::Manual));
    hello(&fake, &hub, "a");
    tokio::time::pause();
    let project = scheduler.svc().settings.project("me/app").unwrap().clone();
    assert!(!scheduler.can_work(&project), "the only host is at 0");
    assert_eq!(scheduler.place(&tickets[0]), Place::Any);
    let mut new = pin!(take_slot(&scheduler, &tickets[0]));
    assert!(waits(&mut new).await, "the host at 0 does not take it");
    assert!(hub.hosts()[0].tickets.is_empty());
    assert!(
        !scheduler.outranked_on("a", 0),
        "it could not take the host"
    );
}

/// `max_parallel` from 1 to 0 and back while one ticket runs here and a new
/// one waits: the new one leaves the daemon's queue at 0 and waits for a
/// host, and back at 1 with no host online it leaves the hosts' queue and
/// runs here once the slot is free. No ticket is lost or left waiting.
#[tokio::test]
async fn going_to_zero_and_back_leaves_no_ticket_waiting() {
    let (fake, _hub, scheduler) = hosted_at("", 1).await;
    let mut tickets = claimed(&fake, 2).await;
    tickets[0].worktree = Some(fake.dir.path().join("tree"));
    fake.svc.store.save(&mut tickets[0]).unwrap();

    let here = take_slot(&scheduler, &tickets[0]).await.unwrap();
    let seat = scheduler.seat(&tickets[1]);
    assert_eq!(scheduler.slots.queue(), [tickets[1].id]);
    set_policy(&scheduler, serde_json::json!({ "max_parallel": 0 }));
    let (_stop, stop) = watch::channel(false);
    let let_go = scheduler.seated(&tickets[1], seat, stop).await.unwrap();
    assert!(!let_go.held(), "the queue let go of the new ticket");
    assert!(scheduler.slots.queue().is_empty());

    // Dispatched again, it waits for a host.
    let (sched, ticket) = (Arc::clone(&scheduler), tickets[1].clone());
    let waiting = tokio::spawn(async move { take_slot(&sched, &ticket).await });
    until("it waits for a host", || {
        scheduler.host_queue.waiting() == [tickets[1].id]
    })
    .await;

    set_policy(&scheduler, serde_json::json!({ "max_parallel": 1 }));
    let moved = waiting.await.unwrap().unwrap();
    assert!(!moved.held(), "it left the hosts' queue");
    assert!(scheduler.host_queue.waiting().is_empty());

    let seat = scheduler.seat(&tickets[1]);
    assert_eq!(scheduler.slots.queue(), [tickets[1].id]);
    drop(here);
    let (_stop, stop) = watch::channel(false);
    let local = scheduler.seated(&tickets[1], seat, stop).await.unwrap();
    assert!(local.held() && local.host().is_none());
    assert!(scheduler.slots.queue().is_empty());
    assert!(scheduler.host_queue.waiting().is_empty());
}

/// While paused no step starts, on the daemon's machine or on a host, and
/// nothing is claimed; a ticket at work gives up its slot at its next step.
/// On resume the waiting tickets go on.
#[tokio::test]
async fn paused_starts_no_step_anywhere_and_resume_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let (check, marker, gate) = gated_check(dir.path());
    let (fake, _hub, scheduler) = hosted_at(&check, 1).await;
    fake.forge.update_issue(1, |_| {});
    scheduler.tick().await.unwrap();
    until("the check runs", || marker.exists()).await;
    let first = fake.svc.store.recent(1).unwrap().remove(0);

    set_policy(&scheduler, serde_json::json!({ "paused": true }));
    let project = scheduler.svc().settings.project("me/app").unwrap().clone();
    assert!(!scheduler.can_work(&project), "nothing is claimed");
    let stopped = stops_at_its_next_step(&fake, &scheduler, &gate, first.id).await;
    fake.forge.update_issue(2, |_| {});
    scheduler.tick().await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(state_of(&fake, first.id), stopped, "no step started");
    assert!(!scheduler.slots.holds(first.id));
    assert_eq!(fake.svc.store.recent(10).unwrap().len(), 1, "#2 waits");

    set_policy(&scheduler, serde_json::json!({ "paused": false }));
    until("the first ticket went on", || {
        state_of(&fake, first.id) == State::AwaitingReview
    })
    .await;
    super::tests::settle(&scheduler).await;
    assert_eq!(fake.svc.store.recent(10).unwrap().len(), 2, "#2 is claimed");
}

/// Open the gate of the paused ticket `id`'s running check: it stops at its
/// next step, waits for its slot again, and its page says it waits for the
/// pause. The state it stopped in.
async fn stops_at_its_next_step(
    fake: &Fake,
    scheduler: &Arc<Scheduler>,
    gate: &std::path::Path,
    id: i64,
) -> State {
    std::fs::write(gate, "").unwrap();
    until("the job gave up its slot", || {
        !scheduler.slots.holds(id) && scheduler.slots.queue() == [id]
    })
    .await;
    let stopped = state_of(fake, id);
    assert!(stopped.needs_slot(), "{stopped}: it has work left");
    until("its page says it waits for the pause", || {
        waits_paused(fake, id)
    })
    .await;
    stopped
}

/// Whether ticket `id` recorded that it waits for a slot because the daemon
/// is paused.
fn waits_paused(fake: &Fake, id: i64) -> bool {
    let all = fake.svc.store.events(id, 0).unwrap();
    all.iter()
        .any(|e| e.kind == "WAITING_FOR_SLOT" && e.payload["paused"] == true)
}

/// While paused no host is handed out, not even a ticket's own; on resume
/// the job waiting for it gets it at once.
#[tokio::test]
async fn paused_hands_out_no_host() {
    let (fake, hub, scheduler) = hosted_at("", 1).await;
    let mut ticket = claimed(&fake, 1).await.remove(0);
    ticket.set_host(Some("a"));
    fake.svc.store.save(&mut ticket).unwrap();
    hello(&fake, &hub, "a");
    set_policy(&scheduler, serde_json::json!({ "paused": true }));
    let (sched, waiting) = (Arc::clone(&scheduler), ticket.clone());
    let mut host_wait = tokio::spawn(async move { take_slot(&sched, &waiting).await });
    assert!(waits(&mut host_wait).await, "no host is handed out");
    assert!(hub.hosts()[0].tickets.is_empty());

    set_policy(&scheduler, serde_json::json!({ "paused": false }));
    let slot = host_wait.await.unwrap().unwrap();
    assert_eq!(slot.host(), Some("a"));
}

/// A job asks at each state change whether to give its slot up; the answer
/// says why, so that its log does not call a pause a ticket nearer done.
#[tokio::test]
async fn a_job_learns_that_it_stops_for_the_pause() {
    use crate::lifecycle::Yield;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (fake, _hub, scheduler) = hosted_at("", 1).await;
    let ticket = claimed(&fake, 1).await.remove(0);
    let yielded = Arc::new(AtomicBool::new(false));
    let ask = scheduler.outranked(0, &yielded, None);
    assert_eq!(ask(&ticket), None);
    assert!(!yielded.load(Ordering::SeqCst));
    set_policy(&scheduler, serde_json::json!({ "paused": true }));
    assert_eq!(ask(&ticket), Some(Yield::Paused));
    assert!(yielded.load(Ordering::SeqCst), "it starts again on resume");
    set_policy(&scheduler, serde_json::json!({ "paused": false }));
    assert_eq!(ask(&ticket), None);
}

/// A host lost between `online_hosts()` and its pass freeing build output
/// ends that pass, logged as skipped, and the daemon's machine is still
/// freed. Fails if the lost host stops the daemon's own pass, or if its
/// pass never ends.
#[tokio::test]
async fn a_host_lost_before_its_clean_is_skipped_and_this_machine_is_still_freed() {
    let extra = "workspace:\n  clean: {run: \"rm -rf target\", after: 0s}\n";
    let fake = Fake::with_project("", extra).await;
    let local = fake.drive(fake.claim(1).await).await.worktree.unwrap();
    std::fs::create_dir_all(local.join("target")).unwrap();
    let (hub, scheduler) = hosted(&fake);
    // Host `a` says hello again at its first call: the call is lost.
    let restart = restarting(&hub, say_hello(&hub, "a"));

    scheduler.free_build();
    let done = || !local.join("target").exists() && lock(&scheduler.freeing).is_empty();
    for _ in 0..200 {
        if done() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!local.join("target").exists(), "this machine was not freed");
    assert!(lock(&scheduler.freeing).is_empty(), "a pass did not end");
    restart.await.unwrap();

    // What the log says of a host gone before its pass.
    let lost = pass_on(scheduler.svc(), Some("gone"), Vec::new()).await;
    let lost = lost.unwrap_err();
    assert!(lost.is::<HostGone>(), "{lost:#}");
    let lines = pass_lines(Some("gone"), &Err(lost));
    assert!(
        lines[0].starts_with("freeing build output skipped host gone: offline"),
        "{lines:?}"
    );
}
