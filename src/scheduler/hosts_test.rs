//! The scheduler with remote hosts: placement, waiting, and a host that
//! stops answering. The hub is driven by hand, as a host's polls would.

use super::run::Slot;
use super::{hosts::Place, *};
use crate::{
    host::{
        Hub,
        protocol::{Answer, Done, Hello, Poll},
    },
    process::Exit,
    site::HostGone,
    testing::Fake,
    ticket::{State, Ticket},
};
use anyhow::Result;
use std::{collections::BTreeSet, pin::pin, time::Duration};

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
    let hub = Hub::new();
    let mut svc = (*fake.svc).clone();
    svc.hub = Some(Arc::clone(&hub));
    let mut scheduler = Scheduler::new(Arc::new(svc), Intake::Manual);
    scheduler.retry_pauses = vec![Duration::ZERO; 4];
    (hub, Arc::new(scheduler))
}

fn hello(hub: &Hub, name: &str) -> String {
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
    let (hub, session) = (Arc::clone(hub), hello(hub, name));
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
                hello(&hub, "a");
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
    fake.svc.store.get(id).unwrap().unwrap().host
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
    hello(&hub, "a");
    hello(&hub, "b");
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
    assert_eq!(hub.hosts().iter().filter(|h| h.ticket.is_some()).count(), 0);
}

#[tokio::test]
async fn a_ticket_waits_for_its_own_host_while_the_other_is_free() {
    let fake = Fake::new("").await;
    let mut ticket = claimed(&fake, 1).await.remove(0);
    ticket.host = Some("a".into());
    fake.svc.store.save(&mut ticket).unwrap();
    let (hub, scheduler) = hosted(&fake);
    hello(&hub, "a");
    hello(&hub, "b");
    let busy = hub.reserve(99, Some("a"), &|_| true).unwrap();
    tokio::time::pause();

    let mut slot = pin!(take_slot(&scheduler, &ticket));
    assert!(waits(&mut slot).await, "its host is busy");
    let b = hub.hosts().into_iter().find(|h| h.name == "b").unwrap();
    assert_eq!(b.ticket, None, "the other host is not taken for it");

    drop(busy);
    let slot = slot.await.unwrap();
    assert_eq!(hub.hosts()[0].ticket, Some(ticket.id));
    drop(slot);
}

#[tokio::test]
async fn placement_follows_the_ticket_and_the_hub() {
    let fake = Fake::new("").await;
    let mut ticket = claimed(&fake, 1).await.remove(0);
    let (_hub, hosted) = hosted(&fake);
    let plain = Scheduler::new(Arc::clone(&fake.svc), Intake::Manual);
    assert_eq!(plain.place(&ticket), Place::Local, "no hub is local");
    assert_eq!(hosted.place(&ticket), Place::Any);
    ticket.worktree = Some("/work/tree".into());
    assert_eq!(
        hosted.place(&ticket),
        Place::Local,
        "it started before hosts"
    );
    ticket.host = Some("a".into());
    assert_eq!(hosted.place(&ticket), Place::Host("a".into()));
}

#[tokio::test]
async fn nothing_is_claimed_with_no_host_online() {
    let fake = Fake::new("").await;
    fake.forge.update_issue(1, |_| {});
    let (hub, scheduler) = hosted(&fake);
    scheduler.tick().await.unwrap();
    assert!(fake.svc.store.recent(10).unwrap().is_empty());
    let project = fake.svc.settings.project("me/app").unwrap();
    assert!(!scheduler.can_work(project));

    hello(&hub, "a");
    assert!(scheduler.can_work(project));
    // A host where the agent is signed out does not count.
    let key = sign_in_key(Some("a"), "claude");
    let found = crate::login::Readiness {
        ready: false,
        detail: "signed out".into(),
        checked_at: crate::db::now(),
        cloud_fingerprint: None,
    };
    fake.svc.sign_ins.record(&key, "default:claude", found);
    assert!(!scheduler.can_work(project));
}

#[tokio::test]
async fn a_ticket_runs_only_where_its_host_is_signed_in() {
    let fake = Fake::new("").await;
    let mut ticket = claimed(&fake, 1).await.remove(0);
    let (hub, scheduler) = hosted(&fake);
    let project = fake.svc.settings.project("me/app").unwrap();
    assert!(!scheduler.can_run(project, &ticket), "no host is online");
    hello(&hub, "a");
    assert!(scheduler.can_run(project, &ticket));
    ticket.host = Some("b".into());
    assert!(!scheduler.can_run(project, &ticket), "its host is offline");
    hello(&hub, "b");
    assert!(scheduler.can_run(project, &ticket));
}

#[tokio::test]
async fn a_host_that_is_lost_leaves_the_error_count_at_zero() {
    let fake = Fake::new("").await;
    let mut ticket = claimed(&fake, 1).await.remove(0);
    ticket.host = Some("a".into());
    fake.svc.store.save(&mut ticket).unwrap();
    let (hub, scheduler) = hosted(&fake);
    let session = hello(&hub, "a");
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
    hello(&hub, "silent");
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
    ticket.host = Some("a".into());
    fake.svc.store.save(&mut ticket).unwrap();
    let (hub, scheduler) = hosted(&fake);
    hello(&hub, "a");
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
    for _ in 0..200 {
        if lock(&plain.running).is_empty() {
            break;
        }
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
    ticket.host = Some(host.to_owned());
    fake.svc.store.save(ticket).unwrap();
    let (hub, scheduler) = hosted(fake);
    if seen {
        hello(&hub, host);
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
    hello(&hub, "a");

    let seat = scheduler.seat(&ticket);
    let slot = scheduler.seated(&ticket, seat).await.unwrap();
    assert!(slot.host().is_none(), "no host should be assigned");
    assert!(
        hub.hosts().iter().all(|h| h.ticket.is_none()),
        "the host should not be taken"
    );
}
