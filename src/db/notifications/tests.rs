use super::*;
use crate::{
    db::{AdoptPr, NewIssue, migrate},
    ticket::{AdoptMode, Goal, Kind, Origin},
    workflow::{builtin, plan, records::InterventionKind},
};
use serde_json::json;

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("state/amaru.db")).unwrap();
    (dir, store)
}

fn all(store: &Store) -> Vec<Notification> {
    store
        .notifications(NotificationFilter::All, None, 100)
        .unwrap()
}

/// `(subject, severity, resolved)` of each notification, oldest first.
fn summary(store: &Store) -> Vec<(String, Severity, bool)> {
    let mut list: Vec<_> = all(store)
        .into_iter()
        .map(|n| (n.subject, n.severity, n.resolved_at.is_some()))
        .collect();
    list.reverse();
    list
}

fn claim(store: &Store, number: u64) -> Ticket {
    store
        .claim("me/app", number, "Fix it", Origin::Manual)
        .unwrap()
        .unwrap()
}

fn move_to(store: &Store, ticket: &mut Ticket, to: State) {
    let payload = json!({ "from": ticket.state, "to": to });
    ticket.state = to;
    store
        .save_with_event(ticket, None, "STATE", &payload)
        .unwrap();
}

fn block(store: &Store, ticket: &mut Ticket, reason: &str) {
    ticket.reason = Some(reason.into());
    move_to(store, ticket, State::Blocked);
}

fn agent_noise(store: &Store, id: i64) {
    store
        .event(id, "AGENT_PROMPT", &json!({"prompt": "go"}))
        .unwrap();
    store
        .event(id, "AGENT_TEXT", &json!({"text": "working"}))
        .unwrap();
    store
        .event(id, "AGENT_TOOL", &json!({"tool": "Bash"}))
        .unwrap();
    store.event(id, "GUARD_PASSED", &json!({})).unwrap();
}

/// A classic ticket from its claim to its merge: only the review it waited
/// for and its end are told, and the review is settled.
#[test]
fn a_full_classic_ticket_makes_exactly_its_notifications() {
    let (_dir, store) = store();
    let mut t = claim(&store, 1);
    move_to(&store, &mut t, State::Preparing);
    move_to(&store, &mut t, State::Implementing);
    agent_noise(&store, t.id);
    let retried = json!({"error": "flaky", "count": 1, "retry_in_secs": 30});
    store.event(t.id, "ERROR", &retried).unwrap();
    move_to(&store, &mut t, State::Checking);
    move_to(&store, &mut t, State::Publishing);
    move_to(&store, &mut t, State::AwaitingReview);
    move_to(&store, &mut t, State::AddressingReview);
    agent_noise(&store, t.id);
    move_to(&store, &mut t, State::AwaitingReview);
    move_to(&store, &mut t, State::Done);
    assert_eq!(
        summary(&store),
        [
            (notify::attention(t.id), Severity::ActionRequired, true),
            (notify::attention(t.id), Severity::ActionRequired, true),
            (notify::finished(t.id), Severity::Success, false),
        ]
    );
    let done = &all(&store)[0];
    assert_eq!(done.title, "me/app#1 is done");
    assert_eq!(done.ticket_id, Some(t.id));
    assert_eq!(done.repo.as_deref(), Some("me/app"));
}

/// A workflow ticket records `RUN_FINISHED` and then `STATE` to `DONE`: one
/// notification.
#[test]
fn a_finished_run_and_the_done_ticket_are_one_notification() {
    let (_dir, store) = store();
    let mut t = claim(&store, 2);
    let graph = builtin::default_graph();
    let run = store
        .start_run(
            t.id,
            builtin::DEFAULT_ID,
            1,
            &plan::start_at(&graph, &graph.start),
        )
        .unwrap();
    store
        .run_event(
            t.id,
            (run.id, None),
            "RUN_FINISHED",
            &json!({"status": "succeeded"}),
        )
        .unwrap();
    move_to(&store, &mut t, State::Done);
    let list = all(&store);
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].count, 2);
    assert_eq!(list[0].severity, Severity::Success);
    assert_eq!(list[0].run_id, Some(run.id));
    assert_eq!(list[0].kind, "STATE_DONE");
}

