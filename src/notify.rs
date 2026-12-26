//! Which of what happens a person needs to know.
//!
//! The `events` table records everything that happens to a ticket, agent
//! output and tool calls included. [`classify`] decides, for one event and its
//! ticket, whether it is worth a notification, and which earlier ones it
//! settles. It is a pure function: the store (`src/db/notifications.rs`)
//! calls it on the event write path and keeps the result; [`prune`] deletes
//! old ones.
//!
//! An event kind that [`classify`] does not name gives nothing, so a new kind
//! stays silent until someone decides otherwise.
//!
//! Three kinds of information:
//!
//! | Kind | Meaning | Where it lives |
//! | --- | --- | --- |
//! | Technical event | Something happened | `events` |
//! | Notification | Worth telling the user | `notifications` |
//! | Actionable alert | A notification that stays open until someone acts or the cause goes away | `notifications`, severity `action_required` |
//!
//! Severities are `action_required`, `error`, `success` and `info`.
//!
//! **Classification.** [`classify`] matches on the event kind and its payload,
//! because one kind covers several cases:
//!
//! | Source | Notification | Subject |
//! | --- | --- | --- |
//! | `STATE` to `AWAITING_REVIEW` | Action required | `ticket:<id>:attention` |
//! | `INTERVENTION_OPENED` (approval, input, question, unblock) | Action required; its text wins over the block that follows while the intervention is open | `ticket:<id>:attention` |
//! | `STATE` to `BLOCKED` | Action required, with `Ticket::reason` as the description | `ticket:<id>:attention` |
//! | `ERROR` with `retry_in_secs: null` (retries used up) | Error, merged into the `BLOCKED` alert that follows | `ticket:<id>:attention` |
//! | `WAITING_FOR_SIGN_IN`, `AGENT_SIGNED_OUT` | Action required | `ticket:<id>:sign_in` |
//! | `RUN_FINISHED` with status `succeeded`; `STATE` to `DONE` | Success: one notification when a workflow ticket records both | `ticket:<id>:finished` |
//! | `RUN_FINISHED` with status `failed` | Error, merged into the `BLOCKED` alert that follows | `ticket:<id>:attention` |
//! | Cron log finished with a non-zero exit code | Error | `cron:<job>:failed` |
//! | `ERROR` that will be retried, `RUN_FINISHED` cancelled, `CANCELLED`, agent output, tool calls, steps, guard results, configuration changes | None | |
//!
//! **Lifecycle.** A notification is created unread, read by the user, and
//! resolved by the daemon. Reading does not resolve: an approval that was read
//! still waits. At most one unresolved notification exists per subject (a
//! partial unique index): a repeat updates it, counts it and takes the more
//! important severity, and the more specific source supplies the text. A repeat
//! that changes nothing the user sees leaves a read notification read. When a
//! ticket is saved with no open intervention, its open alert is worded from the
//! ticket as it is: a rejected approval leaves the ticket blocked with the
//! rejection as its reason, saved without an event. An alert resolves by itself
//! when its cause is gone, read or not:
//!
//! - `attention`, when the ticket waits for no review, is not blocked and has no
//!   open intervention (checked on every ticket save, on an
//!   `INTERVENTION_ANSWERED` event, when a run ends, and when `settle_kinds`
//!   cancels a duplicate ticket);
//! - `sign_in`, when the agent works again (`AGENT_PROMPT`, `RUN_STARTED`) or the
//!   ticket is finished;
//! - `cron:<job>:failed`, when the job runs well again or is deleted.
//!
//! Success notifications (`finished`) are not alerts: nothing resolves them, a
//! later success merges into them, and retention removes them.
//!
//! **Persistence.** The `notifications` table points at its source (`event:<id>`
//! or `cron_log:<id>`) and at the ticket, run, step or cron job, and does not
//! copy the payload. A notification is written in the transaction of the event
//! (`record_event` in `src/db.rs`, which `Store::event`, `Store::run_event` and
//! `Store::save_with` all use) or of the cron log's end, so it does not depend on
//! any page being open. `notification_sources` keeps each source applied, so the
//! same source is never applied twice, after a restart too. Migrations add their
//! events without notifications; the migration that adds the table gives each
//! ticket that waits for a review, is blocked or has an open intervention its
//! alert, and makes nothing of older history.
//!
//! **Scope.** Read state belongs to the daemon, not to a person: Amaru has one
//! API token and no user accounts (`src/web/token.rs`), so everyone who uses the
//! page shares it.
//!
//! **Retention.** Each scheduler round deletes the notifications last changed
//! more than 30 days ago (`notify::RETENTION_DAYS`) that are resolved, or need no
//! action (success and error ones, read or not). An unresolved alert is never
//! deleted, read or not, and deleting a notification never touches `events`.
//!
//! **API.** `GET /api/notifications?filter=all|unread|unresolved&before=&limit=`
//! lists them newest first (by id) with `next_before` for the next page, the
//! unread count and `as_of`, the time of the list. `POST
//! /api/notifications/{id}/read` marks one read, and `POST
//! /api/notifications/read` with `{"up_to": <id>, "as_of": <time>}` marks read
//! those up to the newest the page showed, so one that arrived since stays
//! unread; with `as_of`, an older one that a repeat changed since stays unread
//! too. Writes use the token and the action header like every other change.
//!
//! **Live delivery.** Every write to the `notifications` table is told to the
//! open pages as `{"kind":"notifications"}` on `GET /api/live` once its
//! transaction has ended (`src/db/notices.rs`), with no text, like the other
//! notices. Classification and storage do not depend on it: with no page
//! open, notifications are still created.

