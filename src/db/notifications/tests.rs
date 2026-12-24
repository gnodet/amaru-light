use super::*;
use crate::{db::CronJobSpec, ticket::Origin};
use serde_json::{Value, json};

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("amaru.db")).unwrap();
    (dir, store)
}

fn reopened(dir: &tempfile::TempDir) -> Store {
    Store::open(&dir.path().join("amaru.db")).unwrap()
}

fn claim(store: &Store, number: u64) -> Ticket {
    let claimed = store.claim("me/app", number, "Title", Origin::Manual);
    claimed.unwrap().unwrap()
}

/// Save the ticket in `state` with its event, as the classic lifecycle does.
fn go(store: &Store, ticket: &mut Ticket, state: State, reason: Option<&str>) {
    ticket.state = state;
    ticket.reason = reason.map(str::to_owned);
    let to = json!({ "to": state });
    store.save_with_event(ticket, None, "STATE", &to).unwrap();
}

/// Every notification, oldest first.
fn all(store: &Store) -> Vec<Notification> {
    let mut all = store.notifications(NotificationFilter::All, None, 100);
    all.as_mut().unwrap().reverse();
    all.unwrap()
}

/// Every notification's kind, count and whether it is open, oldest first.
fn told(store: &Store) -> Vec<(Kind, i64, bool)> {
    let row = |n: &Notification| (n.kind, n.count, n.resolved_at.is_none());
    all(store).iter().map(row).collect()
}

fn job(store: &Store) -> i64 {
    let spec = json!({"name": "sweep", "schedule": "0 3 * * *", "type": "shell",
                      "config": {"repo": "me/app"}});
    let spec: CronJobSpec = serde_json::from_value(spec).unwrap();
    store.create_cron_job(&spec).unwrap().id
}

fn run_job(store: &Store, job: i64, exit_code: i32) -> i64 {
    let log = store.cron_log_start(job).unwrap();
    store.cron_log_finish(log, exit_code, "", "oh").unwrap();
    log
}

/// The states of a ticket without a workflow run, from claim to merge.
#[test]
fn follows_a_ticket_without_a_run() {
    let (dir, store) = store();
    let mut ticket = claim(&store, 1);
    go(&store, &mut ticket, State::Implementing, None);
    assert_eq!(told(&store), []);
    go(&store, &mut ticket, State::AwaitingReview, None);
    assert_eq!(told(&store), [(Kind::Review, 1, true)]);
    // Read or not, it is resolved when the ticket goes on.
    let id = all(&store)[0].id;
    assert!(
        store
            .read_notification(id)
            .unwrap()
            .unwrap()
            .read_at
            .is_some()
    );
    assert_eq!(told(&store), [(Kind::Review, 1, true)]);
    go(&store, &mut ticket, State::AddressingReview, None);
    go(&store, &mut ticket, State::Blocked, Some("no headway"));
    go(&store, &mut ticket, State::Blocked, Some("no headway"));
    go(&store, &mut ticket, State::Implementing, None);
    go(&store, &mut ticket, State::Done, None);
    let expected = [
        (Kind::Review, 1, false),
        (Kind::Blocked, 2, false),
        (Kind::Finished, 1, true),
    ];
    assert_eq!(told(&store), expected);
    let before = all(&store);
    drop(store);
    assert_eq!(all(&reopened(&dir)), before, "the same after a restart");
}

/// A ticket cancelled with no event of its own, as when its issue closes.
#[test]
fn an_alert_goes_when_its_ticket_is_cancelled_without_an_event() {
    let (_dir, store) = store();
    let mut ticket = claim(&store, 1);
    go(&store, &mut ticket, State::Blocked, Some("why"));
    ticket.state = State::Cancelled;
    store.save(&mut ticket).unwrap();
    assert_eq!(told(&store), [(Kind::Blocked, 1, false)]);
}

#[test]
fn one_cause_after_the_other_makes_two_alerts() {
    let (_dir, store) = store();
    let mut ticket = claim(&store, 1);
    go(&store, &mut ticket, State::AwaitingReview, None);
    go(&store, &mut ticket, State::Blocked, Some("no headway"));
    let expected = [(Kind::Review, 1, false), (Kind::Blocked, 1, true)];
    assert_eq!(told(&store), expected);
}

