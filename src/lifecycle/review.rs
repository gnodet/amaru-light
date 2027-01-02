//! Watching the pull request and acting on the feedback it receives.

use super::{Job, Phase, ReviewEnd, Services, StepEnd, approval, blocked, turn::Session};
use crate::{
    contract::Report,
    db::{FollowUpStatus, Note},
    forge::{
        Feedback, FeedbackKind, PullRequest, Received, ReviewState, Submitted, Target, Verdict,
    },
    settings::{GuardInput, ProjectSettings},
    ticket::{Goal, Kind, Owed, PrRef, ReviewDecision, ReviewRound, ReviewWait, State, Ticket},
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde_json::json;
use std::collections::BTreeSet;

/// For the agent of a project with co-authors: they are named in its commits
/// after the turn (`name_co_authors`), and a new message is a new id.
const NEW_IDS: &str = "\nAmaru adds co-author lines to your new commits after this turn, which changes their ids: give no commit id in a reply.\n";

/// The decisions of a round, for its note: only those it adds.
fn round_decisions(assumptions: &[String]) -> String {
    if assumptions.is_empty() {
        return String::new();
    }
    let items: Vec<String> = assumptions
        .iter()
        .map(|a| format!("- {}", a.trim()))
        .collect();
    format!("\n\n## Decisions made in this round\n{}", items.join("\n"))
}

/// The decisions in `reported` that `known` does not list yet: an agent tends
/// to report the earlier ones again.
fn new_decisions(known: &[String], reported: &[String]) -> Vec<String> {
    let mut new: Vec<String> = Vec::new();
    for a in reported {
        if !known.contains(a) && !new.contains(a) {
            new.push(a.clone());
        }
    }
    new
}

/// What a pull request's open feedback asks of the daemon.
#[derive(Default)]
pub(super) struct Pending {
    /// What the agent should act on.
    actionable: Vec<Feedback>,
    /// What reviewers wrote in a review that asks for nothing, as an approval:
    /// nobody asks the agent to act on it.
    pub(super) notes: Vec<Feedback>,
    /// The notes that are follow-ups of the ticket already, which nobody asks the
    /// agent to fix, with what became of each.
    follow_ups: Vec<(Feedback, FollowUpStatus)>,
    /// Reviews and line comments left out only because their author is not
    /// in `review.reviewers`. PR comments are not in it: on a public
    /// repository, passers-by would flood the ticket's events.
    ignored: Vec<Feedback>,
    /// Notices of review bots, with what each says: there is nothing in them
    /// to act on.
    notices: Vec<(Feedback, &'static str)>,
    /// What the reviewers decided.
    decision: ReviewDecision,
    /// How many reviews of reviewers approve or ask for changes, and are not
    /// dismissed: one more ends a wait for them to finish commenting.
    verdicts: usize,
}

/// Sort the feedback into what the agent should act on, from an allowed
/// reviewer or a failing check, the notes in approvals, what is ignored for its
/// author, and the notices of review bots. What was handled before, and what
/// `bot` wrote, is in none. With `review.resolve_threads` on, a line comment the agent
/// skipped is offered again (it is in `unanswered_feedback`, not
/// `handled_feedback`) only while its thread is open; once a person resolves
/// the thread it is dropped. A comment skipped in a thread that was already
/// resolved is not kept in `unanswered_feedback` at all: `answer_round`
/// records and handles it at once, so it never reaches this filter.
fn sort(
    project: &ProjectSettings,
    bot: Option<&str>,
    ticket: &Ticket,
    all: Vec<Feedback>,
) -> Pending {
    let review = &project.review;
    let (listed, others): (Vec<_>, Vec<_>) = all
        .into_iter()
        .filter(|f| !ticket.handled_feedback.contains(&f.id))
        // A comment the agent skipped is offered again only while its thread is
        // open: a person resolving it means it needs nothing more.
        .filter(|f| !(f.thread_resolved && ticket.unanswered_feedback.contains(&f.id)))
        .filter(|f| bot.is_none_or(|b| !f.author.eq_ignore_ascii_case(b)))
        .filter(|f| match f.kind {
            FeedbackKind::FailedCheck => review.fix_ci,
            _ => review.respond,
        })
        .partition(|f| match f.kind {
            FeedbackKind::FailedCheck | FeedbackKind::Conflict => true,
            _ => by_reviewer(project, f),
        });
    let ignored = others
        .into_iter()
        .filter(|f| matches!(f.kind, FeedbackKind::Review | FeedbackKind::LineComment))
        // A deleted account has no login to name, or to add to the reviewers.
        .filter(|f| !f.thread_resolved && !f.author.is_empty());
    let mut pending = Pending {
        ignored: ignored.collect(),
        ..Pending::default()
    };
    pending.take(listed);
    pending
}

/// Whether one of the project's reviewers wrote `item`, and not a check or
/// Amaru itself.
pub(super) fn by_reviewer(project: &ProjectSettings, item: &Feedback) -> bool {
    !matches!(
        item.kind,
        FeedbackKind::FailedCheck | FeedbackKind::Conflict
    ) && project
        .review
        .reviewers
        .iter()
        .any(|r| r.eq_ignore_ascii_case(&item.author))
}

impl Pending {
    /// Add the feedback of reviewers and checks, the notices and the notes in
    /// approvals apart.
    fn take(&mut self, listed: Vec<Feedback>) {
        for item in listed {
            match super::notice::of(&item) {
                Some(says) => self.notices.push((item, says)),
                None if item.asks_nothing() => self.notes.push(item),
                None => self.actionable.push(item),
            }
        }
    }
}

/// Mark the notices of review bots as handled, each with a `NOTICE_SKIPPED`
/// event that says what it is, instead of giving the agent a turn on them.
fn skip_notices(
    svc: &Services,
    ticket: &mut Ticket,
    notices: Vec<(Feedback, &'static str)>,
) -> Result<()> {
    for (item, says) in notices {
        crate::scheduler::log(&format!(
            "{}: skipped {} of {}: {says}",
            ticket.reference(),
            item.id,
            item.author
        ));
        let payload = json!({ "author": item.author, "feedback": item.id, "says": says });
        ticket.handled_feedback.push(item.id);
        svc.store
            .save_with_event(ticket, None, "NOTICE_SKIPPED", &payload)?;
    }
    Ok(())
}

/// Say once, on the ticket and in the daemon's log, that a review or a line
/// comment is ignored because its author is not in `review.reviewers`: the
/// ticket would otherwise wait for review with nothing to explain why. The
/// events tell what was said before.
fn report_ignored(svc: &Services, ticket: &Ticket, ignored: &[Feedback]) -> Result<()> {
    if ignored.is_empty() {
        return Ok(());
    }
    let events = svc.store.events_of_kind(ticket.id, "FEEDBACK_IGNORED")?;
    let said = |id: &str| {
        let mut ids = events
            .iter()
            .filter_map(|e| e.payload["feedback"].as_array());
        ids.any(|ids| ids.iter().any(|i| i == id))
    };
    let new: Vec<&Feedback> = ignored.iter().filter(|f| !said(&f.id)).collect();
    if new.is_empty() {
        return Ok(());
    }
    let ids: Vec<&str> = new.iter().map(|f| f.id.as_str()).collect();
    let authors: BTreeSet<&str> = new.iter().map(|f| f.author.as_str()).collect();
    let payload = json!({ "authors": authors, "feedback": ids });
    svc.store.event(ticket.id, "FEEDBACK_IGNORED", &payload)?;
    crate::scheduler::log(&format!(
        "{}: ignored feedback from {}: not in review.reviewers",
        ticket.reference(),
        authors.into_iter().collect::<Vec<_>>().join(", ")
    ));
    Ok(())
}

fn describe(feedback: &[Feedback], unanswered: &[String]) -> String {
    feedback
        .iter()
        .map(|f| {
            let place = f.place().map_or_else(String::new, |p| format!(" on {p}"));
            let asked = if f.asks_nothing() {
                " (the review asks for no change, but a person asked to fix this in this pull request)"
            } else {
                ""
            };
            let again = if unanswered.contains(&f.id) {
                // "an earlier round", not "the last round": when a person
                // resolves a skipped comment's thread and later reopens it, the
                // skip may be several rounds back, so this stays true.
                " (left unanswered in an earlier round)"
            } else {
                ""
            };
            format!(
                "- id `{}` ({:?} by {}{place}){asked}{again}:\n  {}",
                f.id,
                f.kind,
                f.author,
                f.body.replace('\n', "\n  ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A note for the agent about commits someone else pushed to the pull
/// request's branch that the daemon took in since the agent's last turn, so
/// the agent knows its work now builds on them. Empty when there are none.
/// Each line is `<short-sha> <subject>`, the subject already screened by the
/// prompt guard when the commit was taken in (a withheld subject shows only
/// its SHA, which the agent can look up in its worktree).
fn contributor_note(taken_in: &[String]) -> String {
    if taken_in.is_empty() {
        return String::new();
    }
    let list = taken_in
        .iter()
        .map(|line| format!("- {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Someone pushed {} commit(s) to the pull request's branch since your last turn; your \
         work now builds on them:\n\n{list}\n\n",
        taken_in.len()
    )
}

/// The distinct logins to re-request a review from, after a round was pushed
/// and answered. A login is kept when its item is review feedback (a review or
/// a line comment, not a conversation comment, a failing check or a conflict),
/// the agent replied to it, and the author is not the bot, the pull request's
/// author or a bot account. Deduplicated case-insensitively, keeping the first
/// spelling, so GitHub gets each login once.
fn rerequest_logins(round: &ReviewRound, bot: Option<&str>, pr_author: &str) -> Vec<String> {
    let mut logins: Vec<String> = Vec::new();
    for item in &round.feedback {
        if !matches!(item.kind, FeedbackKind::Review | FeedbackKind::LineComment) {
            continue;
        }
        if !round.replies.iter().any(|r| r.thread_id == item.id) {
            continue;
        }
        if item.author.is_empty() || item.author_is_bot {
            continue;
        }
        if bot.is_some_and(|b| item.author.eq_ignore_ascii_case(b)) {
            continue;
        }
        if !pr_author.is_empty() && item.author.eq_ignore_ascii_case(pr_author) {
            continue;
        }
        if !logins.iter().any(|l| l.eq_ignore_ascii_case(&item.author)) {
            logins.push(item.author.clone());
        }
    }
    logins
}

/// The thread node ids a round resolves: the threads of the line comments the
/// agent answered. `post_replies` resolves each of these, so a sibling comment
/// skipped in the same thread is about to become resolved too, and must be
/// recorded now rather than offered again (it would be dropped on the next
/// poll).
fn resolving_threads(round: &ReviewRound) -> Vec<&str> {
    round
        .feedback
        .iter()
        .filter(|i| i.kind == FeedbackKind::LineComment)
        .filter(|i| round.replies.iter().any(|r| r.thread_id == i.id))
        .filter_map(|i| i.thread_node_id.as_deref())
        .collect()
}

/// The pull request conflicts with its base: feedback that asks for a rebase.
/// Its id names the head commit, so a branch that conflicts again after a
/// rebase is new feedback. Every push of a branch on a moving base can bring
/// one, so a round that only asks for a rebase does not count against
/// `review.max_rounds` (`Job::round_counts`): the rebase turns bound it
/// instead (`Job::require_rebase_left`).
///
/// GitHub returns `mergeable: null` while it recomputes mergeability, so
/// `poll_review` and `address_review` can read the same pull request
/// differently. Once a poll has recorded the conflict (its id is in
/// `addressing_feedback`), honour it through that window: a null read on the
/// same head commit does not undo the addressing round the poll started.
///
/// None for a pull request opened on the project's base by a ticket on an
/// integration branch (`PrTarget::Base`): the feedback would ask for a
/// rebase onto the integration branch, which does not help. Most often the
/// conflict is a parent's, for its own ticket to rebase. It can also be the
/// ticket's own, from a later commit or from the agent's merge of two
/// parents, when the base moved alone: nothing rebuilds the branch then
/// until a parent moves, so the conflict is logged.
fn conflict(ticket: &Ticket, project_base: &str, pr: &PullRequest) -> Option<Feedback> {
    if ticket.pr_on_base() && ticket.on_integration() {
        if pr.mergeable == Some(false) {
            crate::scheduler::log(&format!(
                "{}: PR #{} on {project_base} conflicts with it; its branch is rebuilt when a parent moves",
                ticket.reference(),
                pr.number
            ));
        }
        return None;
    }
    conflict_with_base(ticket, project_base, pr)
}

/// The rebase feedback of [`conflict`], for any ticket.
fn conflict_with_base(ticket: &Ticket, project_base: &str, pr: &PullRequest) -> Option<Feedback> {
    let id = format!("conflict-{}", pr.head_sha);
    let conflicts = pr.mergeable == Some(false)
        || (pr.mergeable.is_none() && ticket.addressing_feedback.contains(&id));
    if !conflicts {
        return None;
    }
    let base = ticket
        .base_ref(project_base)
        .unwrap_or_else(|| "the base branch".into());
    Some(Feedback {
        id,
        kind: FeedbackKind::Conflict,
        author: "amaru".into(),
        author_is_bot: false,
        body: format!(
            "The pull request has merge conflicts with `{base}`. Rebase the branch onto `{base}` and resolve them."
        ),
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
    })
}

/// The event a review round that counts against `max_rounds` is saved with.
const ROUND_COUNTED: &str = "REVIEW_ROUND_COUNTED";

/// Whether a round only asks for a rebase.
fn conflict_only(feedback: &[Feedback]) -> bool {
    !feedback.is_empty() && feedback.iter().all(|f| f.kind == FeedbackKind::Conflict)
}

/// The kind of feedback a round carried, as `REVIEW_ROUND_COUNTED` records
/// it: `review` for reviews and comments, `check` for failing checks,
/// `conflict` for a merge conflict.
const fn kind_name(kind: FeedbackKind) -> &'static str {
    match kind {
        FeedbackKind::Review | FeedbackKind::LineComment | FeedbackKind::Comment => "review",
        FeedbackKind::FailedCheck => "check",
        FeedbackKind::Conflict => "conflict",
    }
}

/// The kinds of feedback a round carried, each once, in a fixed order.
fn round_kinds(feedback: &[Feedback]) -> Vec<&'static str> {
    let names: BTreeSet<&str> = feedback.iter().map(|f| kind_name(f.kind)).collect();
    ["review", "check", "conflict"]
        .into_iter()
        .filter(|k| names.contains(k))
        .collect()
}

/// What the last `rounds` rounds were spent on, from the payloads of their
/// `REVIEW_ROUND_COUNTED` events, as the end of the block reason, which
/// says how many rounds: `: 2 with review comments, 1 with failing checks`. A round
/// carrying two kinds counts under each. Rounds counted before the events
/// were kept are said to be unrecorded. Empty without rounds.
fn spent_by_kind(rounds: u32, payloads: &[serde_json::Value]) -> String {
    if rounds == 0 {
        return String::new();
    }
    let wanted = usize::try_from(rounds).unwrap_or(usize::MAX);
    let recent = &payloads[payloads.len().saturating_sub(wanted)..];
    let mut parts = Vec::new();
    for (kind, label) in [
        ("review", "review comments"),
        ("check", "failing checks"),
        ("conflict", "merge conflicts"),
    ] {
        let n = rounds_with(recent, kind);
        if n > 0 {
            parts.push(format!("{n} with {label}"));
        }
    }
    let unrecorded = wanted.saturating_sub(recent.len());
    if unrecorded > 0 {
        parts.push(format!("{unrecorded} not recorded"));
    }
    if parts.is_empty() {
        return String::new();
    }
    format!(": {}", parts.join(", "))
}

/// How many of these `REVIEW_ROUND_COUNTED` payloads name `kind`.
fn rounds_with(payloads: &[serde_json::Value], kind: &str) -> usize {
    let names = |p: &&serde_json::Value| {
        p["kinds"]
            .as_array()
            .is_some_and(|k| k.iter().any(|k| k == kind))
    };
    payloads.iter().filter(names).count()
}

/// The actionable feedback on `pr`, the ticket's own pull request `own` as
/// the forge returned it, and on the pull request it supersedes.
pub(super) async fn pending(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    (own, pr): (&PrRef, &PullRequest),
) -> Result<Pending> {
    let Received {
        feedback: mut all,
        reviews,
    } = svc.forge.feedback(&own.repo, pr).await?;
    all.extend(conflict(ticket, &project.base_branch, pr));
    all.extend(carried_over(svc, ticket, pr).await?);
    let follow_ups = svc.store.follow_ups(ticket.id)?;
    let known = approval::take_known(ticket, follow_ups, &mut all);
    let bot = svc.settings.daemon.bot_login.as_deref();
    let mut pending = sort(project, bot, ticket, all);
    pending.actionable.extend(known.asked);
    pending.follow_ups = known.others;
    pending.decision = approval::decided(&project.review.reviewers, &reviews, &pr.head_sha);
    pending.verdicts = verdicts(project, &reviews);
    if bot.is_none() {
        // Without `bot_login`, the daemon's own replies are only known by the
        // account that opened the pull request.
        let own = |f: &Feedback| f.author.eq_ignore_ascii_case(&pr.author);
        pending.ignored.retain(|f| !own(f));
    }
    Ok(pending)
}

/// How many reviews of the project's reviewers approve or ask for changes, and
/// are not dismissed.
fn verdicts(project: &ProjectSettings, reviews: &[Submitted]) -> usize {
    let reviewers = &project.review.reviewers;
    reviews
        .iter()
        .filter(|r| !r.dismissed && r.verdict != Verdict::Comment)
        .filter(|r| reviewers.iter().any(|l| l.eq_ignore_ascii_case(&r.author)))
        .count()
}

/// The review a takeover's original pull request still waits on: what
/// people asked of it is asked of the new one. Only while the original is
/// open, and only reviews and comments: its checks and conflicts were about
/// a branch the takeover replaced. Costs five GitHub calls per poll (the
/// pull request, its reviews, line comments, comments and checks) until the
/// original closes.
async fn carried_over(svc: &Services, ticket: &Ticket, pr: &PullRequest) -> Result<Vec<Feedback>> {
    let Some(original) = ticket.superseded_pr().filter(|o| o.number != pr.number) else {
        return Ok(Vec::new());
    };
    let old = svc.forge.pr(&original.repo, original.number).await?;
    if !old.open {
        return Ok(Vec::new());
    }
    let received = svc.forge.feedback(&original.repo, &old).await?;
    let original = original.number;
    Ok(received
        .feedback
        .into_iter()
        .filter(|f| !matches!(f.kind, FeedbackKind::FailedCheck | FeedbackKind::Conflict))
        .map(|f| Feedback {
            on_pr: Some(original),
            ..f
        })
        .collect())
}

/// React to feedback the agent will act on as soon as a poll sees it, even
/// while its round waits for more (`review.quiet_period`), so the reviewer
/// knows it was read. Best-effort: a token that may not react must not stop the
/// ticket. Each review or comment gets one attempt, whatever the outcome.
async fn acknowledge(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &mut Ticket,
    feedback: &[Feedback],
) {
    let reaction = project.review.reaction;
    if reaction.github_name().is_none() {
        return;
    }
    for item in feedback {
        let automatic = matches!(
            item.kind,
            FeedbackKind::FailedCheck | FeedbackKind::Conflict
        );
        if automatic || ticket.reacted_feedback.contains(&item.id) {
            continue;
        }
        ticket.reacted_feedback.push(item.id.clone());
        if let Err(e) = svc.forge.react(item, reaction).await {
            let error = format!("{e:#}");
            crate::scheduler::log(&format!(
                "{}: cannot react to {}: {error}",
                ticket.reference(),
                item.id
            ));
            let payload = json!({ "feedback": item.id, "error": error });
            // Losing this event only loses the note; the ticket goes on.
            crate::scheduler::log_err(
                svc.store.event(ticket.id, "REACTION_SKIPPED", &payload),
                &format!("{}: cannot record REACTION_SKIPPED", ticket.reference()),
            );
        }
    }
}

/// Record that the guidance no agent got yet will reach none, and why.
pub(super) fn expire_guidance(svc: &Services, ticket: i64, reason: &str) -> Result<()> {
    let pending = svc.store.pending_guidance(ticket)?;
    if pending.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = pending.iter().map(|g| g.id).collect();
    let expired = json!({ "ids": ids, "reason": reason });
    svc.store.event(ticket, "GUIDANCE_EXPIRED", &expired)?;
    Ok(())
}

/// Mark a ticket whose pull request merged as done, delete its branch from
/// the remote when the project says so, and let it go. `head` is the pull
/// request's head commit when it merged: the branch is deleted only while it
/// still points there.
/// If undelivered guidance exists, log it: the PR has merged, so
/// the guidance cannot be delivered to the merged branch.
pub async fn finish(svc: &Services, ticket: &mut Ticket, head: &str) -> Result<()> {
    ticket.state = State::Done;
    ticket.branch_to_delete = super::branch::to_delete(svc, ticket, head);
    svc.store.save_with(ticket, None, |t| {
        expire_guidance(svc, t.id, "pull request merged")?;
        svc.store
            .event(t.id, "STATE", &json!({ "to": State::Done }))?;
        // A pull request that only refers to its issue leaves it open, with
        // its label on: the merged work must not be done a second time.
        // One that a merge never closes is not claimed twice anyway.
        if !t.kind.stays_open() {
            svc.store.hold(t.id)?;
        }
        super::end_review(svc, t, ReviewEnd::Merged)
    })?;
    // Tickets stacked on this one drop it or retarget themselves, each from
    // its own job (see `poll_review` and `Job::drop_merged_parents`): a parent job
    // must never write to a dependent that may be running. Queueing them for
    // maintenance only lets them notice the merge sooner. Its branch stays
    // until they have: a later poll deletes it (`branch::delete_owed`).
    wake_dependents(svc, ticket);
    // Best effort: the ticket is done whatever happens to its branch.
    crate::scheduler::log_err(
        Box::pin(super::branch::delete_merged(svc, ticket, true)).await,
        &format!("{}: cannot delete the merged branch", ticket.reference()),
    );
    release(svc, ticket).await
}

/// Queue the tickets stacked on this one for maintenance now, so they re-poll
/// and rebase or retarget onto its new tip or base without waiting for the next
/// regular pass. Best-effort: a store error is logged, not propagated, so it
/// never skips the caller's own `release`.
fn wake_dependents(svc: &Services, ticket: &Ticket) {
    match svc
        .store
        .dependents(&ticket.repo, &ticket.kind, ticket.number)
    {
        Ok(deps) => {
            for dep in deps {
                svc.queue_wake(dep.id);
            }
        }
        Err(e) => crate::scheduler::log(&format!(
            "{}: cannot look up dependents to wake: {e:#}",
            ticket.reference()
        )),
    }
}

/// Let go of a ticket whose work is over: the issue loses the working label,
/// and the worktree is deleted, with the integration branch unless an open
/// pull request still targets it.
pub(super) async fn release(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    // The ticket's end is saved already; the worktree goes either way.
    super::drop_working_label(svc, ticket).await;
    // A merged ticket's integration branch goes; a cancelled one's stays
    // while its open pull request targets it (`cancel_closed` deletes it
    // first when the pull request closed).
    let mut changed = if ticket.state == State::Cancelled {
        super::stack::drop_unused_integration(svc, ticket).await
    } else {
        super::stack::drop_integration(svc, ticket).await
    };
    if ticket.state == State::Done {
        close_fork_issue(svc, ticket).await;
    }
    if let Some(worktree) = ticket.worktree.take() {
        // The ticket is let go either way: the sweep deletes a worktree
        // no unfinished ticket uses.
        crate::scheduler::log_err(
            svc.workspace.remove(&ticket.repo, &worktree).await,
            &format!("{}: cannot remove the worktree", ticket.reference()),
        );
        changed = true;
    }
    if changed {
        svc.store.save(ticket)?;
    }
    Ok(())
}

/// The ids of the reviews and comments on the ticket's pull request that wait
/// for the agent and that it is not working on already. None for a ticket that
/// reviews the pull request: what others say there is not for its agent.
pub async fn new_reviews(svc: &Services, ticket: &Ticket) -> Result<Vec<String>> {
    let project = svc.settings.project(&ticket.repo);
    let project = project.context("unknown project")?;
    // Only a ticket whose number is the pull request follows it: a backport
    // that has not opened its own yet has nothing to hear.
    let item = ticket.forge_item().filter(|_| ticket.number_is_pr());
    let own = item.map(|i| PrRef {
        repo: i.repo,
        number: i.number,
    });
    let Some(own) = ticket
        .pr()
        .or(own)
        .filter(|_| ticket.goal() != Goal::Review)
    else {
        return Ok(Vec::new());
    };
    let pr = svc.forge.pr(&own.repo, own.number).await?;
    if !pr.open {
        return Ok(Vec::new());
    }
    let round = ticket.review.iter().flat_map(|r| &r.feedback);
    let known: BTreeSet<&str> = round.map(|f| f.id.as_str()).collect();
    let found = pending(svc, project, ticket, (&own, &pr)).await?.actionable;
    let new = found.into_iter().filter(|f| {
        !matches!(f.kind, FeedbackKind::FailedCheck | FeedbackKind::Conflict)
            && !known.contains(f.id.as_str())
            && !ticket.addressing_feedback.contains(&f.id)
    });
    Ok(new.map(|f| f.id).collect())
}

/// Whether the pending feedback differs from the last addressing attempt.
/// True when any id appeared or disappeared since: a resolved item shrinks
/// the set and is a signal that the human acted, so the ticket re-attempts
/// instead of waiting on a subset forever.
fn has_new_feedback(ticket: &Ticket, feedback: &[Feedback]) -> bool {
    if ticket.addressing_feedback.is_empty() {
        return true;
    }
    let pending: std::collections::HashSet<&str> = feedback.iter().map(|f| f.id.as_str()).collect();
    let addressing: std::collections::HashSet<&str> = ticket
        .addressing_feedback
        .iter()
        .map(String::as_str)
        .collect();
    pending != addressing
}

/// The ticket's own pull request, when it merged or was closed: nothing more is
/// written for it then. None for one that reviews a pull request. A takeover
/// that did not open its own yet ends when the one it replaces merged: its work
/// is in the base branch. That one closed, the takeover goes on.
pub async fn ended_pull(svc: &Services, ticket: &Ticket) -> Result<Option<PullRequest>> {
    let Some(own) = ticket.pr().filter(|_| ticket.goal() != Goal::Review) else {
        return Ok(None);
    };
    let pr = svc.forge.pr(&own.repo, own.number).await?;
    let replaced = ticket.superseded_pr() == Some(own);
    // A merge inside the fork takes nothing upstream: the work goes on.
    let in_fork = pr.merged && ticket.fork_first_unpromoted();
    Ok(((pr.merged || (!pr.open && !replaced)) && !in_fork).then_some(pr))
}

/// End the ticket with its pull request, which is not open any more: done when
/// it merged, cancelled when it was closed. A fork-first ticket whose pull
/// request merged inside the fork is not done: it says so and goes on.
pub async fn end_with_pull(svc: &Services, ticket: &mut Ticket, pr: &PullRequest) -> Result<()> {
    if pr.merged && ticket.fork_first_unpromoted() {
        return merged_in_fork(svc, ticket);
    }
    if pr.merged {
        super::pr_base::take_landing(ticket, pr);
        approval::keep_last_notes(svc, ticket, pr).await;
        return finish(svc, ticket, &pr.head_sha).await;
    }
    cancel_closed(svc, ticket).await
}

/// The ticket's pull request as it is now. Its own function, so that the
/// reference to it does not stay in `poll_review`'s future across its awaits.
async fn read_own_pr(svc: &Services, ticket: &Ticket) -> Result<PullRequest> {
    let own = ticket.pr().context("ticket has no pull request")?;
    svc.forge.pr(&own.repo, own.number).await
}

/// Check a ticket waiting for review: merged, closed, or new feedback. One that
/// reviews the pull request waits for new commits, or for a person to ask for
/// another review, instead.
pub async fn poll_review(svc: &Services, ticket: Ticket) -> Result<Ticket> {
    Box::pin(poll_review_with(svc, ticket, None)).await
}

/// A review ticket starts a round when the pull request asks for one.
async fn review_round(svc: &Services, ticket: &mut Ticket, pr: &PullRequest) -> Result<()> {
    let asked = &pr.requested_reviewers;
    let round = super::pr_review::next_round(svc, ticket, &pr.head_sha, asked).await?;
    if let Some(round) = round {
        // A person who declines the round is not asked about it again.
        svc.store.together(|| {
            svc.store
                .event(ticket.id, super::pr_review::ROUND, &round)?;
            start_addressing(svc, ticket)
        })?;
    }
    Ok(())
}

/// [`poll_review`], with the issue's dependencies as just read, `blocked_by`,
/// for a ticket on an integration branch to follow (`dependencies_changed`).
/// The caller passes those of the issue it already fetched, so following
/// them costs no forge call.
pub async fn poll_review_with(
    svc: &Services,
    mut ticket: Ticket,
    blocked_by: Option<&[u64]>,
) -> Result<Ticket> {
    let project = svc
        .settings
        .project(&ticket.repo)
        .context("unknown project")?;
    Box::pin(retry_fork_close(svc, project, &mut ticket)).await?;
    let pr = read_own_pr(svc, &ticket).await?;
    if !pr.open {
        Box::pin(end_with_pull(svc, &mut ticket, &pr)).await?;
    } else if ticket.goal() == Goal::Review {
        review_round(svc, &mut ticket, &pr).await?;
    } else if dependencies_changed(svc, project, &mut ticket, blocked_by)?
        || Box::pin(base_changed(svc, project, &mut ticket, &pr)).await
        || (ticket.is_stacked() && Box::pin(stacked_base_moved(svc, project, &ticket)).await?)
    {
        republish_stacked(svc, &mut ticket)?;
    } else {
        // Boxed like the other sub-futures: it can drop the integration branch
        // and the merge worktree of the ticket's parents.
        Box::pin(retry_retarget(svc, &mut ticket)).await?;
        let own = ticket.pr().context("ticket has no pull request")?;
        // Boxed to keep `poll_review`'s own future small: it holds the grown
        // `PullRequest` across this await, like the other review sub-futures.
        return Box::pin(handle_feedback(svc, project, ticket, (&own, &pr))).await;
    }
    Ok(ticket)
}

/// Whether the branch has to be rebased because the base of the adopted pull
/// request changed on the forge.
async fn base_changed(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &mut Ticket,
    pr: &PullRequest,
) -> bool {
    match super::pr_base::follow_base(svc, project, ticket, pr).await {
        Ok(owed) => owed,
        Err(e) => {
            // The ticket is as it was, and the next poll tries again: a failed
            // fetch must not keep the feedback from being handled.
            crate::scheduler::log(&format!(
                "{}: cannot follow the base of PR #{}: {e:#}",
                ticket.reference(),
                pr.number
            ));
            false
        }
    }
}

/// Move the pull request's base off a merged parent's branch, or off the
/// integration branch, again, when the forge refused it at the retarget
/// (`Ticket::retarget_pending`): until it accepts, that branch stays on the
/// remote. Once it does, an integration branch is deleted (a git push). One
/// forge call per poll, only while a retarget is pending.
async fn retry_retarget(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    let (Some(_), Some(pr), Some(base)) =
        (&ticket.retarget_pending, ticket.pr(), ticket.base.clone())
    else {
        return Ok(());
    };
    match svc.forge.retarget_pr(&pr.repo, pr.number, &base).await {
        Ok(()) => {
            ticket.retarget_pending = None;
            if !ticket.is_stacked() {
                // Best-effort: a failed delete is logged and leaves
                // `integration` set, so the next publish or the ticket's end
                // tries again.
                super::stack::drop_integration(svc, ticket).await;
            }
            svc.store.save(ticket)
        }
        Err(e) => {
            crate::scheduler::log(&format!(
                "{}: cannot retarget PR #{} to {base} yet: {e:#}",
                ticket.reference(),
                pr.number
            ));
            Ok(())
        }
    }
}

/// Whether the parents of a ticket on an integration branch no longer match
/// its issue's dependencies, `blocked_by` (see `stack::parents_wanted`): its
/// own job then applies the new list (`Job::follow_dependencies`), which
/// counts as its base having moved. The list is kept on the ticket either
/// way, saved when it changed, so that a dependency without a pull request
/// yet wakes the ticket when it publishes (`Store::dependents`). Store reads
/// only; nothing for a ticket on one parent or none, or a finished one. A
/// workflow-driven ticket follows them too: `republish_stacked` has the step
/// that waits for its review refresh it.
fn dependencies_changed(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &mut Ticket,
    blocked_by: Option<&[u64]>,
) -> Result<bool> {
    let Some(blocked_by) = blocked_by.filter(|_| ticket.on_integration() && ticket.is_stacked())
    else {
        return Ok(false);
    };
    if ticket.state.is_terminal() {
        return Ok(false);
    }
    let changed = super::stack::parents_wanted(svc, project, ticket, blocked_by)?.is_some();
    if ticket.dependencies() != Some(blocked_by) {
        ticket.follow(blocked_by);
        if !changed {
            svc.store.save(ticket)?;
        }
    }
    Ok(changed)
}

/// A promoted ticket whose fork pull request could not be closed tries
/// again: two more GitHub calls per poll until it is closed.
async fn retry_fork_close(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &mut Ticket,
) -> Result<()> {
    let Some(p) = ticket.promotion().filter(|p| !p.fork_pr_closed) else {
        return Ok(());
    };
    let Some(upstream) = p.upstream_pr else {
        return Ok(());
    };
    let closing = super::promote::Closing {
        fork_pr: p.fork_pr,
        upstream,
    };
    super::promote::close_fork_pr(svc, project, ticket, closing).await
}

/// The pull request inside the fork was merged there, as by mistake: the
/// work is not upstream, so the ticket is not done. It keeps waiting for
/// Promote, and says so once.
fn merged_in_fork(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    let own = ticket.pr().context("ticket has no pull request")?;
    let reason = format!(
        "the pull request {}#{} was merged inside the fork, which takes nothing upstream; press Promote to open the upstream pull request, and reset the fork's base branch to upstream's, or the next pull request inside the fork cannot be opened",
        own.repo, own.number
    );
    if ticket.reason.as_deref() == Some(reason.as_str()) {
        return Ok(());
    }
    crate::scheduler::log(&format!("{}: {reason}", ticket.reference()));
    ticket.reason = Some(reason);
    let payload = json!({ "pr": own.number, "repo": own.repo });
    svc.store
        .save_with_event(ticket, None, "FORK_PR_MERGED", &payload)
}

/// The pull request was closed without merging: cancel the ticket and let go.
async fn cancel_closed(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    ticket.reason = Some("the pull request was closed without merging".into());
    let from = std::mem::replace(&mut ticket.state, State::Cancelled);
    let why = "pull request closed";
    let to = json!({ "from": from, "to": State::Cancelled, "why": why });
    svc.store
        .save_with(ticket, Some(&Note::of("STATE", &to)), |t| {
            super::end_review(svc, t, ReviewEnd::Closed)
        })?;
    // Nothing targets the integration branch any more: it goes.
    if super::stack::drop_integration(svc, ticket).await {
        svc.store.save(ticket)?;
    }
    tell_fork_issue_closed(svc, ticket).await;
    release(svc, ticket).await
}

/// A promoted fork issue's upstream pull request was closed without merging:
/// say so on the fork issue, which stays open for the person to decide.
/// The ticket's end is saved already, so a failure is only logged.
async fn tell_fork_issue_closed(svc: &Services, ticket: &Ticket) {
    let Some(pr) = ticket.pr().filter(|_| ticket.promoted()) else {
        return;
    };
    if !matches!(ticket.kind, Kind::Fork(_)) {
        return;
    }
    let note = format!(
        "The upstream pull request {}#{} was closed without merging. This issue stays open.",
        pr.repo, pr.number
    );
    crate::scheduler::log_err(
        super::comment_on(svc, ticket, &note).await,
        &format!("{}: cannot comment on the fork issue", ticket.reference()),
    );
}

/// A fork issue's work merged upstream: close the fork issue, which no pull
/// request closes (`Kind::stays_open`), with a link to the upstream pull
/// request. Only a promoted ticket: an analysis of a fork issue is done too,
/// and leaves it open. The ticket is done already: a comment that fails does
/// not keep the issue open, and a close that fails is told on the ticket's
/// timeline (`FORK_ISSUE_NOT_CLOSED`) for the person to close it.
async fn close_fork_issue(svc: &Services, ticket: &Ticket) {
    let Kind::Fork(fork) = &ticket.kind else {
        return;
    };
    let Some(pr) = ticket.pr().filter(|_| ticket.promoted()) else {
        return;
    };
    let reference = ticket.reference();
    let note = format!("Merged upstream in {}#{}.", pr.repo, pr.number);
    crate::scheduler::log_err(
        super::comment_on(svc, ticket, &note).await,
        &format!("{reference}: cannot comment on the fork issue"),
    );
    let Err(e) = svc.forge.close_issue(fork, ticket.number).await else {
        return;
    };
    crate::scheduler::log(&format!("{reference}: cannot close the fork issue: {e:#}"));
    let issue = format!("{fork}#{}", ticket.number);
    let payload = json!({ "issue": issue, "error": format!("{e:#}") });
    crate::scheduler::log_err(
        svc.store
            .event(ticket.id, "FORK_ISSUE_NOT_CLOSED", &payload),
        &format!("{reference}: cannot record the fork issue left open"),
    );
}

/// Block a ticket stuck on the same review feedback, naming the stuck ids in
/// the event and the reason so the operator sees what to resolve.
async fn stall(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &mut Ticket,
    feedback: &[Feedback],
) -> Result<()> {
    let ids: Vec<&str> = feedback.iter().map(|f| f.id.as_str()).collect();
    crate::scheduler::log(&format!(
        "{}: review stalled on {}",
        ticket.reference(),
        ids.join(", ")
    ));
    svc.store
        .event(ticket.id, "REVIEW_STALLED", &json!({ "feedback": ids }))?;
    let reason = format!(
        "the review feedback is still open after the last round and cannot be \
         addressed automatically: {}",
        ids.join(", ")
    );
    super::block(svc, project, ticket, &super::Why::anywhere(&reason), None).await
}

/// A parent this branch is stacked on merged or advanced, the issue's
/// dependencies changed, or the base of an adopted pull request changed:
/// publish again so `freshen` rebuilds the integration branch if there is
/// one, rebases (and retargets, when the last parent merged or left) and
/// pushes with a lease. Driving it through the real publish path keeps idle
/// stacked pull requests up to date without a reviewer. The step that waits
/// for the review does it (`Ticket::refresh`): the run stays where it is.
fn republish_stacked(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    ticket.refresh = Owed::Due;
    ticket.state = State::Publishing;
    let state = ("STATE", json!({ "from": State::AwaitingReview }));
    super::go_on(svc, ticket, state, |_| Ok(()))
}

/// Reply to `to` on pull request `pr`. A line comment that was deleted meanwhile
/// has no thread to reply in: the reply is a comment on the pull request then.
pub(super) async fn reply(
    svc: &Services,
    repo: &str,
    pr: u64,
    to: &Feedback,
    body: &str,
) -> Result<()> {
    match svc.forge.reply(repo, pr, to, body).await {
        Err(e) if to.kind == FeedbackKind::LineComment && crate::forge::is_not_found(&e) => {
            crate::scheduler::log(&format!(
                "{repo}#{pr}: {} is gone; replying on the pull request",
                to.id
            ));
            svc.forge.comment_on_pr(repo, pr, body).await
        }
        done => done,
    }
}

/// Keep what the reviewers decided and the notes in their approvals. Then start
/// a review round when new, actionable feedback is waiting, except for
/// failed CI jobs that get a second try first (`rerun`) and single comments
/// that wait for their authors to finish (`hold`): both are reacted to at
/// once, the round starts later; block the
/// ticket when the same feedback is still open and the last round made no
/// headway; otherwise leave it awaiting review.
async fn handle_feedback(
    svc: &Services,
    project: &ProjectSettings,
    mut ticket: Ticket,
    (own, pr): (&PrRef, &PullRequest),
) -> Result<Ticket> {
    let Pending {
        actionable: feedback,
        notes,
        ignored,
        notices,
        decision,
        verdicts,
        ..
    } = pending(svc, project, &ticket, (own, pr)).await?;
    let verdicts = note_verdicts(svc, &mut ticket, verdicts)?;
    skip_notices(svc, &mut ticket, notices)?;
    report_ignored(svc, &ticket, &ignored)?;
    approval::keep_notes(svc, &ticket, pr.number, &notes)?;
    approval::note_decision(svc, &mut ticket, decision)?;
    let feedback = waits_for_parent(&ticket, feedback);
    if feedback.is_empty() {
        // The comments it waited on are gone: deleted, or no longer from a
        // reviewer. The next ones start a wait of their own.
        end_wait(svc, &mut ticket)?;
        return Ok(ticket);
    }
    if has_new_feedback(&ticket, &feedback) {
        let new = (feedback.as_slice(), verdicts);
        Box::pin(take_new(svc, project, &mut ticket, &pr.head_sha, new)).await?;
    } else {
        // The same feedback is still open and the agent made no headway on the
        // last round: a human has to step in. `unblock` clears the guard and
        // resets the round count, so it is the way back.
        ticket.review_quiet.wait = None;
        stall(svc, project, &mut ticket, &feedback).await?;
    }
    Ok(ticket)
}

/// End the ticket's wait for reviewers, if it has one, and save it then.
fn end_wait(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    if ticket.review_quiet.wait.take().is_some() {
        svc.store.save(ticket)?;
    }
    Ok(())
}

/// The feedback without its merge conflict while a stacked ticket waits for a
/// parent to move past the commit its rebase was given up on
/// (`rebase_given_up_at`): `poll_review` publishes it again once one does
/// (`stacked_base_moved`), and a conflict round would only try the same
/// rebase and stop the ticket on it (`require_rebase_left`).
fn waits_for_parent(ticket: &Ticket, mut feedback: Vec<Feedback>) -> Vec<Feedback> {
    if ticket.is_stacked() && ticket.rebase_given_up_at.is_some() {
        feedback.retain(|f| f.kind != FeedbackKind::Conflict);
    }
    feedback
}

/// Keep how many reviews of reviewers decide something now, `verdicts`, and
/// give how many did at the last poll too, if one read them. One write when it
/// changed.
fn note_verdicts(
    svc: &Services,
    ticket: &mut Ticket,
    verdicts: usize,
) -> Result<(Option<usize>, usize)> {
    let last = ticket.review_quiet.verdicts;
    if last != Some(verdicts) {
        ticket.review_quiet.verdicts = Some(verdicts);
        svc.store.save(ticket)?;
    }
    Ok((last, verdicts))
}

/// Start a round on `feedback`, which is new, unless its failed CI jobs get a
/// second try first or it waits for reviewers to finish commenting. `verdicts`
/// is how many reviews of reviewers decided something at the last poll, if one
/// read them, and now.
async fn take_new(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &mut Ticket,
    head: &str,
    (feedback, verdicts): (&[Feedback], (Option<usize>, usize)),
) -> Result<()> {
    if Box::pin(super::rerun::awaited(svc, ticket, head, feedback)).await? {
        // The feedback is nothing but failed checks: no comment the wait was
        // for is pending any more.
        return end_wait(svc, ticket);
    }
    acknowledge(svc, project, ticket, feedback).await;
    let period = quiet_period(project);
    if let Hold::Wait { until, new } = hold(ticket, feedback, verdicts, period, Utc::now()) {
        return wait_for_reviewers(svc, ticket, until, &new);
    }
    ticket.addressing_feedback = feedback.iter().map(|f| f.id.clone()).collect();
    ticket.offer(feedback);
    start_addressing(svc, ticket)
}

/// Whether a stacked ticket's base moved since its branch last sat on it: a
/// ticket it is stacked on merged, a parent's branch advanced past what this
/// branch contains, or its only parent dropped commits that this branch still
/// has. Each way the branch needs rebasing (and an integration branch
/// rebuilding). A branch advance is read from the project's push repository,
/// one fetch per parent, with the worktree (recreated on demand) as the point of
/// comparison; without one, only a merge is detected. No forge call.
async fn stacked_base_moved(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
) -> Result<bool> {
    let branches = ticket.parent_branches();
    // A parent this branch stacks on, identified by its branch rather than
    // any DONE ticket for the issue, has merged: republish so it drops it.
    for (number, branch) in ticket.stacked_on.iter().zip(&branches) {
        let merged = svc.store.merged_parent(&ticket.repo, *number, branch)?;
        if merged.is_some() {
            return Ok(true);
        }
    }
    let Some(worktree) = present_worktree(svc.workspace.site(), ticket).await? else {
        return Ok(false);
    };
    let Some(tips) = parent_tips(svc, project, ticket, &branches).await? else {
        return Ok(false);
    };
    let moved = parents_moved(svc, ticket, &worktree, &tips).await?;
    if !moved
        || ticket
            .stack_conflict
            .as_ref()
            .is_some_and(|c| c.tips == tips)
    {
        // Nothing new, or the parents still conflict at these very tips: wait
        // for one of them to move.
        return Ok(false);
    }
    Ok(!given_up_on(svc, ticket, &worktree, &tips).await?)
}

/// Whether the branch of `ticket` lacks one of its parents' `tips`, or has a commit
/// that its one parent dropped: the parent is then at one the branch has too.
async fn parents_moved(
    svc: &Services,
    ticket: &Ticket,
    worktree: &std::path::Path,
    tips: &[String],
) -> Result<bool> {
    for tip in tips {
        if !svc.workspace.contains(worktree, tip).await? {
            return Ok(true);
        }
    }
    let [tip] = tips else { return Ok(false) };
    if ticket.on_integration() {
        return Ok(false);
    }
    let old = super::history::old_parent_tip(svc, ticket, worktree, tip).await?;
    Ok(old.is_some())
}

/// Fetch each parent branch and return their tips as commit ids, or None
/// when one cannot be fetched (see `fetched_tip`).
async fn parent_tips(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    branches: &[String],
) -> Result<Option<Vec<String>>> {
    let mirror = svc.workspace.mirror(&project.repo);
    let mut tips = Vec::with_capacity(branches.len());
    for branch in branches {
        // A failed fetch (the parent branch was deleted, or the network is
        // down) must not stop review handling: `poll_review` falls through to
        // the feedback check.
        let Some(tip) = fetched_tip(svc, project, ticket, branch).await else {
            return Ok(None);
        };
        tips.push(svc.workspace.resolve(&mirror, &tip).await?);
    }
    Ok(Some(tips))
}

/// Whether a rebase onto these parent tips was already given up on: it would
/// only conflict the same way, so the ticket waits for a parent to move past
/// them. One parent: its tip is the base given up on. An integration branch:
/// the integration commit is, and it holds every parent's tip still.
async fn given_up_on(
    svc: &Services,
    ticket: &Ticket,
    worktree: &std::path::Path,
    tips: &[String],
) -> Result<bool> {
    let Some(at) = ticket.rebase_given_up_at.as_deref() else {
        return Ok(false);
    };
    let integration = ticket
        .integration
        .as_ref()
        .filter(|_| ticket.on_integration());
    let Some(integration) = integration else {
        return Ok(tips.first().map(String::as_str) == Some(at));
    };
    if integration.tip != at {
        return Ok(false);
    }
    for tip in tips {
        if !svc.workspace.is_ancestor(worktree, tip, at).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The ticket's worktree, when it exists. A host that is offline has none for
/// now: the scheduler loop must not wait on it, and looks at the ticket again
/// when the host is back.
pub(super) async fn present_worktree(
    site: &dyn crate::site::Site,
    ticket: &Ticket,
) -> Result<Option<std::path::PathBuf>> {
    match super::worktree_present(site, ticket.worktree.as_deref()).await {
        Ok(true) => Ok(ticket.worktree.clone()),
        Ok(false) => Ok(None),
        Err(e) if e.is::<crate::site::HostGone>() => Ok(None),
        Err(e) => Err(e),
    }
}

/// Fetch the parent branch's tip, or log and return None so the caller can
/// fall through instead of stopping review handling (the branch may be gone).
async fn fetched_tip(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    branch: &str,
) -> Option<String> {
    match super::stack::fetch_parent(svc, project, ticket, branch).await {
        Ok(tip) => Some(tip),
        Err(e) => {
            crate::scheduler::log(&format!(
                "{}: cannot fetch base {branch} to check if it moved: {e:#}",
                ticket.reference()
            ));
            None
        }
    }
}

/// When the review round of `ticket`, which waits for reviewers to finish
/// commenting, starts at the latest: none once its state is not
/// `AwaitingReview` any more.
pub fn waits_for_reviewers(project: &ProjectSettings, ticket: &Ticket) -> Option<DateTime<Utc>> {
    let wait = ticket
        .review_quiet
        .wait
        .as_ref()
        .filter(|_| ticket.state == State::AwaitingReview)?;
    let period = quiet_period(project);
    Some(super::quiet::until(wait.since, wait.last, period))
}

/// `review.quiet_period`, at most [`super::quiet::QUIET_LIMIT`]: the settings
/// refuse a longer one.
fn quiet_period(project: &ProjectSettings) -> chrono::Duration {
    let limit = super::quiet::QUIET_LIMIT;
    chrono::Duration::from_std(project.review.quiet_period.0).map_or(limit, |p| p.min(limit))
}

/// What a poll does with new feedback.
#[derive(Debug, PartialEq, Eq)]
enum Hold {
    /// Start the round.
    Start,
    /// Wait for reviewers to finish commenting, until then; `new` are the ids
    /// seen for the first time, which moved it.
    Wait {
        until: DateTime<Utc>,
        new: Vec<String>,
    },
}

/// Whether the round on `feedback`, which is new, waits for its reviewers to
/// finish commenting, as `ticket.review_quiet.wait` records. It waits while the new
/// feedback is only comments, a review that decides nothing included, until
/// none came for `period`, and an hour after the first one at the latest. A
/// failed check or a conflict does not wait, and neither does a review that
/// asks for changes, a note a person asked to fix, or one more of the
/// reviewers' `verdicts` than at the last poll (`(last, now)`): its author is
/// done. Feedback that a round already had is not new, so feedback that only
/// shrank or was had before starts no wait. Guidance takes its round before
/// the poll (`maintain_states`), with the waiting comments.
fn hold(
    ticket: &mut Ticket,
    feedback: &[Feedback],
    (last, verdicts): (Option<usize>, usize),
    period: chrono::Duration,
    now: DateTime<Utc>,
) -> Hold {
    let decided = last.is_some_and(|last| verdicts > last);
    if decided || period <= chrono::Duration::zero() || feedback.iter().any(ends_a_wait) {
        ticket.review_quiet.wait = None;
        return Hold::Start;
    }
    let pending = |id: &String| feedback.iter().any(|f| &f.id == id);
    let mut wait = match ticket.review_quiet.wait.take() {
        // Only the comments still pending keep the wait: one whose comments
        // are all gone ends, and the new ones start their own.
        Some(mut wait) if wait.seen.iter().any(pending) => {
            wait.seen.retain(pending);
            wait
        }
        _ => ReviewWait {
            since: now,
            last: now,
            seen: Vec::new(),
        },
    };
    let new = see(&mut wait, feedback, ticket, now);
    if wait.seen.is_empty() {
        return Hold::Start;
    }
    let limit = super::quiet::QUIET_LIMIT;
    match super::quiet::quiet(wait.since, wait.last, period, limit, now) {
        super::quiet::Quiet::Now => Hold::Start,
        super::quiet::Quiet::Until(until) => {
            ticket.review_quiet.wait = Some(wait);
            Hold::Wait { until, new }
        }
    }
}

/// Add to `wait` the ids in `feedback` it did not see yet and that are new to
/// `ticket`: no round had them (`review_quiet.offered`, `addressing_feedback`), and
/// none left them unanswered to offer them again. Seen `now`; return them.
fn see(
    wait: &mut ReviewWait,
    feedback: &[Feedback],
    ticket: &Ticket,
    now: DateTime<Utc>,
) -> Vec<String> {
    let had = |id: &String| {
        ticket.review_quiet.offered.contains(id)
            || ticket.addressing_feedback.contains(id)
            || ticket.unanswered_feedback.contains(id)
    };
    let new: Vec<String> = feedback
        .iter()
        .map(|f| f.id.clone())
        .filter(|id| !wait.seen.contains(id) && !had(id))
        .collect();
    if !new.is_empty() {
        wait.last = now;
        wait.seen.extend(new.iter().cloned());
    }
    new
}

/// Whether `item` starts a round at once: a failed check, a conflict, a review
/// that asks for changes, or a note of a review that asks for nothing, which is
/// only here because a person asked to fix it.
fn ends_a_wait(item: &Feedback) -> bool {
    matches!(
        item.kind,
        FeedbackKind::FailedCheck | FeedbackKind::Conflict
    ) || item.asks_nothing()
        || item.review == Some(ReviewState::ChangesRequested)
}

/// Keep the wait for reviewers on the ticket, so that a restart keeps it, with
/// a `ROUND_WAITS` event when new feedback moved it.
fn wait_for_reviewers(
    svc: &Services,
    ticket: &mut Ticket,
    until: DateTime<Utc>,
    new: &[String],
) -> Result<()> {
    if new.is_empty() {
        // Nothing new since the last poll: the reactions and the wait are
        // saved already.
        return Ok(());
    }
    crate::scheduler::log(&format!(
        "{}: the review round waits for reviewers to finish commenting, until {until}",
        ticket.reference()
    ));
    let payload = json!({ "feedback": new, "until": until });
    svc.store
        .save_with_event(ticket, None, "ROUND_WAITS", &payload)
}

fn start_addressing(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    ticket.review_quiet.wait = None;
    ticket.state = State::AddressingReview;
    super::go_on(svc, ticket, ("STATE", json!({})), |t| {
        super::end_review(svc, t, ReviewEnd::Changes)
    })
}

impl Job<'_> {
    /// Resume the session with the new feedback. The change then goes
    /// through the checks and is published like any other: the round is
    /// kept on the ticket until the branch is pushed and the feedback
    /// answered, so an interruption on the way (guidance, skipped checks, a
    /// restart) does not lose it.
    pub(super) async fn address_review(&mut self) -> Result<StepEnd> {
        let own = self.ticket.pr().context("ticket has no pull request")?;
        let pr = self.svc.forge.pr(&own.repo, own.number).await?;
        let (feedback, notes) = Box::pin(self.screened_feedback(&own, &pr)).await?;
        if feedback.is_empty() {
            self.ticket.review = None;
            // The feedback disappeared between the poll and here: clear the
            // guard so the next poll starts fresh instead of skipping it.
            self.ticket.addressing_feedback.clear();
            self.ticket.review_quiet.wait = None;
            self.save()?;
            return Ok(StepEnd::NoFeedback);
        }
        let prompt = self.start_round(&pr, feedback, &notes).await?;
        let agent = self.phase_agent(Phase::Implement)?;
        let before = self.ticket.review.as_ref().and_then(|r| r.start.clone());
        let before = before.context("the review round has no start")?;
        let report = self.turn(&agent, &prompt, Session::Ticket).await?;
        // Before anything else takes in more commits: it knows of these.
        self.ticket.taken_in.clear();
        let (report, challenges) = self.settle(report).await?;
        self.conclude_round(report, challenges, true).await?;
        // The review turn's own words: a repair turn below concludes with its
        // report too, which says how it put the branch in order.
        let summary = self.ticket.summary.clone();
        Box::pin(self.repair_history()).await?;
        self.commit_leftovers("Address review feedback").await?;
        self.describe_if_moved(&before, summary).await?;
        self.ticket.fix_rounds = 0;
        self.count_round()?;
        Ok(StepEnd::Changed)
    }

    /// Keep the replies and the new decisions of a turn that answers the
    /// round on it, and record the report. The review turn (`own`) is the
    /// round's: its replies, decisions and summary are the round's. A guidance turn adds to them, and keeps the
    /// round's replies when it gives none. What `conclude` returns: the
    /// state of an escalation (#31).
    pub(super) async fn conclude_round(
        &mut self,
        report: Report,
        challenges: u32,
        own: bool,
    ) -> Result<Option<State>> {
        let new = new_decisions(&self.ticket.assumptions, &report.assumptions);
        if let Some(round) = self.ticket.review.as_mut() {
            if own || !report.replies.is_empty() {
                round.replies.clone_from(&report.replies);
            }
            if own {
                round.assumptions = new;
                round.summary = Some(report.summary.clone());
            } else {
                round.assumptions.extend(new);
            }
        }
        self.conclude(report, challenges).await
    }

    /// Fetch the base and write the agent's context, then keep the round on
    /// the ticket; the prompt for the agent's turn. The context comes first:
    /// when it stops the ticket, the feedback has no reaction yet. The round
    /// counts once the agent went through it (`count_round`): a turn that
    /// failed, stalled or hit a usage limit is the same round when it runs
    /// again. A fresh session's prompt also gets the context pack.
    async fn start_round(
        &mut self,
        pr: &PullRequest,
        feedback: Vec<Feedback>,
        notes: &[Feedback],
    ) -> Result<String> {
        self.refresh().await?;
        // `refresh` may have taken in commits someone else pushed to the
        // branch: tell the agent so it works on top of them. Cleared once its
        // turn is over, so that a turn that failed does not lose the note.
        let note = contributor_note(&self.ticket.taken_in);
        Box::pin(self.prepare_input(Some(pr))).await?;
        self.write_review_context(&feedback).await?;
        self.acknowledge(&feedback).await?;
        self.require_round_left(&feedback)?;
        self.require_rebase_left(&feedback).await?;
        let prompt = self.review_prompt(pr, &feedback, notes)?;
        // A round that runs again after an interruption keeps where it
        // started: the commits its first turn made are the round's.
        let start = match self.ticket.review.as_ref().and_then(|r| r.start.clone()) {
            Some(start) => start,
            None => self.head().await?,
        };
        self.ticket.offer(&feedback);
        self.ticket.review = Some(Box::new(ReviewRound {
            feedback,
            start: Some(start),
            ..ReviewRound::default()
        }));
        self.save()?;
        // The first turn of a fresh session, as after an escalation (#31),
        // also gets the issue, the branch so far and the handover note.
        self.fresh_prompt(format!("{note}{prompt}")).await
    }

    /// Write the review feedback and the branch's diff for the agent, after
    /// `prepare_input` wrote the rest of its context.
    pub(super) async fn write_review_context(&mut self, feedback: &[Feedback]) -> Result<()> {
        let worktree = self.worktree()?;
        let dir = super::context::ensure_dir(&self.context_root()?)?;
        let has_reviews = feedback
            .iter()
            .any(|f| !matches!(f.kind, FeedbackKind::FailedCheck));
        if has_reviews {
            super::context::write_pr_reviews(&dir, feedback)?;
            self.context_files.push("pr-reviews.md".into());
        }
        let Ok(base) = self.base_ref() else {
            self.log("the ticket has no base branch: the agent's context has no diff");
            return Ok(());
        };
        let limit = super::context::MAX_DIFF_BYTES;
        match self.svc.workspace.diff(&worktree, &base, limit).await {
            Ok((diff, total)) if !diff.trim().is_empty() => {
                super::context::write_pr_diff(&dir, &diff, total)?;
                self.context_files.push("pr-diff.md".into());
            }
            Ok(_) => {}
            Err(e) if e.is::<crate::site::HostGone>() => return Err(e),
            Err(e) => self.skip_context("the diff of the branch", &e)?,
        }
        Ok(())
    }

    fn review_prompt(
        &self,
        pr: &PullRequest,
        feedback: &[Feedback],
        notes: &[Feedback],
    ) -> Result<String> {
        let base = self.base_ref()?;
        let items = describe(feedback, &self.ticket.unanswered_feedback);
        let notes = approval::describe_notes(feedback, notes);
        let branch = self.ticket.branch.clone().unwrap_or_default();
        let mut prompt = self.svc.prompts.render(
            "address_review",
            &[
                ("pr_url", &pr.url),
                ("feedback", &format!("{items}{notes}")),
                ("base", &base),
                ("branch", &branch),
            ],
        );
        if !self.project.attribution.co_authors.is_empty() {
            prompt.push_str(NEW_IDS);
        }
        prompt.push_str(self.description_note(Some(&pr.body)));
        Ok(prompt)
    }

    /// Fetch the latest base, so that the agent can rebase onto it, and
    /// remember the commit the branch is at on `origin` before the agent
    /// turn: the lease a rewritten branch is pushed with.
    pub(super) async fn refresh(&mut self) -> Result<()> {
        self.ensure_remotes().await?;
        self.svc.workspace.sync(&self.target()).await?;
        self.fetch_foreign_base().await?;
        // Take in the pull request author's pushes before the agent addresses
        // the feedback, so it works on top of their latest commits. A conflict
        // is left to the catch-up before the push, which gives the agent a
        // turn of its own: the review round's turn count stays predictable.
        Box::pin(self.catch_up(false)).await?;
        Box::pin(self.leave_merged_parents()).await?;
        if self.ticket.lease.is_none() {
            let branch = self.remote_branch()?;
            self.ticket.lease = self
                .svc
                .workspace
                .pushed(&self.worktree()?, &branch)
                .await?;
            self.save()?;
        }
        Ok(())
    }

    /// The new feedback that the guard lets through, and the notes it may refer
    /// to. The notes in approvals are kept here too: this round's push may dismiss
    /// an approval that no poll saw.
    async fn screened_feedback(
        &mut self,
        own: &PrRef,
        pr: &PullRequest,
    ) -> Result<(Vec<Feedback>, Vec<Feedback>)> {
        let Pending {
            actionable: feedback,
            notes,
            follow_ups: mut others,
            ..
        } = pending(self.svc, self.project, &self.ticket, (own, pr)).await?;
        approval::keep_notes(self.svc, &self.ticket, pr.number, &notes)?;
        others.extend(notes.into_iter().map(|n| (n, FollowUpStatus::Open)));
        let feedback = self.screen_feedback(own, feedback).await?;
        let notes = approval::referred_to(&feedback, others);
        let what = |n: &Feedback| format!("{:?} `{}` by {}", n.kind, n.id, n.author);
        let notes = self.keep_passed(GuardInput::Review, notes, what, |n| &n.body);
        Ok((feedback, Box::pin(notes).await?))
    }

    /// React to feedback that arrived after the poll, and remember it.
    async fn acknowledge(&mut self, feedback: &[Feedback]) -> Result<()> {
        acknowledge(self.svc, self.project, &mut self.ticket, feedback).await;
        self.save()
    }

    /// Whether this round counts against `max_rounds`. Not when it only asks
    /// for a rebase: a merge conflict is feedback Amaru wrote itself, and a
    /// branch on a moving base gets one after each push, so counting it would
    /// block pull requests nobody reviewed (`require_rebase_left` bounds those
    /// rounds instead). Nor when it only offers comments again (every item was
    /// already skipped in a previous round, so it is in `unanswered_feedback`),
    /// nor when it is only about reviews that ask for nothing: a person asked
    /// for each of those. Offering a nit once more must not, across many
    /// reviewer rounds, block the ticket; `answer_round` still handles each
    /// offered-again item after a second skip, so this cannot loop. With
    /// `review.resolve_threads` off, `unanswered_feedback` is always empty.
    /// A round with a conflict and other feedback counts once.
    fn round_counts(&self, feedback: &[Feedback]) -> bool {
        feedback.iter().any(|f| {
            f.kind != FeedbackKind::Conflict
                && !f.asks_nothing()
                && !self.ticket.unanswered_feedback.contains(&f.id)
        })
    }

    /// Count the round the agent just went through, and save the ticket. A
    /// round that counts is saved with a `REVIEW_ROUND_COUNTED` event naming
    /// the kinds of feedback it carried, which the block on `max_rounds`
    /// reports.
    fn count_round(&mut self) -> Result<()> {
        let Some(round) = self.ticket.review.as_ref() else {
            return self.save();
        };
        if !self.round_counts(&round.feedback) {
            return self.save();
        }
        let kinds = round_kinds(&round.feedback);
        self.ticket.review_rounds += 1;
        let payload = json!({ "round": self.ticket.review_rounds, "kinds": kinds });
        let run = self.step.map(|(run, step)| (run, Some(step)));
        self.svc
            .store
            .save_with_event(&mut self.ticket, run, ROUND_COUNTED, &payload)
    }

    /// Stop the ticket when the round would be one more than `max_rounds`,
    /// saying what kinds of feedback the rounds were spent on.
    fn require_round_left(&self, feedback: &[Feedback]) -> Result<()> {
        let max = self.project.review.max_rounds;
        if self.round_counts(feedback) && self.ticket.review_rounds >= max {
            let events = self
                .svc
                .store
                .events_of_kind(self.ticket.id, ROUND_COUNTED)?;
            let payloads: Vec<_> = events.into_iter().map(|e| e.payload).collect();
            let spent = spent_by_kind(self.ticket.review_rounds, &payloads);
            return Err(blocked(format!(
                "review feedback is still open after {max} rounds{spent}"
            )));
        }
        Ok(())
    }

    /// Stop a round that only asks for a rebase when the agent spent its
    /// tries at the rebase (`Job::rebase_spent`): it gave up on the base as it
    /// is now, or gave up again and again while the base kept moving. Another
    /// round would only push the branch again, and conflict again, for ever.
    /// Such rounds do not count against `max_rounds`; this is their stop. The
    /// ticket stays blocked until a person unblocks it, which gives the agent
    /// fresh rebase turns.
    async fn require_rebase_left(&self, feedback: &[Feedback]) -> Result<()> {
        if !conflict_only(feedback) {
            return Ok(());
        }
        let Some((base, why)) = Box::pin(self.rebase_spent()).await? else {
            return Ok(());
        };
        Err(blocked(format!(
            "the branch could not be rebased onto `{base}`: {why}. Once the conflicts are \
             resolved on the branch, unblocking the ticket lets it go on; unblocking it as \
             it is gives the agent fresh rebase turns"
        )))
    }

    /// Push the branch. A branch the agent rewrote, as by a rebase onto the
    /// base, replaces the one on `origin` only while that is still at the
    /// lease, where it was before the agent changed it.
    ///
    /// The daemon never force-pushes over commits it has not taken in: a push
    /// that would do so (someone pushed to the branch after the catch-up)
    /// stops with [`ContributorMoved`], so the next round catches up. When
    /// there is no lease, it forces over the tip it just fetched, which the
    /// foreign check has shown holds nothing the daemon would lose. A stacked
    /// ticket is the exception: its branch is the daemon's alone, so it forces
    /// over the current tip rather than take a push to it in.
    pub(super) async fn push_branch(&mut self, target: &Target, branch: &str) -> Result<()> {
        let worktree = self.worktree()?;
        // Fetch the tip, not just `ls-remote` it, so a commit pushed after the
        // catch-up is a local object: `foreign` can then raise
        // [`ContributorMoved`] rather than fail on `fatal: bad object`.
        match self.svc.workspace.fetch_pushed(&worktree, branch).await? {
            Some(tip) if !self.svc.workspace.contains(&worktree, &tip).await? => {
                self.force_push_rewritten(target, branch, &tip).await?;
            }
            _ => self.svc.workspace.push(&worktree, target, branch).await?,
        }
        self.ticket.lease = None;
        // Remember the commit now on the branch, so a later catch-up tells
        // commits someone else pushed apart from the daemon's own work.
        self.ticket.remote_seen = Some(self.svc.workspace.head(&worktree).await?);
        self.save()
    }

    /// Force-push a branch the agent rewrote, over the lease. Stop with
    /// [`ContributorMoved`] rather than push over commits someone else pushed
    /// after the catch-up, and expect the commit the daemon last saw when
    /// there is no lease, not the current remote tip.
    async fn force_push_rewritten(
        &mut self,
        target: &Target,
        branch: &str,
        tip: &str,
    ) -> Result<()> {
        let worktree = self.worktree()?;
        let expected = self.force_lease(&worktree, tip).await?;
        self.log("pushing the rebased branch");
        if let Err(e) = self
            .svc
            .workspace
            .force_push(&worktree, target, branch, &expected)
            .await
        {
            // Clear the stale lease so the next retry does not reuse it: it
            // then falls back to the commit the daemon last saw (`remote_seen`),
            // or to the branch's current tip for a stacked ticket.
            self.ticket.lease = None;
            self.save()?;
            return Err(e);
        }
        Ok(())
    }

    /// The commit `--force-with-lease` expects on the branch, or
    /// [`ContributorMoved`] when someone pushed commits the daemon has not
    /// taken in. Once the foreign check has passed, the fetched `tip` holds
    /// nothing the daemon would lose, so it is a safe lease when none was
    /// recorded; it still guards the gap between the fetch and the push.
    async fn force_lease(&self, worktree: &std::path::Path, tip: &str) -> Result<String> {
        // A stacked ticket's branch is the daemon's alone: `catch_up` skips it
        // and `freshen` rewrites it with `--onto`, so it never takes someone
        // else's commits in and never raises `ContributorMoved`. After a
        // rejected lease the daemon forces over the branch's current tip, read
        // fresh each retry, rather than expecting a remembered commit a push
        // during the round made stale and never recovering from it.
        if self.ticket.stacked_on_own_branch() {
            return Ok(self.ticket.lease.clone().unwrap_or_else(|| tip.to_owned()));
        }
        // What the daemon last knew was on the branch: the commit it
        // remembered, or the lease when that is not kept yet.
        let seen = self
            .ticket
            .remote_seen
            .clone()
            .or_else(|| self.ticket.lease.clone());
        if self
            .svc
            .workspace
            .foreign(worktree, tip, seen.as_deref())
            .await?
            > 0
        {
            return Err(super::ContributorMoved.into());
        }
        // Prefer the recorded lease; fall back to the fetched tip, not to
        // `remote_seen`, so a retry after someone moved the branch back during
        // the round (the tip carries nothing new, but is not `remote_seen`
        // either) is not stuck expecting a commit no longer on the branch.
        Ok(self.ticket.lease.clone().unwrap_or_else(|| tip.to_owned()))
    }

    /// With `review.resolve_threads` on, sort the round's items: a line
    /// comment the agent left unanswered is offered once more (kept in
    /// `unanswered_feedback`) instead of being marked handled, until it is
    /// answered or skipped a second time. On that second skip it is handled,
    /// so a stubborn item can neither loop nor use up `max_rounds`. Everything
    /// else — an answered item, a non-`LineComment`, or a line comment with no
    /// thread to resolve — is handled at once.
    ///
    /// A line comment skipped in a thread that is resolved is handled and
    /// recorded at once, not offered again: `sort` drops a comment whose
    /// thread is resolved, so offering it once more would only make it vanish on
    /// the next poll with nothing to tell the operator. "Resolved" covers a
    /// thread that was already resolved when the item was offered (a reviewer's
    /// follow-up in a thread Amaru resolved) and a thread this round resolves by
    /// answering a sibling comment in it (`resolving_threads`).
    ///
    /// Returns the ids skipped a second time (and those skipped in a resolved
    /// thread), for the caller to record with the save (one `FEEDBACK_LEFT_OPEN`
    /// event, written atomically with the ticket and attached to the workflow
    /// step).
    fn answer_round(&mut self, round: &ReviewRound) -> Vec<String> {
        let answered = |item: &Feedback| round.replies.iter().any(|r| r.thread_id == item.id);
        let resolving = resolving_threads(round);
        let mut handled = Vec::new();
        let mut left_open = Vec::new();
        let mut offered_again = Vec::new();
        for item in &round.feedback {
            let open_line_comment = item.kind == FeedbackKind::LineComment
                && item.thread_node_id.is_some()
                && !answered(item);
            // A thread already resolved, or that this round resolves by answering
            // a sibling, counts as resolved: a skipped comment in it is dropped.
            let resolved = item.thread_resolved
                || item
                    .thread_node_id
                    .as_deref()
                    .is_some_and(|t| resolving.contains(&t));
            if !open_line_comment {
                handled.push(item.id.clone());
            } else if self.ticket.unanswered_feedback.contains(&item.id) || resolved {
                // Skipped twice, or skipped in a resolved thread: record it now.
                handled.push(item.id.clone());
                left_open.push(item.id.clone());
            } else {
                offered_again.push(item.id.clone());
            }
        }
        self.ticket
            .unanswered_feedback
            .retain(|id| !handled.contains(id));
        self.ticket.unanswered_feedback.extend(offered_again);
        self.ticket.handled_feedback.extend(handled);
        left_open
    }

    /// Answer the review round that was just pushed, and mark its feedback
    /// handled. The round is cleared first: a failure to answer must not
    /// make the agent address the same feedback again. With
    /// `review.resolve_threads` on, a line comment the agent left unanswered
    /// is offered once more instead of being handled (see `answer_round`).
    /// `own` is the ticket's pull request, and `pr` the forge's view of it.
    /// `described` says whether the pull request's description shows the
    /// change as it is now (`update_description`).
    pub(super) async fn answer_review(
        &mut self,
        (own, pr): (&PrRef, &PullRequest),
        described: bool,
    ) -> Result<()> {
        let Some(round) = self.ticket.review.take() else {
            return Ok(());
        };
        let left_open = if self.project.review.resolve_threads {
            self.answer_round(&round)
        } else {
            // The setting is off: handle every item, and drop any ids left in
            // `unanswered_feedback` from when it was on, so the thread filter in
            // `sort` and the `max_rounds` exemption do not act on stale
            // ids (keeping `round_counts`'s invariant true).
            self.ticket.unanswered_feedback.clear();
            self.ticket
                .handled_feedback
                .extend(round.feedback.iter().map(|f| f.id.clone()));
            Vec::new()
        };
        self.ticket.addressing_feedback.clear();
        self.record_round(&left_open)?;
        self.post_replies(own, &round).await?;
        self.post_feedback_note((own, pr), &round, described)
            .await?;
        if self.project.review.rerequest {
            self.rerequest((own, pr), &round).await;
        }
        Ok(())
    }

    /// Post the "Amaru addressed the latest feedback" note on the pull request,
    /// with the decisions the agent made in this round and a line when the
    /// checks were skipped. When the description is up to date it has the
    /// summary of the change, so the note links to it instead of repeating it;
    /// otherwise, or when the round changed nothing and so is not in the
    /// description, the note carries the agent's summary. It names the commit the
    /// round pushed, so that two rounds do not leave the same note.
    async fn post_feedback_note(
        &self,
        (own, pr): (&PrRef, &PullRequest),
        round: &ReviewRound,
        described: bool,
    ) -> Result<()> {
        let skipped = if self.ticket.checks_skipped_by.is_some() {
            "\n\nThe person who runs Amaru skipped the project checks for this change."
        } else {
            ""
        };
        let decisions = round_decisions(&round.assumptions);
        let what = self.round_summary(pr, round, described);
        let head = self.head().await?;
        let commit = head.get(..7).unwrap_or(&head);
        let note = format!(
            "{} in {commit}{what}{decisions}{skipped}",
            crate::forge::notice::ADDRESSED
        );
        // On the pull request, through the forge: the ticket source would read
        // the number as one of its own issues (in Jira, or the `tickets_from`
        // repository).
        let note = self
            .svc
            .redact_outgoing(&self.ticket, "pull request comment", &note)?;
        self.svc
            .forge
            .comment_on_pr(&own.repo, own.number, &note)
            .await
    }

    /// What the note says the round did: a link to the description when it
    /// is up to date (`described`) and shows this round's summary, otherwise
    /// the round's summary itself. A round that changed nothing left the
    /// summary of the change as it was: what it did is in its own summary
    /// only. The round's summary, not `Ticket::summary`: a check fix or a
    /// rebase turn between the round and the push overwrote that. A round
    /// from before the round kept its summary falls back on it.
    fn round_summary(&self, pr: &PullRequest, round: &ReviewRound, described: bool) -> String {
        let t = &self.ticket;
        let own = round.summary.as_ref().or(t.summary.as_ref());
        let shown = t.impl_data().and_then(|d| d.described.as_ref());
        if described && shown.is_none_or(|s| Some(s) == own) {
            format!(
                ". The [description]({}) says what the change does now.",
                pr.url
            )
        } else {
            let summary = own.cloned().unwrap_or_default();
            format!(":\n\n{summary}")
        }
    }

    /// Re-request a review from each person whose review feedback the agent
    /// addressed in this round, so the pull request comes back into their
    /// review queue. Best-effort, like `acknowledge` and `resolve_thread`: a
    /// refused or failed request logs a line and records
    /// `REVIEW_REREQUEST_SKIPPED`, and the ticket goes on. Requesting needs
    /// triage access: an account known to lack it makes no call, since the
    /// project's access check says so, once (`access::check`). One call per round, only when there is a login.
    async fn rerequest(&self, (own, pr): (&PrRef, &PullRequest), round: &ReviewRound) {
        let bot = self.svc.settings.daemon.bot_login.as_deref();
        let logins = rerequest_logins(round, bot, &pr.author);
        if logins.is_empty() {
            return;
        }
        let repo = &own.repo;
        if self.svc.below_triage(repo).await {
            return;
        }
        match self
            .svc
            .forge
            .request_review(&own.repo, own.number, &logins)
            .await
        {
            Ok(()) => self.note_event("REVIEW_REREQUESTED", &json!({ "reviewers": logins })),
            Err(e) => {
                self.svc.rights.doubt(repo);
                let error = format!("{e:#}");
                self.log(&format!("cannot re-request a review: {error}"));
                self.note_event(
                    "REVIEW_REREQUEST_SKIPPED",
                    &json!({ "reviewers": logins, "error": error }),
                );
            }
        }
    }

    /// Save the ticket after a round, recording the items left open with it (a
    /// line comment skipped a second time, or skipped in a resolved thread):
    /// `save_with_event` writes the `FEEDBACK_LEFT_OPEN` event and the ticket in
    /// one transaction (a failed save writes neither), attached to the workflow
    /// run and step the job runs under, when one does.
    fn record_round(&mut self, left_open: &[String]) -> Result<()> {
        if left_open.is_empty() {
            return self.save();
        }
        let run = self.step.map(|(run, step)| (run, Some(step)));
        self.svc.store.save_with_event(
            &mut self.ticket,
            run,
            "FEEDBACK_LEFT_OPEN",
            &json!({ "feedback": left_open }),
        )
    }

    /// Reply to each item the agent addressed, and resolve its review thread.
    /// Resolving happens only for a line comment the agent confirmed it
    /// handled, and is best-effort: a failure is logged but does not stop the
    /// ticket. An item with no matching reply is left untouched: the agent did
    /// not handle it, so its thread stays open. With `review.resolve_threads`
    /// on, such an item is offered again by `answer_round` rather than handled.
    async fn post_replies(&self, own: &PrRef, round: &ReviewRound) -> Result<()> {
        for item in &round.feedback {
            let Some(reply) = round.replies.iter().find(|r| r.thread_id == item.id) else {
                continue;
            };
            let on = reply_target(&self.ticket, own, item)?;
            let body = self
                .svc
                .redact_outgoing(&self.ticket, "pull request reply", &reply.body)?;
            self::reply(self.svc, &on.repo, on.number, item, &body).await?;
            if item.kind == FeedbackKind::LineComment
                && let Some(thread_id) = &item.thread_node_id
                && let Err(e) = self.svc.forge.resolve_thread(thread_id).await
            {
                self.log(&format!("cannot resolve thread {}: {e:#}", item.id));
            }
        }
        Ok(())
    }
}

/// The pull request a reply to `item` goes to: the ticket's own, or for
/// feedback carried over from the pull request a takeover supersedes
/// (`on_pr`), that one. Feedback from what is now the ticket's own pull
/// request, as after a takeover went back to babysitting the original,
/// belongs there.
fn reply_target(ticket: &Ticket, own: &PrRef, item: &Feedback) -> Result<PrRef> {
    let Some(on) = item.on_pr.filter(|n| *n != own.number) else {
        return Ok(own.clone());
    };
    ticket
        .superseded_pr()
        .filter(|s| s.number == on)
        .with_context(|| {
            format!("feedback from pull request #{on}, which the ticket does not supersede")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::Reply;

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::UNIX_EPOCH + chrono::Duration::minutes(minutes)
    }

    const PERIOD: chrono::Duration = chrono::Duration::minutes(10);

    /// No verdict came since the last poll.
    const SAME: (Option<usize>, usize) = (Some(0), 0);

    fn waiting() -> Ticket {
        let mut ticket = Ticket::new(
            1,
            "me/app".into(),
            7,
            "t".into(),
            crate::ticket::Origin::Manual,
        );
        ticket.state = State::AwaitingReview;
        ticket
    }

    fn comments(ids: &[&str]) -> Vec<Feedback> {
        let line = |id: &&str| item(id, FeedbackKind::LineComment, "me", false);
        ids.iter().map(line).collect()
    }

    fn waits(until: i64, new: &[&str]) -> Hold {
        Hold::Wait {
            until: at(until),
            new: new.iter().map(|&n| n.to_owned()).collect(),
        }
    }

    /// Each comment restarts the wait; one more poll with nothing new keeps it,
    /// and the round starts once none came for the quiet period.
    #[test]
    fn each_comment_restarts_the_wait() {
        let mut ticket = waiting();
        let one = comments(&["line-1"]);
        assert_eq!(
            hold(&mut ticket, &one, SAME, PERIOD, at(0)),
            waits(10, &["line-1"])
        );
        assert_eq!(hold(&mut ticket, &one, SAME, PERIOD, at(5)), waits(10, &[]));
        let two = comments(&["line-1", "line-2"]);
        assert_eq!(
            hold(&mut ticket, &two, SAME, PERIOD, at(6)),
            waits(16, &["line-2"])
        );
        let wait = ticket.review_quiet.wait.clone().unwrap();
        assert_eq!((wait.since, wait.last), (at(0), at(6)));
        assert_eq!(wait.seen, ["line-1", "line-2"]);
        assert_eq!(hold(&mut ticket, &two, SAME, PERIOD, at(16)), Hold::Start);
    }

    /// A reviewer who never stops gets the round an hour after the first comment.
    #[test]
    fn the_upper_limit_ends_the_wait() {
        let mut ticket = waiting();
        let mut ids = Vec::new();
        for minute in (0..60).step_by(9) {
            ids.push(format!("line-{minute}"));
            let all: Vec<&str> = ids.iter().map(String::as_str).collect();
            let hold = hold(&mut ticket, &comments(&all), SAME, PERIOD, at(minute));
            assert!(matches!(hold, Hold::Wait { .. }), "{minute}: {hold:?}");
        }
        ids.push("line-60".into());
        let all: Vec<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(
            hold(&mut ticket, &comments(&all), SAME, PERIOD, at(60)),
            Hold::Start
        );
    }

    /// A review that approves or asks for changes, as feedback or as one more
    /// verdict on the pull request (an approval with no text), starts the round.
    #[test]
    fn a_submitted_verdict_does_not_wait() {
        let mut ticket = waiting();
        let mut review = item("review-1", FeedbackKind::Review, "me", false);
        review.review = Some(ReviewState::ChangesRequested);
        assert_eq!(
            hold(&mut ticket, &[review], SAME, PERIOD, at(0)),
            Hold::Start
        );

        let mut ticket = waiting();
        let one = comments(&["line-1"]);
        assert!(matches!(
            hold(&mut ticket, &one, (Some(1), 1), PERIOD, at(0)),
            Hold::Wait { .. }
        ));
        assert!(matches!(
            hold(&mut ticket, &one, (Some(1), 1), PERIOD, at(1)),
            Hold::Wait { .. }
        ));
        assert_eq!(
            hold(&mut ticket, &one, (Some(1), 2), PERIOD, at(2)),
            Hold::Start
        );
        assert_eq!(ticket.review_quiet.wait, None);
    }

    /// An approval first seen in the same poll as the comment is one more
    /// verdict than at the last poll: the round does not wait.
    #[test]
    fn a_verdict_seen_with_the_comments_does_not_wait() {
        let mut ticket = waiting();
        let one = comments(&["line-1"]);
        assert_eq!(
            hold(&mut ticket, &one, (Some(0), 1), PERIOD, at(0)),
            Hold::Start
        );
        assert_eq!(ticket.review_quiet.wait, None);
        // Without a count from an earlier poll, the current one is the baseline.
        assert!(matches!(
            hold(&mut ticket, &one, (None, 1), PERIOD, at(0)),
            Hold::Wait { .. }
        ));
    }

    /// Feedback a round already had, or left unanswered to offer it again, is
    /// not newly written: it starts no wait.
    #[test]
    fn feedback_a_round_had_does_not_wait() {
        let mut ticket = waiting();
        ticket.review_quiet.offered = vec!["line-1".into()];
        ticket.unanswered_feedback = vec!["line-2".into()];
        let had = comments(&["line-1", "line-2"]);
        assert_eq!(hold(&mut ticket, &had, SAME, PERIOD, at(0)), Hold::Start);
        let more = comments(&["line-1", "line-3"]);
        assert_eq!(
            hold(&mut ticket, &more, SAME, PERIOD, at(0)),
            waits(10, &["line-3"])
        );
    }

    /// A note of a dismissed review or an approval that a person asked to fix
    /// starts the round at once.
    #[test]
    fn a_note_a_person_asked_to_fix_does_not_wait() {
        for state in [ReviewState::Dismissed, ReviewState::Approved] {
            let mut ticket = waiting();
            let mut note = item("review-1", FeedbackKind::Review, "me", false);
            note.review = Some(state);
            let all = [comments(&["line-1"]), vec![note]].concat();
            assert_eq!(hold(&mut ticket, &all, SAME, PERIOD, at(0)), Hold::Start);
        }
    }

    /// A review that only comments waits like a single comment.
    #[test]
    fn a_review_that_decides_nothing_waits() {
        let mut ticket = waiting();
        let mut review = item("review-1", FeedbackKind::Review, "me", false);
        review.review = Some(ReviewState::Commented);
        assert_eq!(
            hold(&mut ticket, &[review], SAME, PERIOD, at(0)),
            waits(10, &["review-1"])
        );
    }

    /// A failed check or a conflict starts the round at once, with the comments
    /// that waited.
    #[test]
    fn a_failed_check_does_not_wait() {
        let check = item("check-1", FeedbackKind::FailedCheck, "ci", false);
        let mut ticket = waiting();
        assert_eq!(
            hold(
                &mut ticket,
                std::slice::from_ref(&check),
                SAME,
                PERIOD,
                at(0)
            ),
            Hold::Start
        );
        let mut ticket = waiting();
        let mut all = comments(&["line-1"]);
        assert!(matches!(
            hold(&mut ticket, &all, SAME, PERIOD, at(0)),
            Hold::Wait { .. }
        ));
        all.push(check);
        assert_eq!(hold(&mut ticket, &all, SAME, PERIOD, at(1)), Hold::Start);
        let conflict = item("conflict-abc", FeedbackKind::Conflict, "amaru", false);
        let mut ticket = waiting();
        assert_eq!(
            hold(&mut ticket, &[conflict], SAME, PERIOD, at(0)),
            Hold::Start
        );
    }

    /// `quiet_period: 0` starts at the first comment, and feedback that only
    /// shrank since the last attempt starts at once, as before.
    #[test]
    fn no_period_and_shrunk_feedback_do_not_wait() {
        let mut ticket = waiting();
        let one = comments(&["line-1"]);
        assert_eq!(
            hold(&mut ticket, &one, SAME, chrono::Duration::zero(), at(0)),
            Hold::Start
        );
        ticket.addressing_feedback = vec!["line-1".into(), "line-2".into()];
        assert_eq!(hold(&mut ticket, &one, SAME, PERIOD, at(0)), Hold::Start);
        assert_eq!(ticket.review_quiet.wait, None);
    }

    /// A wait whose comments are all gone ends: the next comment starts a
    /// wait of its own, from when it is seen. One comment still pending keeps
    /// the wait, and only it.
    #[test]
    fn a_wait_whose_comments_are_gone_starts_again() {
        let mut ticket = waiting();
        let two = comments(&["line-1", "line-2"]);
        hold(&mut ticket, &two, SAME, PERIOD, at(0));
        let one = comments(&["line-2", "line-3"]);
        assert_eq!(
            hold(&mut ticket, &one, SAME, PERIOD, at(5)),
            waits(15, &["line-3"])
        );
        assert_eq!(
            ticket.review_quiet.wait.as_ref().unwrap().seen,
            ["line-2", "line-3"]
        );
        let later = comments(&["line-9"]);
        assert_eq!(
            hold(&mut ticket, &later, SAME, PERIOD, at(90)),
            waits(100, &["line-9"])
        );
        let wait = ticket.review_quiet.wait.clone().unwrap();
        assert_eq!((wait.since, wait.last), (at(90), at(90)));
    }

    /// The page names when the round starts, only while the ticket waits for
    /// review.
    #[test]
    fn the_page_says_until_when_the_round_waits() {
        let mut project: ProjectSettings =
            serde_yaml::from_str("repo: me/app\nagent: claude\n").unwrap();
        project.review.quiet_period = crate::settings::Span::secs(600);
        let mut ticket = waiting();
        assert_eq!(waits_for_reviewers(&project, &ticket), None);
        hold(&mut ticket, &comments(&["line-1"]), SAME, PERIOD, at(0));
        assert_eq!(waits_for_reviewers(&project, &ticket), Some(at(10)));
        ticket.state = State::Blocked;
        assert_eq!(waits_for_reviewers(&project, &ticket), None);
    }

    fn item(id: &str, kind: FeedbackKind, author: &str, is_bot: bool) -> Feedback {
        Feedback {
            id: id.into(),
            kind,
            author: author.into(),
            author_is_bot: is_bot,
            body: String::new(),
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

    /// A reply goes to the ticket's own pull request, or to the superseded
    /// one for feedback carried over from it; never to another number.
    #[test]
    fn replies_go_to_the_pull_request_the_feedback_came_from() {
        let mut ticket = Ticket::new(
            1,
            "me/app".into(),
            7,
            "t".into(),
            crate::ticket::Origin::Adopted,
        );
        ticket.impl_data_mut_or_err().unwrap().supersedes = Some(50);
        ticket.work_on_pull(100);
        let own = ticket.pr().unwrap();
        let mut feedback = item("c1", FeedbackKind::Comment, "rev", false);
        assert_eq!(reply_target(&ticket, &own, &feedback).unwrap(), own);
        feedback.on_pr = Some(50);
        assert_eq!(
            reply_target(&ticket, &own, &feedback).unwrap(),
            PrRef {
                repo: "me/app".into(),
                number: 50
            }
        );
        feedback.on_pr = Some(60);
        assert!(reply_target(&ticket, &own, &feedback).is_err());
    }

    #[test]
    fn replies_from_the_own_pull_request_go_there_after_a_takeover_ends() {
        let mut ticket = Ticket::new(
            1,
            "me/app".into(),
            7,
            "t".into(),
            crate::ticket::Origin::Adopted,
        );
        ticket.work_on_pull(50);
        let own = ticket.pr().unwrap();
        let mut feedback = item("c1", FeedbackKind::Comment, "rev", false);
        feedback.on_pr = Some(50);
        assert_eq!(reply_target(&ticket, &own, &feedback).unwrap(), own);
    }

    fn round(feedback: Vec<Feedback>, replied: &[&str]) -> ReviewRound {
        ReviewRound {
            feedback,
            replies: replied
                .iter()
                .map(|id| Reply {
                    thread_id: (*id).into(),
                    body: "ok".into(),
                })
                .collect(),
            assumptions: Vec::new(),
            ..ReviewRound::default()
        }
    }

    #[test]
    fn a_pull_request_on_the_base_of_an_integration_ticket_has_no_conflict_to_rebase() {
        let pr = PullRequest {
            number: 7,
            url: String::new(),
            open: true,
            merged: false,
            author: String::new(),
            head_sha: "abc".into(),
            head_ref: String::new(),
            base_ref: String::new(),
            head_repo: String::new(),
            maintainer_can_modify: false,
            mergeable: Some(false),
            updated_at: String::new(),
            review_comments: 0,
            requested_reviewers: Vec::new(),
            body: String::new(),
        };
        let mut ticket = Ticket::default();
        ticket.branch = Some("b".into());
        ticket.base = Some("b-base".into());
        ticket.stacked_on = vec![1, 2];
        assert!(
            conflict(&ticket, "main", &pr).is_some(),
            "its own pull request"
        );
        ticket.set_pr_target(crate::ticket::PrTarget::Base);
        assert!(conflict(&ticket, "main", &pr).is_none());
    }

    #[test]
    fn requests_each_answered_human_reviewer_once() {
        // A review and a line comment from the same reviewer, both answered, in
        // two spellings: one login, the first spelling kept.
        let feedback = vec![
            item("review-1", FeedbackKind::Review, "Alice", false),
            item("line-2", FeedbackKind::LineComment, "alice", false),
        ];
        let logins = rerequest_logins(
            &round(feedback, &["review-1", "line-2"]),
            Some("bot"),
            "pr-author",
        );
        assert_eq!(logins, ["Alice"]);
    }

    #[test]
    fn skips_unanswered_feedback() {
        let feedback = vec![item("review-1", FeedbackKind::Review, "me", false)];
        assert!(rerequest_logins(&round(feedback, &[]), Some("bot"), "pr-author").is_empty());
    }

    #[test]
    fn skips_comments_checks_and_conflicts() {
        let feedback = vec![
            item("comment-1", FeedbackKind::Comment, "talker", false),
            item("check-2", FeedbackKind::FailedCheck, "ci", false),
            item("conflict-3", FeedbackKind::Conflict, "amaru", false),
        ];
        let replied = ["comment-1", "check-2", "conflict-3"];
        assert!(rerequest_logins(&round(feedback, &replied), Some("bot"), "pr-author").is_empty());
    }

    #[test]
    fn skips_the_bot_the_author_and_bot_accounts() {
        let feedback = vec![
            item("review-1", FeedbackKind::Review, "Bot", false),
            item("review-2", FeedbackKind::Review, "Pr-Author", false),
            item("review-3", FeedbackKind::Review, "coderabbitai[bot]", true),
            item("review-4", FeedbackKind::Review, "", false),
        ];
        let replied = ["review-1", "review-2", "review-3", "review-4"];
        assert!(rerequest_logins(&round(feedback, &replied), Some("bot"), "pr-author").is_empty());
    }

    #[test]
    fn says_what_the_rounds_were_spent_on() {
        let review = json!({ "kinds": ["review"] });
        let both = json!({ "kinds": ["review", "check"] });
        // Only the last `rounds` events: an older one is from before an unblock.
        let old = json!({ "kinds": ["conflict"] });
        let said = spent_by_kind(2, &[old, review.clone(), both.clone()]);
        assert_eq!(said, ": 2 with review comments, 1 with failing checks");
        // Rounds counted before the events were kept.
        let said = spent_by_kind(3, &[both]);
        assert_eq!(
            said,
            ": 1 with review comments, 1 with failing checks, 2 not recorded"
        );
        assert_eq!(spent_by_kind(0, &[review]), "");
    }

    #[test]
    fn keeps_the_author_when_it_is_unknown() {
        // With no known author (empty), the author filter does not drop anyone.
        let feedback = vec![item("review-1", FeedbackKind::Review, "me", false)];
        let logins = rerequest_logins(&round(feedback, &["review-1"]), Some("bot"), "");
        assert_eq!(logins, ["me"]);
    }
}