use crate::{
    db::Store,
    ticket::{State, Ticket},
};
use anyhow::Result;
use serde::Serialize;
use serde_json::Value;

/// How long a notification that was read or resolved, or needs no action,
/// is kept after its last change.
pub const RETENTION_DAYS: i64 = 30;

/// Delete the notifications older than [`RETENTION_DAYS`] that may go: never
/// an unresolved alert, and never an event. Returns how many went.
pub fn prune(store: &Store) -> Result<usize> {
    let cutoff = chrono::Utc::now() - chrono::Duration::days(RETENTION_DAYS);
    let gone = store.prune_notifications(&cutoff.to_rfc3339())?;
    if gone > 0 {
        crate::scheduler::log(&format!("pruned {gone} old notifications"));
    }
    Ok(gone)
}

/// How much a notification matters, most first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Stays open until someone acts or its cause goes away.
    ActionRequired,
    Error,
    Success,
    Info,
}

impl Severity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ActionRequired => "action_required",
            Self::Error => "error",
            Self::Success => "success",
            Self::Info => "info",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::ActionRequired, Self::Error, Self::Success, Self::Info]
            .into_iter()
            .find(|s| s.as_str() == text)
    }
}

/// A notification to create, or to merge into the unresolved one with the
/// same subject.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    /// At most one unresolved notification exists per subject, such as
    /// `ticket:12:attention`.
    pub subject: String,
    /// The kind of the event that supplied the text, or `CRON_FAILED`.
    pub kind: String,
    pub severity: Severity,
    pub title: String,
    pub description: String,
}

/// What one event means for the notifications.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Effect {
    pub draft: Option<Draft>,
    /// Subjects whose unresolved notification this event settles.
    pub resolves: Vec<String>,
}

impl Effect {
    const fn none() -> Self {
        Self {
            draft: None,
            resolves: Vec::new(),
        }
    }
}

/// The subject of everything that waits for a person on a ticket: a review,
/// a block, an intervention, or retries used up.
pub fn attention(ticket: i64) -> String {
    format!("ticket:{ticket}:attention")
}

/// The subject of a ticket that waits for its agent to be signed in.
pub fn sign_in(ticket: i64) -> String {
    format!("ticket:{ticket}:sign_in")
}

/// The subject of a ticket's finished run, or of its being done.
pub fn finished(ticket: i64) -> String {
    format!("ticket:{ticket}:finished")
}

/// The subject of a cron job whose last run failed.
pub fn cron_failed(job: i64) -> String {
    format!("cron:{job}:failed")
}

/// Whether the text of a notification of `kind` wins over the text of one of
/// `other` with the same subject. The more specific source supplies the text:
/// an intervention says more than the block that follows it, and a block
/// says more than the error that caused it.
pub fn outranks(kind: &str, other: &str) -> bool {
    rank(kind) >= rank(other)
}

fn rank(kind: &str) -> u8 {
    match kind {
        "ERROR" | "RUN_FINISHED" => 0,
        "INTERVENTION_OPENED" | "AGENT_SIGNED_OUT" => 2,
        "STATE_DONE" => 3,
        _ => 1,
    }
}