#[test]
fn the_last_error_is_merged_into_the_block_that_follows() {
    let (_dir, store) = store();
    let mut ticket = claim(&store, 1);
    let used_up = json!({"error": "overloaded", "count": 5, "retry_in_secs": null});
    store.event(ticket.id, "ERROR", &used_up).unwrap();
    assert_eq!(told(&store), [(Kind::Failed, 1, true)]);
    let id = all(&store)[0].id;
    go(&store, &mut ticket, State::Blocked, Some("overloaded"));
    assert_eq!(told(&store), [(Kind::Blocked, 1, true)]);
    let alert = &all(&store)[0];
    assert_eq!((alert.id, alert.kind, alert.count), (id, Kind::Blocked, 1));
    assert_eq!(alert.severity, Severity::ActionRequired);
    // The workflow's failure, told after the block, says less.
    let failed = json!({"status": "failed", "why": "x"});
    store.event(ticket.id, "RUN_FINISHED", &failed).unwrap();
    assert_eq!(told(&store), [(Kind::Blocked, 1, true)]);
}

/// The merge saves the state and the end of the run, in either order.
#[test]
fn a_ticket_and_its_run_end_with_one_notification() {
    let (_dir, store) = store();
    let mut ticket = claim(&store, 1);
    let ended = json!({"status": "succeeded"});
    go(&store, &mut ticket, State::Done, None);
    let id = all(&store)[0].id;
    store.read_notification(id).unwrap();
    store.event(ticket.id, "RUN_FINISHED", &ended).unwrap();
    assert_eq!(told(&store), [(Kind::Finished, 1, true)]);
    assert_eq!(store.unread_notifications().unwrap(), 0, "nothing new");
    // A person takes the ticket up again: its next end is another one.
    go(&store, &mut ticket, State::Implementing, None);
    store
        .together(|| {
            store.event(ticket.id, "RUN_FINISHED", &ended)?;
            ticket.state = State::Done;
            store.save_with_event(&mut ticket, None, "STATE", &json!({"to": "DONE"}))
        })
        .unwrap();
    let expected = [(Kind::Finished, 1, false), (Kind::Finished, 1, true)];
    assert_eq!(told(&store), expected);
}

/// Take the event `id` of the ticket in again, as it was recorded.
fn replay(store: &Store, ticket: i64, id: i64) {
    let events = store.events(ticket, id - 1).unwrap();
    let e = &events[0];
    let note = Note::of(&e.kind, &e.payload);
    store
        .write(|c| event_recorded(c, id, ticket, &note))
        .unwrap();
}

#[test]
fn a_source_is_taken_in_once() {
    let (dir, store) = store();
    let mut ticket = claim(&store, 1);
    go(&store, &mut ticket, State::Blocked, Some("one"));
    go(&store, &mut ticket, State::Blocked, Some("two"));
    let failing = job(&store);
    let log = run_job(&store, failing, 1);
    let before = all(&store);
    drop(store);
    let store = reopened(&dir);
    let events = store.events(ticket.id, 0).unwrap();
    for e in &events {
        replay(&store, ticket.id, e.id);
    }
    store.cron_log_finish(log, 1, "", "").unwrap();
    assert_eq!(all(&store), before);
    // Nor after the alert is resolved.
    go(&store, &mut ticket, State::Queued, None);
    let before = all(&store);
    for e in &events {
        replay(&store, ticket.id, e.id);
    }
    assert_eq!(all(&store), before);
}

#[test]
fn only_a_change_a_person_sees_is_unread_again() {
    let (_dir, store) = store();
    let mut ticket = claim(&store, 1);
    go(&store, &mut ticket, State::Blocked, Some("one"));
    let id = all(&store)[0].id;
    store.read_notification(id).unwrap();
    go(&store, &mut ticket, State::Blocked, Some("one"));
    assert_eq!(store.unread_notifications().unwrap(), 0);
    go(&store, &mut ticket, State::Blocked, Some("two"));
    assert_eq!(store.unread_notifications().unwrap(), 1);
    let alert = &all(&store)[0];
    assert_eq!((alert.id, alert.count), (id, 3));
    assert_eq!(alert.description.as_deref(), Some("two"));
    // The reason changes without an event, as when a person rejects a step.
    store.read_notification(id).unwrap();
    ticket.reason = Some("three".into());
    store.save(&mut ticket).unwrap();
    let alert = &all(&store)[0];
    assert_eq!((alert.id, alert.count), (id, 3));
    assert_eq!(alert.description.as_deref(), Some("three"));
    assert_eq!(alert.read_at, None);
}

