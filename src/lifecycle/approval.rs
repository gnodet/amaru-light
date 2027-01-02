//! What the reviewers of a pull request decided, and the notes they left in
//! their approvals.
//!
//! A reviewer who approves asks for nothing: the text and the line comments of
//! an approval start no review round. They are kept as possible follow-ups, and
//! a person says what becomes of each (`actions::fix_follow_up` and the others).
//! One that a person asks to fix is feedback for the agent from then on.
//!
//! A dismissed review is treated the same, whoever dismissed it: GitHub does not
//! tell what it said, and an approval that a push dismissed must not start the
//! round that its reviewer did not ask for.

use super::Services;
use crate::{
    db::{FollowUp, FollowUpStatus},
    forge::{Feedback, FeedbackKind, PullRequest, Submitted, Verdict},
    settings::ProjectSettings,
    ticket::{Decided, ReviewDecision, Ticket},
};
use anyhow::{Context, Result};
use serde_json::json;
use std::collections::BTreeMap;

/// The decision of `reviewers`, from the latest approval or request for changes
/// of each: `reviews` are the oldest first. A remark changes nothing, and once a
/// review is dismissed its author has decided nothing. `head` is the newest
/// commit.
pub(super) fn decided(reviewers: &[String], reviews: &[Submitted], head: &str) -> ReviewDecision {
    let mut latest: BTreeMap<String, &Submitted> = BTreeMap::new();
    for review in reviews {
        let author = review.author.to_lowercase();
        if !reviewers.iter().any(|r| r.eq_ignore_ascii_case(&author)) {
            continue;
        }
        if review.dismissed {
            latest.remove(&author);
        } else if review.verdict != Verdict::Comment {
            latest.insert(author, review);
        }
    }
    let verdict = if latest.is_empty() {
        Decided::Waiting
    } else if latest.values().all(|r| r.verdict == Verdict::Approve) {
        Decided::Approved
    } else {
        Decided::ChangesRequested
    };
    ReviewDecision {
        verdict,
        outdated: verdict == Decided::Approved && latest.values().all(|r| r.commit != head),
    }
}

/// Keep what the reviewers decided on the ticket, with an event when it changed.
pub(super) fn note_decision(
    svc: &Services,
    ticket: &mut Ticket,
    decision: ReviewDecision,
) -> Result<()> {
    let before = ticket.decision.unwrap_or_default();
    if before == decision {
        return Ok(());
    }
    let payload = json!({ "from": before.verdict, "to": decision.verdict,
        "outdated": decision.outdated });
    ticket.decision = Some(decision);
    svc.store
        .save_with_event(ticket, None, "REVIEW_DECISION", &payload)
}

/// Read again what the reviewers of a blocked ticket's pull request decided: no
/// poll handles its feedback, and a person who decides whether to unblock or merge
/// has to see an approval. Only a note is lost when it fails. Two calls to GitHub
/// for each poll of a blocked ticket with an open pull request, which cost no rate
/// limit while nothing changed.
pub async fn refresh_decision(svc: &Services, ticket: &mut Ticket) {
    crate::scheduler::log_err(
        Box::pin(read_decision(svc, ticket)).await,
        &format!("{}: cannot read its reviews", ticket.reference()),
    );
}

async fn read_decision(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    let project = svc.settings.project(&ticket.repo);
    let own = ticket.pr().filter(|_| ticket.review_decision().is_some());
    let (Some(project), Some(own)) = (project, own) else {
        return Ok(());
    };
    let pr = svc.forge.pr(&own.repo, own.number).await?;
    if !pr.open {
        return Ok(());
    }
    let reviews = svc.forge.submitted_reviews(&own.repo, own.number).await?;
    let decision = decided(&project.review.reviewers, &reviews, &pr.head_sha);
    note_decision(svc, ticket, decision)
}

/// Keep the notes of approvals as possible follow-ups of the ticket, which works
/// on the pull request `pr`.
pub(super) fn keep_notes(
    svc: &Services,
    ticket: &Ticket,
    pr: u64,
    notes: &[Feedback],
) -> Result<()> {
    if notes.is_empty() {
        return Ok(());
    }
    let new = svc.store.together(|| {
        let new = svc.store.add_follow_ups(ticket.id, pr, notes)?;
        if !new.is_empty() {
            let payload = json!({ "feedback": new });
            svc.store.event(ticket.id, "FOLLOW_UPS_KEPT", &payload)?;
        }
        Ok(new)
    })?;
    if !new.is_empty() {
        crate::scheduler::log(&format!(
            "{}: kept notes that ask for no change as possible follow-ups: {}",
            ticket.reference(),
            new.join(", ")
        ));
    }
    Ok(())
}