/// The event kinds [`classify`] may give an effect for: the others need no
/// ticket read.
pub fn concerns(kind: &str) -> bool {
    matches!(
        kind,
        "STATE"
            | "INTERVENTION_OPENED"
            | "WAITING_FOR_SIGN_IN"
            | "AGENT_SIGNED_OUT"
            | "AGENT_PROMPT"
            | "RUN_STARTED"
            | "RUN_FINISHED"
            | "ERROR"
    )
}

impl Draft {
    fn new(subject: String, kind: &str, severity: Severity, title: String, text: &str) -> Self {
        Self {
            subject,
            kind: kind.to_owned(),
            severity,
            title,
            description: text.trim().to_owned(),
        }
    }
}

impl Effect {
    const fn tell(draft: Draft, resolves: Vec<String>) -> Self {
        Self {
            draft: Some(draft),
            resolves,
        }
    }
}

/// What an event of `kind` with `payload` means for the notifications of
/// `ticket`, as the ticket is once the event is recorded.
pub fn classify(kind: &str, payload: &Value, ticket: &Ticket) -> Effect {
    match kind {
        "STATE" => state(payload, ticket),
        "INTERVENTION_OPENED" => intervention(payload, ticket),
        "WAITING_FOR_SIGN_IN" | "AGENT_SIGNED_OUT" => signed_out(kind, payload, ticket),
        // The agent works again: it is signed in.
        "AGENT_PROMPT" | "RUN_STARTED" => Effect {
            draft: None,
            resolves: vec![sign_in(ticket.id)],
        },
        "RUN_FINISHED" => run_finished(payload, ticket),
        // Retries used up: the block that follows says more.
        "ERROR" if payload.get("retry_in_secs").is_some_and(Value::is_null) => {
            let title = format!("{} failed", ticket.reference());
            let text = payload["error"].as_str().unwrap_or_default();
            let draft = Draft::new(attention(ticket.id), kind, Severity::Error, title, text);
            Effect::tell(draft, Vec::new())
        }
        _ => Effect::none(),
    }
}

/// A `STATE` event: the state it names, or the ticket's when it names none.
fn state(payload: &Value, ticket: &Ticket) -> Effect {
    let to = payload
        .get("to")
        .and_then(|s| serde_json::from_value::<State>(s.clone()).ok())
        .unwrap_or(ticket.state);
    let name = ticket.reference();
    let (title, text) = match to {
        State::AwaitingReview => (format!("{name} waits for a review"), &ticket.title),
        State::Blocked => (
            format!("{name} is blocked"),
            ticket.reason.as_ref().unwrap_or(&ticket.title),
        ),
        State::Done => return done(ticket),
        _ => return Effect::none(),
    };
    let subject = attention(ticket.id);
    let draft = Draft::new(subject, "STATE", Severity::ActionRequired, title, text);
    Effect::tell(draft, Vec::new())
}

/// The ticket is done: its pull request merged, or its work ended without
/// one.
fn done(ticket: &Ticket) -> Effect {
    let title = format!("{} is done", ticket.reference());
    let subject = finished(ticket.id);
    let draft = Draft::new(
        subject,
        "STATE_DONE",
        Severity::Success,
        title,
        &ticket.title,
    );
    Effect::tell(draft, Vec::new())
}

fn intervention(payload: &Value, ticket: &Ticket) -> Effect {
    let what = match payload["kind"].as_str() {
        Some("approval") => "waits for an approval",
        Some("input") => "waits for input",
        Some("question") => "has a question",
        _ => "waits to be unblocked",
    };
    let text = match payload["node"].as_str() {
        Some(step) if !step.is_empty() => format!("{} (step {step})", ticket.title),
        _ => ticket.title.clone(),
    };
    let title = format!("{} {what}", ticket.reference());
    let subject = attention(ticket.id);
    let draft = Draft::new(
        subject,
        "INTERVENTION_OPENED",
        Severity::ActionRequired,
        title,
        &text,
    );
    Effect::tell(draft, Vec::new())
}

fn signed_out(kind: &str, payload: &Value, ticket: &Ticket) -> Effect {
    let name = ticket.reference();
    let text = payload["detail"]
        .as_str()
        .or_else(|| payload["error"].as_str())
        .unwrap_or_default();
    let title = match payload["agent"].as_str() {
        Some(agent) => format!("{name} waits for {agent} to be signed in"),
        None => format!("{name} waits for its agent to be signed in"),
    };
    let draft = Draft::new(
        sign_in(ticket.id),
        kind,
        Severity::ActionRequired,
        title,
        text,
    );
    Effect::tell(draft, Vec::new())
}