/// Start a run for the ticket and ask a person `kind` on its first step, as
/// a step does. Returns the run, the step and the intervention.
fn ask(store: &Store, t: &Ticket, kind: InterventionKind) -> (i64, i64, i64) {
    let graph = builtin::default_graph();
    let first = plan::start_at(&graph, &graph.start);
    let run = store
        .start_run(t.id, builtin::DEFAULT_ID, 1, &first)
        .unwrap();
    let step = store.steps(run.id).unwrap()[0].id;
    let asked = store
        .open_intervention(run.id, step, kind, &json!({}))
        .unwrap();
    let payload = json!({"id": asked, "kind": kind, "node": "implement"});
    store
        .run_event(t.id, (run.id, Some(step)), "INTERVENTION_OPENED", &payload)
        .unwrap();
    (run.id, step, asked)
}

/// A step asks a question and the ticket blocks: one alert, with the
/// question's text, which reading leaves open.
#[test]
fn an_intervention_and_its_block_are_one_alert() {
    let (_dir, store) = store();
    let mut t = claim(&store, 3);
    move_to(&store, &mut t, State::Implementing);
    ask(&store, &t, InterventionKind::Question);
    block(&store, &mut t, "the workflow waits for an answer");
    let list = all(&store);
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].title, "me/app#3 has a question");
    assert_eq!(list[0].description, "Fix it (step implement)");
    assert_eq!(list[0].count, 2);
    assert!(store.read_notification(list[0].id).unwrap());
    let read = store.notification(list[0].id).unwrap().unwrap();
    assert!(read.read_at.is_some() && read.resolved_at.is_none());
}

/// The answer alone leaves the alert open while the ticket stays blocked;
/// going on resolves it.
#[test]
fn an_answered_intervention_resolves_when_the_ticket_goes_on() {
    let (_dir, store) = store();
    let mut t = claim(&store, 3);
    let (run, step, asked) = ask(&store, &t, InterventionKind::Question);
    block(&store, &mut t, "the workflow waits for an answer");
    store.answer_intervention(asked, &json!({}), "me").unwrap();
    let answered = json!({"id": asked, "kind": "question"});
    store
        .run_event(t.id, (run, Some(step)), "INTERVENTION_ANSWERED", &answered)
        .unwrap();
    assert!(all(&store)[0].resolved_at.is_none());
    t.reason = None;
    t.state = State::Implementing;
    store
        .save_with_event(&mut t, None, "UNBLOCKED", &json!({"by": "me"}))
        .unwrap();
    assert!(all(&store)[0].resolved_at.is_some());
}

/// An approval that waits while the ticket goes on with another branch stays
/// open, and resolves when the run ends and cancels it.
#[test]
fn an_open_intervention_keeps_its_alert_until_its_run_ends() {
    let (_dir, store) = store();
    let mut t = claim(&store, 4);
    let (run, _, _) = ask(&store, &t, InterventionKind::Approval);
    move_to(&store, &mut t, State::Implementing);
    assert_eq!(all(&store)[0].title, "me/app#4 waits for an approval");
    assert!(all(&store)[0].resolved_at.is_none());
    store.cancel_run(run, "the person cancelled").unwrap();
    assert!(all(&store)[0].resolved_at.is_some());
}

/// Retries used up, then the block: one alert, the block's reason as its
/// text, and action required.
#[test]
fn an_error_merges_into_the_block_that_follows() {
    let (_dir, store) = store();
    let mut t = claim(&store, 5);
    move_to(&store, &mut t, State::Implementing);
    let error = json!({"error": "boom", "count": 3, "retry_in_secs": null});
    store.event(t.id, "ERROR", &error).unwrap();
    assert_eq!(all(&store)[0].severity, Severity::Error);
    block(&store, &mut t, "the agent failed three times");
    let list = all(&store);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].severity, Severity::ActionRequired);
    assert_eq!(list[0].description, "the agent failed three times");
}

#[test]
fn a_sign_in_alert_resolves_when_the_agent_works_again() {
    let (_dir, store) = store();
    let mut t = claim(&store, 6);
    move_to(&store, &mut t, State::Implementing);
    let out = json!({"agent": "claude", "detail": "not logged in"});
    store.event(t.id, "AGENT_SIGNED_OUT", &out).unwrap();
    store
        .event(t.id, "WAITING_FOR_SIGN_IN", &json!({"error": "x"}))
        .unwrap();
    let list = all(&store);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].title, "me/app#6 waits for claude to be signed in");
    assert!(list[0].resolved_at.is_none());
    store
        .event(t.id, "AGENT_PROMPT", &json!({"prompt": "go"}))
        .unwrap();
    assert!(all(&store)[0].resolved_at.is_some());
}