/// The follow-ups of a ticket, for a review round.
#[derive(Default)]
pub(super) struct Known {
    /// What a person asked to fix, and no round handled yet.
    pub(super) asked: Vec<Feedback>,
    /// The others, with what became of each.
    pub(super) others: Vec<(Feedback, FollowUpStatus)>,
}

/// Take what is a follow-up of the ticket already out of `all`. A follow-up
/// stays one when its approval is dismissed, as branch protection does at each
/// push: it reads as a remark then.
pub(super) fn take_known(
    ticket: &Ticket,
    follow_ups: Vec<FollowUp>,
    all: &mut Vec<Feedback>,
) -> Known {
    let mut known = Known::default();
    for FollowUp {
        feedback, status, ..
    } in follow_ups
    {
        let at = all.iter().position(|f| f.id == feedback.id);
        // As it reads now, unless it was deleted meanwhile.
        let now = at.map(|i| all.remove(i));
        // Where it was posted, as kept, when it came from another pull request.
        let on_pr = now.as_ref().and_then(|n| n.on_pr).or(feedback.on_pr);
        let note = Feedback {
            review: feedback.review,
            on_pr,
            ..now.unwrap_or(feedback)
        };
        if status == FollowUpStatus::Fix && !ticket.handled_feedback.contains(&note.id) {
            known.asked.push(note);
        } else {
            known.others.push((note, status));
        }
    }
    known
}

/// The notes that `feedback` may refer to, as "please fix this one here" does:
/// those nobody decided about, and whatever became of it the one whose thread a
/// comment replies in. None when no reviewer wrote any of the feedback.
pub(super) fn referred_to(
    feedback: &[Feedback],
    others: Vec<(Feedback, FollowUpStatus)>,
) -> Vec<Feedback> {
    let by_reviewer = |f: &Feedback| {
        !f.asks_nothing() && !matches!(f.kind, FeedbackKind::FailedCheck | FeedbackKind::Conflict)
    };
    if !feedback.iter().any(by_reviewer) {
        return Vec::new();
    }
    others
        .into_iter()
        .filter(|(note, status)| {
            *status == FollowUpStatus::Open || !answers(feedback, note).is_empty()
        })
        .map(|(note, _)| note)
        .collect()
}

/// The ids of the `feedback` that replies in the thread of `note`.
fn answers<'a>(feedback: &'a [Feedback], note: &Feedback) -> Vec<&'a str> {
    let same = |f: &&Feedback| note.thread_root.is_some() && f.thread_root == note.thread_root;
    let replies = feedback.iter().filter(same);
    replies.map(|f| f.id.as_str()).collect()
}

/// What the agent reads about `notes` below the `feedback` of a round: they are
/// no items of it, so they carry no id to answer. Empty when there are none.
pub(super) fn describe_notes(feedback: &[Feedback], notes: &[Feedback]) -> String {
    if notes.is_empty() {
        return String::new();
    }
    let mut text = String::from(
        "\n\nReviewers also left the notes below, in reviews that ask for no change. They are only \
         here to explain the feedback above: act on a note only when an item above asks for it, \
         and add no entry to \"replies\" for a note.\n",
    );
    for note in notes {
        let place = note
            .place()
            .map_or_else(String::new, |p| format!(" on {p}"));
        let replies = answers(feedback, note);
        let thread = if replies.is_empty() {
            String::new()
        } else {
            format!("; `{}` replies to this thread", replies.join("`, `"))
        };
        let body = note.body.replace('\n', "\n  ");
        text.push_str(&format!(
            "\n- {:?} by {}{place}{thread}:\n  {body}",
            note.kind, note.author
        ));
    }
    text
}

/// Keep the notes of the approvals of a pull request that just merged: a
/// reviewer often approves and merges before the next poll reads the review.
/// The ticket ends whatever happens here. At most five calls to GitHub, once.
pub async fn keep_last_notes(svc: &Services, ticket: &Ticket, pr: &PullRequest) {
    let Some(project) = svc.settings.project(&ticket.repo) else {
        return;
    };
    if !ticket.goal().writes_code() {
        return;
    }
    crate::scheduler::log_err(
        Box::pin(last_notes(svc, project, ticket, pr)).await,
        &format!("{}: cannot read its last reviews", ticket.reference()),
    );
}

async fn last_notes(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    pr: &PullRequest,
) -> Result<()> {
    let own = ticket.pr().context("ticket has no pull request")?;
    let pending = super::review::pending(svc, project, ticket, (&own, pr)).await?;
    keep_notes(svc, ticket, pr.number, &pending.notes)
}

#[cfg(test)]
mod tests;