/// A finished workflow run. One a person cancelled tells nothing.
fn run_finished(payload: &Value, ticket: &Ticket) -> Effect {
    let (id, name) = (ticket.id, ticket.reference());
    let why = payload["why"].as_str().filter(|w| !w.is_empty());
    let (subject, severity, title, text) = match payload["status"].as_str() {
        Some("succeeded") => (
            finished(id),
            Severity::Success,
            format!("{name}: the workflow run finished"),
            ticket.title.as_str(),
        ),
        // The ticket blocks next: one alert for one cause, which the block's
        // reason words and its unblocking resolves.
        Some("failed") => (
            attention(id),
            Severity::Error,
            format!("{name}: the workflow run failed"),
            why.unwrap_or(&ticket.title),
        ),
        _ => return Effect::none(),
    };
    let draft = Draft::new(subject, "RUN_FINISHED", severity, title, text);
    Effect::tell(draft, Vec::new())
}

/// What a finished run of the cron job `job`, named `name`, means.
pub fn cron(job: i64, name: &str, exit_code: i32, stderr: &str) -> Effect {
    if exit_code == 0 {
        return Effect {
            draft: None,
            resolves: vec![cron_failed(job)],
        };
    }
    let last = stderr.lines().rev().find(|l| !l.trim().is_empty());
    let text = last.map_or_else(
        || format!("It exited with code {exit_code}."),
        |l| format!("It exited with code {exit_code}: {}", l.trim()),
    );
    let title = format!("Cron job {name} failed");
    let draft = Draft::new(
        cron_failed(job),
        "CRON_FAILED",
        Severity::Error,
        title,
        &text,
    );
    Effect::tell(draft, Vec::new())
}