/// A Jira ticket, a `tickets_from` ticket and an adopted pull request.
fn tickets_of_every_kind(store: &Store) -> Vec<Ticket> {
    let issue = |number, key: Option<&str>| crate::forge::Issue {
        number,
        key: key.map(Into::into),
        title: "Elsewhere".into(),
        ..crate::forge::Issue::default()
    };
    let kinds = [
        (Kind::Jira, issue(12, Some("PROJ-12"))),
        (Kind::External("other/repo".into()), issue(9, None)),
    ];
    let mut tickets: Vec<Ticket> = kinds
        .iter()
        .map(|(kind, issue)| {
            let new = NewIssue {
                kind,
                issue,
                goal: Goal::Implement,
                origin: Origin::Manual,
            };
            store.claim_issue("me/app", &new).unwrap().unwrap()
        })
        .collect();
    tickets.push(store.claim_pr(&adopted()).unwrap().unwrap());
    tickets
}

fn adopted() -> AdoptPr {
    AdoptPr {
        repo: "me/app".into(),
        number: 40,
        title: "PR".into(),
        branch: "amaru/adopt-40".into(),
        base: "main".into(),
        origin: Origin::Adopted,
        adopt_mode: AdoptMode::Takeover,
        head_ref: None,
        push_to: None,
    }
}

/// Jira, `tickets_from` and adopted tickets are told as GitHub issues are,
/// named by what they work on.
#[test]
fn every_kind_of_ticket_is_told() {
    let (_dir, store) = store();
    for t in &mut tickets_of_every_kind(&store) {
        move_to(&store, t, State::AwaitingReview);
    }
    let mut titles: Vec<String> = all(&store).into_iter().map(|n| n.title).collect();
    titles.sort();
    assert_eq!(
        titles,
        [
            "PROJ-12 waits for a review",
            "me/app#40 waits for a review",
            "other/repo#9 waits for a review",
        ]
    );
}

#[test]
fn a_source_applied_twice_changes_nothing() {
    let (_dir, store) = store();
    let t = claim(&store, 7);
    let effect = notify::classify("STATE", &json!({"to": "BLOCKED"}), &t);
    let about = About::ticket(&t, None);
    store
        .write(|c| apply(c, "event:999", &effect, &about))
        .unwrap();
    let before = all(&store);
    store
        .write(|c| apply(c, "event:999", &effect, &about))
        .unwrap();
    assert_eq!(all(&store), before);
    assert_eq!(before[0].count, 1);
}

/// A repeat with the same text leaves a read notification read; one that
/// says something new makes it unread again.
#[test]
fn only_a_repeat_that_says_something_new_is_unread_again() {
    let (_dir, store) = store();
    let mut t = claim(&store, 8);
    block(&store, &mut t, "first");
    let id = all(&store)[0].id;
    store.read_notification(id).unwrap();
    block(&store, &mut t, "first");
    let same = store.notification(id).unwrap().unwrap();
    assert!(same.read_at.is_some());
    assert_eq!(same.count, 2);
    block(&store, &mut t, "second");
    let new = store.notification(id).unwrap().unwrap();
    assert!(new.read_at.is_none());
    assert_eq!(new.description, "second");
}

/// Ids and read state survive a restart, and marking all as read leaves one
/// that arrived after the page listed them unread.
#[test]
fn read_state_survives_a_restart_and_all_stops_at_up_to() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state/amaru.db");
    let store = Store::open(&path).unwrap();
    let mut a = claim(&store, 9);
    let mut b = claim(&store, 10);
    let mut c = claim(&store, 11);
    move_to(&store, &mut a, State::AwaitingReview);
    move_to(&store, &mut b, State::AwaitingReview);
    let shown = all(&store)[0].id;
    move_to(&store, &mut c, State::AwaitingReview);
    assert_eq!(store.read_notifications(shown, None).unwrap(), 2);
    assert_eq!(store.unread_notifications().unwrap(), 1);
    let before = all(&store);
    drop(store);
    let again = Store::open(&path).unwrap();
    assert_eq!(all(&again), before);
    assert_eq!(again.unread_notifications().unwrap(), 1);
    assert!(!again.read_notification(12_345).unwrap());
}