#[test]
fn a_cron_job_has_one_failure_until_it_succeeds() {
    let (_dir, store) = store();
    let id = job(&store);
    run_job(&store, id, 0);
    assert_eq!(told(&store), []);
    run_job(&store, id, 1);
    let log = run_job(&store, id, 1);
    let failed = &all(&store)[0];
    assert_eq!((failed.kind, failed.count), (Kind::CronFailed, 2));
    assert_eq!(failed.source, format!("cron_log:{log}"));
    assert_eq!((failed.cron_job_id, failed.ticket_id), (Some(id), None));
    assert_eq!(failed.repo.as_deref(), Some("me/app"));
    run_job(&store, id, 0);
    assert_eq!(told(&store), [(Kind::CronFailed, 2, false)]);
    // A run that ends well after a later one failed says nothing about it.
    let slow = store.cron_log_start(id).unwrap();
    run_job(&store, id, 1);
    store.cron_log_finish(slow, 0, "", "").unwrap();
    let open = (Kind::CronFailed, 1, true);
    assert_eq!(told(&store)[1..], [open]);
    store.delete_cron_job(id).unwrap();
    assert!(told(&store).iter().all(|(.., open)| !open));
}

/// Two tickets wait for one agent: the alert names the last one, with its
/// project.
#[test]
fn an_agent_has_one_sign_in_alert() {
    let (_dir, store) = store();
    let one = claim(&store, 1).id;
    let two = store.claim("me/other", 2, "Title", Origin::Manual);
    let two = two.unwrap().unwrap().id;
    let out = json!({"agent": "claude", "detail": "Not logged in"});
    let waits = json!({"agent": "claude", "error": "exit 1"});
    store.event(one, "AGENT_SIGNED_OUT", &out).unwrap();
    store.event(one, "WAITING_FOR_SIGN_IN", &waits).unwrap();
    store.event(two, "AGENT_SIGNED_OUT", &out).unwrap();
    assert_eq!(told(&store), [(Kind::SignIn, 2, true)]);
    let shown = all(&store).remove(0);
    assert_eq!(shown.description.as_deref(), Some("Not logged in"));
    assert_eq!(shown.ticket_id, Some(two));
    assert_eq!(shown.repo.as_deref(), Some("me/other"));
    assert_eq!(
        store.sign_in_alerts().unwrap(),
        [("claude".to_owned(), Some(two))]
    );
    store.resolve_sign_in("claude").unwrap();
    assert_eq!(told(&store), [(Kind::SignIn, 2, false)]);
    assert!(store.sign_in_alerts().unwrap().is_empty());
}

/// Most events are the agent's output: they do not need the ticket, and are kept
/// even when it cannot be read.
#[test]
fn a_silent_event_does_not_read_its_ticket() {
    let (_dir, store) = store();
    let id = claim(&store, 1).id;
    let broken = "UPDATE tickets SET data = '{}' WHERE id = ?1";
    store.with(|c| Ok(c.execute(broken, [id])?)).unwrap();
    let text = json!({"text": "Reading the code"});
    store.event(id, "AGENT_TEXT", &text).unwrap();
    assert!(store.last_event(id, "AGENT_TEXT").unwrap().is_some());
}

#[test]
fn marks_all_as_read_up_to_the_last_one_seen() {
    let (dir, store) = store();
    let mut tickets: Vec<Ticket> = (1..=3).map(|n| claim(&store, n)).collect();
    for t in &mut tickets {
        go(&store, t, State::Blocked, Some("why"));
    }
    let ids: Vec<i64> = all(&store).iter().map(|n| n.id).collect();
    store.read_notifications(ids[1]).unwrap();
    drop(store);
    let store = reopened(&dir);
    let unread: Vec<bool> = all(&store).iter().map(|n| n.read_at.is_none()).collect();
    assert_eq!(unread, [false, false, true]);
    assert_eq!(store.unread_notifications().unwrap(), 1);
    assert!(told(&store).iter().all(|(.., open)| *open), "still waiting");
    assert_eq!(store.read_notification(99).unwrap(), None);
}

#[test]
fn deletes_what_was_read_or_resolved_and_no_open_alert() {
    let (_dir, store) = store();
    let mut tickets: Vec<Ticket> = (1..=3).map(|n| claim(&store, n)).collect();
    go(&store, &mut tickets[0], State::Blocked, Some("read, open"));
    go(&store, &mut tickets[1], State::Blocked, Some("resolved"));
    go(&store, &mut tickets[1], State::Queued, None);
    go(&store, &mut tickets[2], State::Done, None);
    let id = job(&store);
    run_job(&store, id, 1);
    // All but the failed job are read.
    let last = all(&store).last().unwrap().id;
    store.read_notifications(last - 1).unwrap();
    let events = store.events(tickets[1].id, 0).unwrap();
    assert_eq!(
        store.prune_notifications("2000-01-01T00:00:00Z").unwrap(),
        0
    );
    assert_eq!(
        store.prune_notifications("9999-01-01T00:00:00Z").unwrap(),
        2
    );
    let expected = [(Kind::Blocked, 1, true), (Kind::CronFailed, 1, true)];
    assert_eq!(told(&store), expected);
    assert_eq!(store.events(tickets[1].id, 0).unwrap(), events);
}