/// The alert a ticket that waits for a person already has, for the first
/// start with notifications: the list is right from the beginning.
pub fn standing(ticket: &Ticket) -> Option<Draft> {
    match ticket.state {
        State::AwaitingReview | State::Blocked => classify("STATE", &Value::Null, ticket).draft,
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ticket::{Kind, Origin};
    use serde_json::json;

    fn ticket(state: State) -> Ticket {
        let mut t = Ticket::new(7, "o/r".into(), 12, "Fix the thing".into(), Origin::Manual);
        t.state = state;
        t
    }

    /// An event, the ticket's state once it is recorded, and the subject's
    /// last part and severity of what it gives.
    type Row = (
        &'static str,
        &'static str,
        State,
        Option<(&'static str, Severity)>,
    );

    const ATTENTION: Option<(&str, Severity)> = Some(("attention", Severity::ActionRequired));

    /// Every row of the table in the module documentation, and a kind it does
    /// not name.
    const ROWS: &[Row] = &[
        (
            "STATE",
            r#"{"to": "AWAITING_REVIEW"}"#,
            State::AwaitingReview,
            ATTENTION,
        ),
        (
            "INTERVENTION_OPENED",
            r#"{"kind": "approval", "node": "ok"}"#,
            State::Implementing,
            ATTENTION,
        ),
        (
            "INTERVENTION_OPENED",
            r#"{"kind": "input"}"#,
            State::Blocked,
            ATTENTION,
        ),
        (
            "INTERVENTION_OPENED",
            r#"{"kind": "question"}"#,
            State::Blocked,
            ATTENTION,
        ),
        (
            "INTERVENTION_OPENED",
            r#"{"kind": "unblock"}"#,
            State::Blocked,
            ATTENTION,
        ),
        (
            "STATE",
            r#"{"from": "IMPLEMENTING", "to": "BLOCKED"}"#,
            State::Blocked,
            ATTENTION,
        ),
        (
            "WAITING_FOR_SIGN_IN",
            r#"{"error": "x"}"#,
            State::Implementing,
            Some(("sign_in", Severity::ActionRequired)),
        ),
        (
            "AGENT_SIGNED_OUT",
            r#"{"agent": "claude"}"#,
            State::Implementing,
            Some(("sign_in", Severity::ActionRequired)),
        ),
        (
            "RUN_FINISHED",
            r#"{"status": "succeeded"}"#,
            State::AwaitingReview,
            Some(("finished", Severity::Success)),
        ),
        (
            "STATE",
            r#"{"to": "DONE"}"#,
            State::Done,
            Some(("finished", Severity::Success)),
        ),
        (
            "RUN_FINISHED",
            r#"{"status": "failed", "why": "boom"}"#,
            State::Blocked,
            Some(("attention", Severity::Error)),
        ),
        (
            "ERROR",
            r#"{"error": "x", "retry_in_secs": null}"#,
            State::Implementing,
            Some(("attention", Severity::Error)),
        ),
        (
            "ERROR",
            r#"{"error": "x", "retry_in_secs": 30}"#,
            State::Implementing,
            None,
        ),
        (
            "RUN_FINISHED",
            r#"{"status": "cancelled"}"#,
            State::Cancelled,
            None,
        ),
        ("CANCELLED", r#"{"by": "me"}"#, State::Cancelled, None),
        (
            "STATE",
            r#"{"to": "IMPLEMENTING"}"#,
            State::Implementing,
            None,
        ),
        ("STEP_STARTED", "{}", State::Implementing, None),
        ("STEP_FINISHED", "{}", State::Implementing, None),
        ("AGENT_TEXT", r#"{"text": "hi"}"#, State::Implementing, None),
        (
            "AGENT_TOOL",
            r#"{"tool": "Bash"}"#,
            State::Implementing,
            None,
        ),
        (
            "AGENT_PROMPT",
            r#"{"prompt": "go"}"#,
            State::Implementing,
            None,
        ),
        ("ERROR", r#"{"error": "x"}"#, State::Implementing, None),
        ("GUARD_PASSED", "{}", State::Implementing, None),
        ("CONFIG_CHANGED", "{}", State::Implementing, None),
        (
            "SOMETHING_NEW",
            r#"{"status": "failed"}"#,
            State::Blocked,
            None,
        ),
    ];

    #[test]
    fn classifies_every_row_of_the_table() {
        for &(kind, payload, state, want) in ROWS {
            let payload: Value = serde_json::from_str(payload).unwrap();
            let got = classify(kind, &payload, &ticket(state))
                .draft
                .map(|d| (d.subject, d.severity));
            let want = want.map(|(end, severity)| (format!("ticket:7:{end}"), severity));
            assert_eq!(got, want, "{kind} {payload}");
        }
    }

    #[test]
    fn a_failed_cron_run_is_an_error_and_a_good_one_settles_it() {
        let bad = cron(3, "nightly", 2, "first\nlast line\n\n");
        let draft = bad.draft.unwrap();
        assert_eq!(draft.subject, "cron:3:failed");
        assert_eq!(draft.severity, Severity::Error);
        assert!(draft.description.contains("last line"));
        assert_eq!(cron(3, "nightly", 0, "").resolves, ["cron:3:failed"]);
    }

    #[test]
    fn a_block_says_its_reason_and_names_the_ticket_by_its_subject() {
        let mut t = ticket(State::Blocked);
        t.kind = Kind::Jira;
        t.key = Some("PROJ-12".into());
        t.reason = Some("the checks keep failing".into());
        let d = classify("STATE", &json!({"to": "BLOCKED"}), &t)
            .draft
            .unwrap();
        assert_eq!(d.title, "PROJ-12 is blocked");
        assert_eq!(d.description, "the checks keep failing");
    }

    #[test]
    fn a_state_event_without_its_target_reads_the_ticket() {
        let effect = classify("STATE", &json!({}), &ticket(State::AwaitingReview));
        assert_eq!(effect.draft.unwrap().subject, attention(7));
    }

    #[test]
    fn the_more_specific_source_supplies_the_text() {
        assert!(outranks("INTERVENTION_OPENED", "STATE"));
        assert!(!outranks("STATE", "INTERVENTION_OPENED"));
        assert!(outranks("STATE", "ERROR"));
        assert!(outranks("STATE_DONE", "RUN_FINISHED"));
        assert!(outranks("STATE", "RUN_FINISHED"));
    }

    #[test]
    fn the_agent_working_again_settles_the_sign_in() {
        let t = ticket(State::Implementing);
        assert_eq!(
            classify("AGENT_PROMPT", &json!({}), &t).resolves,
            [sign_in(7)]
        );
    }

    #[test]
    fn only_tickets_that_wait_for_a_person_stand_at_the_first_start() {
        assert!(standing(&ticket(State::AwaitingReview)).is_some());
        assert!(standing(&ticket(State::Blocked)).is_some());
        assert!(standing(&ticket(State::Implementing)).is_none());
        assert!(standing(&ticket(State::Done)).is_none());
    }

    #[test]
    fn every_classified_kind_is_concerned() {
        for kind in ["STATE", "ERROR", "RUN_FINISHED", "INTERVENTION_OPENED"] {
            assert!(concerns(kind));
        }
        assert!(!concerns("AGENT_TEXT"));
    }
}