#[test]
fn a_failed_cron_job_is_told_until_it_runs_well() {
    let (_dir, store) = store();
    let spec = crate::db::CronJobSpec {
        name: "nightly".into(),
        schedule: "0 3 * * *".into(),
        job_type: "shell".into(),
        config: json!({"command": "false"}),
        enabled: true,
    };
    let job = store.create_cron_job(&spec).unwrap();
    let log = store.cron_log_start(job.id).unwrap();
    store.cron_log_finish(log, 1, "", "it broke").unwrap();
    let again = store.cron_log_start(job.id).unwrap();
    store.cron_log_finish(again, 1, "", "it broke").unwrap();
    let list = all(&store);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].subject, format!("cron:{}:failed", job.id));
    assert_eq!(list[0].cron_job_id, Some(job.id));
    assert_eq!(list[0].count, 2);
    assert_eq!(list[0].severity, Severity::Error);
    let good = store.cron_log_start(job.id).unwrap();
    store.cron_log_finish(good, 0, "ok", "").unwrap();
    assert!(all(&store)[0].resolved_at.is_some());
}

/// Old read or resolved notifications go; an unresolved alert stays however
/// old, and the events stay.
#[test]
fn retention_never_deletes_an_unresolved_alert() {
    let (_dir, store) = store();
    let mut waiting = claim(&store, 12);
    let mut done = claim(&store, 13);
    let mut read = claim(&store, 14);
    move_to(&store, &mut waiting, State::AwaitingReview);
    move_to(&store, &mut done, State::AwaitingReview);
    move_to(&store, &mut done, State::Done);
    move_to(&store, &mut read, State::Blocked);
    let read_id = all(&store)[0].id;
    store.read_notification(read_id).unwrap();
    let events = store.events(done.id, 0).unwrap().len();
    let old = "UPDATE notifications SET updated_at = '2000-01-01T00:00:00+00:00'";
    store.with(|c| Ok(c.execute(old, [])?)).unwrap();
    // The review of `done` (resolved) and its success; the block stays, read
    // or not, as long as its ticket is blocked.
    let gone = store.prune_notifications("2001-01-01T00:00:00+00:00");
    assert_eq!(gone.unwrap(), 2);
    let alert = |id| (notify::attention(id), Severity::ActionRequired, false);
    assert_eq!(summary(&store), [alert(waiting.id), alert(read.id)]);
    assert_eq!(store.events(done.id, 0).unwrap().len(), events);
    assert_eq!(store.prune_notifications(&now()).unwrap(), 0);
}

/// Make the store as a build before notifications left it.
fn before_notifications(store: &Store) {
    let before = "DROP TABLE notifications; DROP TABLE notification_sources;";
    store
        .with(|c| {
            c.execute_batch(before)?;
            c.execute_batch(&format!("PRAGMA user_version = {}", migrate::latest() - 1))?;
            Ok(())
        })
        .unwrap();
}

/// The first start with notifications: tickets that wait for a person get an
/// alert each, and older events make nothing.
#[test]
fn the_first_start_alerts_the_tickets_that_wait() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state/amaru.db");
    let store = Store::open(&path).unwrap();
    let mut waiting = claim(&store, 15);
    let mut blocked = claim(&store, 16);
    let mut done = claim(&store, 17);
    move_to(&store, &mut waiting, State::AwaitingReview);
    block(&store, &mut blocked, "stuck");
    move_to(&store, &mut done, State::Done);
    before_notifications(&store);
    drop(store);
    let again = Store::open(&path).unwrap();
    let mut list: Vec<_> = all(&again)
        .into_iter()
        .map(|n| (n.ticket_id, n.title, n.description))
        .collect();
    list.sort();
    let row = |id, title: &str, text: &str| (Some(id), title.to_owned(), text.to_owned());
    assert_eq!(
        list,
        [
            row(waiting.id, "me/app#15 waits for a review", "Fix it"),
            row(blocked.id, "me/app#16 is blocked", "stuck"),
        ]
    );
}

#[test]
fn filters_and_pages_newest_first() {
    let (_dir, store) = store();
    for number in 20..25 {
        let mut t = claim(&store, number);
        move_to(&store, &mut t, State::AwaitingReview);
    }
    let first = store
        .notifications(NotificationFilter::All, None, 2)
        .unwrap();
    assert_eq!(first[0].title, "me/app#24 waits for a review");
    let next = store
        .notifications(NotificationFilter::All, Some(first[1].id), 10)
        .unwrap();
    assert_eq!(next.len(), 3);
    store.read_notification(first[0].id).unwrap();
    let unread = store
        .notifications(NotificationFilter::Unread, None, 10)
        .unwrap();
    assert_eq!(unread.len(), 4);
    assert_eq!(NotificationFilter::parse("nope"), None);
}

