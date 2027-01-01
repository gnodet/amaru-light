use super::*;
use crate::ticket::{Kind as Item, Origin, TicketData};
use serde_json::json;

fn ticket() -> Ticket {
    let mut ticket = Ticket::new(12, "me/app".into(), 7, "Add it".into(), Origin::Manual);
    ticket.reason = Some("no idea".into());
    ticket
}

/// The kind, severity and description an event makes.
type Made = Option<(Kind, Severity, Option<&'static str>)>;

fn check(rows: &[(&str, Value, Made)]) {
    for (kind, payload, expected) in rows {
        let draft = classify(&Note::of(kind, payload), &ticket());
        let made = draft
            .as_ref()
            .map(|d| (d.kind, d.kind.severity(), d.description.as_deref()));
        assert_eq!(made, *expected, "{kind} {payload}");
        if let Some(d) = draft {
            assert!(may_tell(kind), "{kind}");
            assert_eq!((d.ticket, d.repo.as_deref()), (Some(12), Some("me/app")));
        }
    }
}

#[test]
fn tells_what_waits_for_a_person() {
    use Severity::ActionRequired as Act;
    let asked = |kind| json!({"id": 1, "kind": kind, "node": "a", "reason": "Which API?"});
    let why = Some("Which API?");
    let opened = "INTERVENTION_OPENED";
    let review = Some((Kind::Review, Act, Some("Add it")));
    let blocked = Some((Kind::Blocked, Act, Some("no idea")));
    let out = json!({"agent": "claude", "detail": "Not logged in"});
    let waits = json!({"agent": "claude", "error": "exit 1"});
    check(&[
        ("STATE", json!({"to": "AWAITING_REVIEW"}), review),
        ("STATE", json!({"from": "QUEUED", "to": "BLOCKED"}), blocked),
        (opened, asked("approval"), Some((Kind::Approval, Act, why))),
        (opened, asked("input"), Some((Kind::Input, Act, why))),
        (opened, asked("question"), Some((Kind::Question, Act, why))),
        (opened, asked("unblock"), Some((Kind::Unblock, Act, why))),
        (
            "AGENT_SIGNED_OUT",
            out,
            Some((Kind::SignIn, Act, Some("Not logged in"))),
        ),
        (
            "WAITING_FOR_SIGN_IN",
            waits,
            Some((Kind::SignIn, Act, None)),
        ),
    ]);
}

/// A ticket that reviews a pull request waits for its author to push, not for a
/// person's review; what else it waits for is told.
#[test]
fn a_ticket_that_reviews_asks_for_no_review() {
    let mut reviewer = ticket();
    reviewer.data = TicketData::Review(Box::default());
    let told = |to: &str| {
        let made = classify(&Note::of("STATE", &json!({ "to": to })), &reviewer);
        made.map(|d| d.kind)
    };
    assert_eq!(told("AWAITING_REVIEW"), None);
    assert_eq!(told("BLOCKED"), Some(Kind::Blocked));
    assert_eq!(told("DONE"), Some(Kind::Finished));
    reviewer.state = State::AwaitingReview;
    assert_eq!(waiting(&reviewer, &[]), None);
    reviewer.state = State::Blocked;
    let kind = waiting(&reviewer, &[]).map(|d| d.kind);
    assert_eq!(kind, Some(Kind::Blocked));
}

#[test]
fn tells_how_work_ended() {
    let done = Some((Kind::Finished, Severity::Success, Some("Add it")));
    let run_failed = Some((Kind::RunFailed, Severity::Error, Some("a failed")));
    let failed = Some((Kind::Failed, Severity::Error, Some("overloaded")));
    let used_up = json!({"error": "overloaded", "count": 5, "retry_in_secs": null});
    check(&[
        ("STATE", json!({"to": "DONE"}), done),
        ("RUN_FINISHED", json!({"status": "succeeded"}), done),
        (
            "RUN_FINISHED",
            json!({"status": "failed", "why": "a failed"}),
            run_failed,
        ),
        ("ERROR", used_up, failed),
    ]);
}

#[test]
fn everything_else_is_silent() {
    let retried = json!({"error": "overloaded", "count": 1, "retry_in_secs": 30});
    let mut rows = vec![
        ("ERROR", retried, None),
        ("ERROR", json!({"error": "no word of a retry"}), None),
        ("RUN_FINISHED", json!({"status": "cancelled"}), None),
        ("STATE", json!({"to": "IMPLEMENTING"}), None),
        ("STATE", json!({"to": "CANCELLED"}), None),
        ("STATE", json!({}), None),
        ("INTERVENTION_OPENED", json!({"kind": "new"}), None),
    ];
    for kind in [
        "CANCELLED",
        "CLAIMED",
        "STEP_STARTED",
        "STEP_FINISHED",
        "AGENT_TEXT",
        "AGENT_TOOL",
        "AGENT_PROMPT",
        "GUARD_PASSED",
        "CONFIG_CHANGED",
        "A_KIND_NOBODY_LISTED",
    ] {
        rows.push((kind, json!({"to": "BLOCKED", "status": "failed"}), None));
    }
    check(&rows);
}

#[test]
fn a_cron_job_is_told_when_it_fails() {
    assert_eq!(classify_cron(3, "sweep", None, 0), None);
    let d = classify_cron(3, "sweep", Some("me/app"), 2).unwrap();
    assert_eq!(
        (d.kind, d.kind.severity()),
        (Kind::CronFailed, Severity::Error)
    );
    assert_eq!((d.subject.as_str(), d.cron_job), ("cron:3:failed", Some(3)));
    assert_eq!(d.title, "Cron job sweep failed");
}

/// A ticket's number is an issue here, a Jira key, an issue elsewhere or a pull
/// request.
#[test]
fn names_each_ticket_as_its_tracker_does() {
    let payload = json!({"to": "AWAITING_REVIEW"});
    let title = |change: &dyn Fn(&mut Ticket)| {
        let mut ticket = ticket();
        change(&mut ticket);
        classify(&Note::of("STATE", &payload), &ticket)
            .unwrap()
            .title
    };
    assert_eq!(title(&|_| {}), "me/app#7 waits for a review");
    let jira = title(&|t| {
        t.kind = Item::Jira;
        t.key = Some("APP-7".into());
    });
    assert_eq!(jira, "APP-7 waits for a review");
    let elsewhere = title(&|t| t.kind = Item::External("me/issues".into()));
    assert_eq!(elsewhere, "me/issues#7 waits for a review");
    let adopted = title(&|t| {
        t.kind = Item::PullRequest;
        t.origin = Origin::Adopted;
    });
    assert_eq!(adopted, "me/app#7 waits for a review");
    let discussion = title(&|t| t.kind = Item::Discussion);
    assert_eq!(discussion, "me/app ~ 7 has a reply");
}

#[test]
fn a_long_reason_is_cut_between_characters() {
    let mut ticket = ticket();
    ticket.reason = Some("é".repeat(MAX_DESCRIPTION + 1));
    let d = classify(&Note::of("STATE", &json!({"to": "BLOCKED"})), &ticket).unwrap();
    let cut = d.description.unwrap();
    assert_eq!(cut, format!("{}…", "é".repeat(MAX_DESCRIPTION)));
}