/// A failure that was read long ago and still repeats is kept; one that was
/// read and not updated since is deleted.
#[test]
fn keeps_a_read_failure_that_still_repeats() {
    let (_dir, store) = store();
    let id = job(&store);
    run_job(&store, id, 1);
    store.read_notifications(i64::MAX).unwrap();
    // Read long ago: the first failure is a month old.
    store
        .with(|c| {
            c.execute(
                "UPDATE notifications SET read_at = '2000-01-01T00:00:00Z'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    // It repeated just now: updated_at is recent, read_at is old.
    run_job(&store, id, 1);
    let cutoff = "2020-01-01T00:00:00Z";
    assert_eq!(store.prune_notifications(cutoff).unwrap(), 0);
    assert_eq!(told(&store), [(Kind::CronFailed, 2, true)]);
    // Read, and not updated since either: deleted.
    store
        .with(|c| {
            c.execute(
                "UPDATE notifications SET updated_at = '2000-01-01T00:00:00Z'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(store.prune_notifications(cutoff).unwrap(), 1);
    assert_eq!(told(&store), []);
}

/// Undo the migrations since version 16.
const BACK_TO_16: &str = "DROP INDEX events_moves; DROP TABLE marketplaces;
    DROP TABLE plugin_versions;
    DROP TABLE plugins;
    DROP TABLE follow_ups;
    DROP TABLE notifications;
    ALTER TABLE projects DROP COLUMN attribution;
    ALTER TABLE projects DROP COLUMN backport;
    ALTER TABLE projects DROP COLUMN promote;
    PRAGMA user_version = 16;";

/// A database from before notifications: one alert for each ticket that waits
/// now, none for what happened.
#[test]
fn the_first_start_alerts_about_what_waits_now() {
    let (dir, store) = store();
    let states = [
        State::Blocked,
        State::AwaitingReview,
        State::Done,
        State::Implementing,
    ];
    for (n, state) in (1..).zip(states) {
        let mut ticket = claim(&store, n);
        go(&store, &mut ticket, State::Blocked, Some("old"));
        go(&store, &mut ticket, state, Some("now"));
    }
    store.with(|c| Ok(c.execute_batch(BACK_TO_16)?)).unwrap();
    drop(store);
    let store = reopened(&dir);
    let expected = [(Kind::Blocked, 1, true), (Kind::Review, 1, true)];
    assert_eq!(told(&store), expected);
    assert_eq!(all(&store)[0].description.as_deref(), Some("now"));
    let before = all(&store);
    drop(store);
    assert_eq!(
        all(&reopened(&dir)),
        before,
        "only the first start adds them"
    );
}

#[test]
fn an_event_that_is_undone_leaves_no_notification() {
    let (_dir, store) = store();
    let ticket = claim(&store, 1);
    let failed: Result<()> = store.together(|| {
        store.event(ticket.id, "STATE", &json!({"to": "DONE"}))?;
        anyhow::bail!("stop")
    });
    assert!(failed.is_err());
    assert_eq!(told(&store), []);
}

#[test]
fn pages_and_filters() {
    let (_dir, store) = store();
    let mut done = claim(&store, 1);
    go(&store, &mut done, State::Blocked, Some("resolved"));
    go(&store, &mut done, State::Done, None);
    go(&store, &mut claim(&store, 2), State::Blocked, Some("why"));
    let failing = job(&store);
    run_job(&store, failing, 1);
    let kinds = |filter, before, limit| -> Vec<Value> {
        let page = store.notifications(filter, before, limit).unwrap();
        page.iter().map(|n| json!(n.kind)).collect()
    };
    use NotificationFilter::{ActionRequired, Activity, All, Errors};
    assert_eq!(kinds(ActionRequired, None, 10), ["blocked"]);
    assert_eq!(kinds(Errors, None, 10), ["cron_failed"]);
    assert_eq!(kinds(Activity, None, 10), ["finished"]);
    assert_eq!(kinds(All, None, 2), ["cron_failed", "blocked"]);
    let before = all(&store)[2].id;
    assert_eq!(kinds(All, Some(before), 2), ["finished", "blocked"]);
}