/// "Mark all as read" with the time of the list leaves unread an older
/// notification that a repeat changed since.
#[test]
fn reading_all_as_of_a_list_keeps_a_changed_repeat_unread() {
    let (_dir, store) = store();
    let mut a = claim(&store, 30);
    let mut b = claim(&store, 31);
    block(&store, &mut a, "first");
    move_to(&store, &mut b, State::AwaitingReview);
    let listed = all(&store);
    let as_of = now();
    std::thread::yield_now();
    block(&store, &mut a, "second");
    let marked = store.read_notifications(listed[0].id, Some(&as_of));
    assert_eq!(marked.unwrap(), 1);
    let changed = store.notification(listed[1].id).unwrap().unwrap();
    assert!(changed.read_at.is_none(), "{changed:?}");
}

/// A rejection leaves the ticket blocked with a new reason, saved without an
/// event: the alert says the reason, not the approval nobody waits for.
#[test]
fn an_alert_whose_intervention_closed_says_what_the_ticket_waits_for() {
    let (_dir, store) = store();
    let mut t = claim(&store, 32);
    let (run, _, asked) = ask(&store, &t, InterventionKind::Approval);
    block(&store, &mut t, "the workflow waits for an approval");
    assert_eq!(all(&store)[0].title, "me/app#32 waits for an approval");
    store
        .answer_intervention(asked, &json!({"approved": false}), "me")
        .unwrap();
    store.cancel_run(run, "rejected").unwrap();
    t.reason = Some("me rejected it".into());
    store.save(&mut t).unwrap();
    let alert = &all(&store)[0];
    assert_eq!(
        (alert.title.as_str(), alert.description.as_str()),
        ("me/app#32 is blocked", "me rejected it")
    );
    assert!(alert.resolved_at.is_none());
}

/// A failed run and the block that follows are one alert, which unblocking
/// resolves.
#[test]
fn a_failed_run_merges_into_the_block_that_follows() {
    let (_dir, store) = store();
    let mut t = claim(&store, 33);
    let graph = builtin::default_graph();
    let first = plan::start_at(&graph, &graph.start);
    let run = store
        .start_run(t.id, builtin::DEFAULT_ID, 1, &first)
        .unwrap();
    let failed = json!({"status": "failed", "why": "the checks failed"});
    store
        .run_event(t.id, (run.id, None), "RUN_FINISHED", &failed)
        .unwrap();
    block(&store, &mut t, "the run failed: the checks failed");
    let list = summary(&store);
    assert_eq!(
        list,
        [(notify::attention(t.id), Severity::ActionRequired, false)]
    );
    move_to(&store, &mut t, State::Implementing);
    assert!(summary(&store)[0].2);
}

/// Settling kinds cancels a duplicate that waited for a review: its alert
/// resolves.
#[test]
fn a_duplicate_cancelled_by_settling_kinds_resolves_its_alert() {
    let (_dir, store) = store();
    let mut old = claim(&store, 34);
    move_to(&store, &mut old, State::AwaitingReview);
    // An older build left a second unfinished ticket of the item, before
    // tickets had kinds.
    let mut new = claim(&store, 35);
    store.unsettle_kinds().unwrap();
    let same =
        "UPDATE tickets SET number = 34, data = json_set(data, '$.number', 34) WHERE id = ?1";
    store.with(|c| Ok(c.execute(same, [new.id])?)).unwrap();
    new.number = 34;
    store.settle_kinds("me/app", &Kind::GitHub).unwrap();
    assert_eq!(store.get(old.id).unwrap().unwrap().state, State::Cancelled);
    assert!(summary(&store)[0].2, "{:?}", all(&store));
}

/// At the first start, a ticket that is not blocked but has an approval
/// waiting gets its alert too.
#[test]
fn the_first_start_alerts_an_open_intervention() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state/amaru.db");
    let store = Store::open(&path).unwrap();
    let mut t = claim(&store, 36);
    ask(&store, &t, InterventionKind::Approval);
    move_to(&store, &mut t, State::Implementing);
    before_notifications(&store);
    drop(store);
    let again = Store::open(&path).unwrap();
    let list = all(&again);
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].title, "me/app#36 waits for an approval");
}
