//! Keeping unfinished tickets in step with GitHub and with the operator.

use super::{Scheduler, has_label, lock, log};
use crate::ticket::KindIn;
use crate::{
    changes::Notice,
    db::{CommentCursor, Note},
    forge::IssueComment,
    lifecycle::{
        BLOCKED_LABEL, ReviewEnd, Services, drop_integration, drop_unused_integration, end_review,
        end_with_pull, ended_pull, finish, go_on, is_bot_notice, keep_last_notes, label_blocked,
        poll_build, poll_review_with, refresh_decision, resume_run, stack_conflict_holds,
        try_label, unblock, unblocked_event, waiting_for, waits_on_page,
    },
    settings::Retention,
    ticket::{Kind, State, Ticket},
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

/// Save a ticket whose issue was closed without a merge as cancelled.
fn cancel_closed(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    let from = std::mem::replace(&mut ticket.state, State::Cancelled);
    log(&format!("{} was closed; cancelled", ticket.reference()));
    let to = serde_json::json!({ "from": from, "to": State::Cancelled, "why": "closed" });
    svc.store
        .save_with(ticket, Some(&Note::of("STATE", &to)), |t| {
            end_review(svc, t, ReviewEnd::Closed)
        })
}

impl Scheduler {
    /// Keep an unfinished ticket in step with its issue or pull request.
    pub(super) async fn maintain(&self, mut ticket: Ticket) -> Result<()> {
        // A job that ended its ticket asks for one more round.
        if ticket.state.is_terminal() {
            return Ok(());
        }
        if self.is_running(ticket.id) {
            self.forward_stop(&ticket)?;
            return Box::pin(self.stop_with_pull(ticket.id)).await;
        }
        if ticket.is_discussion() {
            return Box::pin(self.maintain_discussion(ticket)).await;
        }
        if ticket.origin == crate::ticket::Origin::Adopted || ticket.number_is_pr() {
            return Box::pin(self.maintain_adopted(ticket)).await;
        }
        if ticket.backport_to().is_some() {
            // The pull request it repeats is over, has no label of Amaru's and waits
            // for nothing: there is no news to read there.
            let nothing = crate::forge::Issue::default();
            return Box::pin(self.maintain_states(&mut ticket, &nothing)).await;
        }
        let issue = self.svc().issue_of(&ticket).await?;
        if !issue.open && !self.tests_elsewhere(&ticket) {
            return Box::pin(self.closed(ticket)).await;
        }
        Box::pin(self.maintain_states(&mut ticket, &issue)).await
    }

    async fn maintain_states(
        &self,
        ticket: &mut Ticket,
        issue: &crate::forge::Issue,
    ) -> Result<()> {
        match ticket.state {
            // Only a choice of mode lets it go on (`actions::claim`): going
            // on without one would only ask again.
            State::Blocked if ticket.awaiting_mode().is_some() => {
                self.clean_up(ticket.clone()).await
            }
            State::Blocked if self.answered(ticket).await? => Ok(()),
            State::Blocked
                if ticket.labels.iter().any(|l| l == BLOCKED_LABEL)
                    && !has_label(issue, BLOCKED_LABEL) =>
            {
                self.label_removed(ticket.clone()).await
            }
            State::Blocked => Box::pin(self.stays_blocked(ticket.clone())).await,
            // A failed build depends on no issue: it waits for its second try.
            State::Waiting if ticket.kind == Kind::Build => {
                Box::pin(poll_build(&self.svc(), ticket.clone())).await
            }
            State::Waiting => self.wake(ticket.clone(), &issue.blocked_by).await,
            State::AwaitingReview if self.has_guidance(ticket)? => {
                self.take_guidance(ticket.clone())
            }
            State::AwaitingReview => {
                // The issue just read gives the dependencies a ticket on an
                // integration branch follows, at no extra forge call.
                self.reviewed(ticket, Some(issue.blocked_by.as_slice()))
                    .await?;
                Ok(())
            }
            _ => Box::pin(self.at_work(ticket)).await,
        }
    }

    /// A ticket whose job is not running: its pull request may have merged or
    /// been closed, or a person said something new.
    async fn at_work(&self, ticket: &mut Ticket) -> Result<()> {
        match ended_pull(&self.svc(), ticket).await? {
            Some(pr) => end_with_pull(&self.svc(), ticket, &pr).await,
            None => self.hear(ticket).await,
        }
    }

    /// Stop the job of a ticket whose pull request merged or was closed: the
    /// job ends the ticket. One that still waits for its worker slot ends here,
    /// and leaves the queue.
    async fn stop_with_pull(&self, id: i64) -> Result<()> {
        let svc = self.svc();
        let mut ticket = svc.store.get(id)?.context("ticket vanished")?;
        if !ticket.state.needs_slot() {
            return Ok(());
        }
        let Some(pr) = ended_pull(&svc, &ticket).await? else {
            return Ok(());
        };
        log(&format!(
            "{}: its pull request is not open any more",
            ticket.reference()
        ));
        if self.slots.queue().contains(&id) {
            end_with_pull(&svc, &mut ticket, &pr).await?;
        }
        if let Some(slot) = lock(&self.running).get(&id) {
            // The job may have finished in the meantime; nothing to stop then.
            let _ = slot.stop.send(true);
        }
        Ok(())
    }

    /// Poll the review of `ticket` with the services of where it runs, with
    /// a host given a short time to answer; `deps` are its issue's
    /// dependencies as just read, when there is an issue.
    async fn reviewed(&self, ticket: &Ticket, deps: Option<&[u64]>) -> Result<Ticket> {
        let svc = self.svc_for(ticket);
        let poll = Box::pin(poll_review_with(&svc, ticket.clone(), deps));
        self.quick(ticket, poll).await
    }

    /// The pull request an adopted ticket works on, as it is now. Its own
    /// function, so that the reference to it stays out of
    /// `maintain_adopted`'s stack frame.
    async fn adopted_pr(&self, ticket: &Ticket) -> Result<crate::forge::PullRequest> {
        // A pull request adopted by its number is the ticket's item.
        let (repo, number) = match (ticket.pr(), ticket.forge_item()) {
            (Some(pr), _) => (pr.repo, pr.number),
            (None, Some(item)) if ticket.number_is_pr() => (item.repo, item.number),
            _ => anyhow::bail!("{}: adopted without a pull request", ticket.reference()),
        };
        self.svc().forge.pr(&repo, number).await
    }

    async fn maintain_adopted(&self, ticket: Ticket) -> Result<()> {
        let pr = self.adopted_pr(&ticket).await?;
        if !pr.open {
            return Box::pin(self.closed(ticket)).await;
        }
        let label_removed = ticket.state == State::Blocked
            && ticket.labels.iter().any(|l| l == BLOCKED_LABEL)
            && !self.still_labelled(&ticket, BLOCKED_LABEL).await?;
        match ticket.state {
            State::Blocked if self.answered(&ticket).await? => Ok(()),
            State::Blocked if label_removed => self.label_removed(ticket).await,
            State::Blocked => Box::pin(self.stays_blocked(ticket)).await,
            State::AwaitingReview if self.has_guidance(&ticket)? => self.take_guidance(ticket),
            State::AwaitingReview => {
                self.reviewed(&ticket, None).await?;
                Ok(())
            }
            _ => Box::pin(self.hear(&ticket)).await,
        }
    }

    /// A person took the blocked label off: the ticket goes on, unless its
    /// workflow waits for an answer on the web page (an approval, a
    /// required form), which removing the label does not give. The label
    /// then goes back, and the comment that blocked it already says how to
    /// answer.
    async fn label_removed(&self, mut ticket: Ticket) -> Result<()> {
        let svc = self.svc();
        if waits_on_page(&svc, ticket.id)?.is_some() {
            try_label(&svc, &mut ticket, BLOCKED_LABEL).await;
            log(&format!(
                "{}: the workflow waits for an answer on the web page; blocked label put back",
                ticket.reference()
            ));
            return Ok(());
        }
        let unblocked = unblocked_event(&ticket, "label");
        unblock(&mut ticket);
        log(&format!("{} unblocked", ticket.reference()));
        go_on(&svc, &mut ticket, unblocked, |t| resume_run(&svc, t))
    }

    /// Whether the daemon stopped, or the store failed, between saving the
    /// ticket as blocked and saving that its item has the blocked label. A label
    /// that could not be added is recorded (`LABEL_SKIPPED`) and not tried again,
    /// unless its tracker could not be reached. One left out because the account
    /// may not label is not recorded: it goes on once the account may, and until
    /// then asking for it makes no call.
    fn label_cut_short(&self, ticket: &Ticket) -> Result<bool> {
        if ticket.labels.iter().any(|l| l == BLOCKED_LABEL) {
            return Ok(false);
        }
        let last = |kind| self.svc().store.last_event(ticket.id, kind);
        let Some(blocked) = last("STATE")? else {
            return Ok(false);
        };
        Ok(last("LABEL_SKIPPED")?
            .is_none_or(|skipped| skipped.id < blocked.id || skipped.payload["offline"] == true))
    }

    /// Keep the review decision of a blocked ticket up to date, and its worktree as
    /// long as the project says. Before that, label it when its label was cut
    /// short: without the label on record, a person who takes it off would not let
    /// the ticket go on. Whether the item got it before is not known, so one taken
    /// off since comes back.
    async fn stays_blocked(&self, mut ticket: Ticket) -> Result<()> {
        let svc = self.svc();
        if self.label_cut_short(&ticket)? && !label_blocked(&svc, &mut ticket).await? {
            // A person let it go on meanwhile.
            return Ok(());
        }
        refresh_decision(&svc, &mut ticket).await;
        self.clean_up(ticket).await
    }

    /// Keep a discussion in step with the operator. A discussion has no forge
    /// issue to poll and no pull request to review: its Discuss workflow run
    /// rests at `await_guidance` (shown as `AwaitingReview`). When the user
    /// sends a message, settle that step so the run loops back to the agent, and
    /// save the ticket in the state the run says (its agent step's, on a worker
    /// slot) in the same transaction, so the scheduler drives the reply.
    ///
    /// A discussion that rests after an error hears a message as any ticket
    /// does (`hear`, which makes no forge call for it: it has no item and no
    /// pull request), and a blocked one lets its worktree go after
    /// `workspace.keep_blocked`, as `clean_up` does for others.
    async fn maintain_discussion(&self, mut ticket: Ticket) -> Result<()> {
        match ticket.state {
            State::AwaitingReview => {}
            State::Blocked => return self.clean_up(ticket).await,
            s if s.needs_slot() => return self.hear(&ticket).await,
            _ => return Ok(()),
        }
        if !self.has_guidance(&ticket)? {
            return Ok(());
        }
        let svc = self.svc();
        let from = serde_json::json!({ "from": State::AwaitingReview });
        let mut idle = false;
        let saved = go_on(&svc, &mut ticket, ("STATE", from), |t| {
            idle = !crate::lifecycle::deliver_guidance(&svc, t.id)?;
            // Nothing waits for the message: write nothing, not even the event.
            anyhow::ensure!(!idle, "no step waits for a message");
            Ok(())
        });
        if idle {
            // The run is not at its `await_guidance` step (yet): the message
            // stays pending for its next turn, and a later poll tries again.
            return Ok(());
        }
        saved?;
        log(&format!(
            "{}: a message for the discussion",
            ticket.reference()
        ));
        Ok(())
    }

    /// Whether `label` is still on the item the ticket labels: its
    /// [`Ticket::forge_item`], as `try_label` writes it, whichever pull
    /// request the ticket tracks now. A pull request's labels come from the
    /// forge, since the ticket source only reads issues. A ticket without an
    /// item has no label to look for.
    async fn still_labelled(&self, ticket: &Ticket, label: &str) -> Result<bool> {
        let svc = self.svc();
        let Some(item) = ticket.forge_item() else {
            return Ok(false);
        };
        let labels = if item.pull {
            svc.forge.pr_labels(&item.repo, item.number).await?
        } else {
            svc.source.issue(&item.repo, item.number).await?.labels
        };
        Ok(labels.iter().any(|l| l.eq_ignore_ascii_case(label)))
    }

    /// Queue a waiting ticket again once what it waits for is there.
    async fn wake(&self, mut ticket: Ticket, blocked_by: &[u64]) -> Result<()> {
        let svc = self.svc();
        let project = svc
            .settings
            .project(&ticket.repo)
            .context("unknown project")?;
        let siblings = ticket.kind.siblings(project);
        let reason = waiting_for(&svc, project, &siblings, blocked_by).await?;
        if reason.is_some() {
            if reason != ticket.reason {
                ticket.reason = reason;
                let waiting = serde_json::json!({ "reason": ticket.reason });
                self.svc()
                    .store
                    .save_with_event(&mut ticket, None, "WAITING", &waiting)?;
            }
            return Ok(());
        }
        // Parents that conflict with each other: wait until one of their
        // branches moves, with no event for every poll. Git only.
        if stack_conflict_holds(&svc, project, &ticket, blocked_by).await? {
            return Ok(());
        }
        ticket.state = State::Queued;
        ticket.reason = None;
        log(&format!("{}: no longer waiting", ticket.reference()));
        let payload = serde_json::json!({ "from": State::Waiting, "to": State::Queued });
        self.svc()
            .store
            .save_with_event(&mut ticket, None, "STATE", &payload)
    }

    /// Resume a blocked ticket that one of the project's reviewers answered
    /// on its issue: their comments since it stopped, or since the newest
    /// one taken during this block (`Store::comment_cursor`), become
    /// guidance for the agent (`actions::guide_from_comment`, which keeps a ticket whose
    /// workflow waits for an answer on the web page blocked). Comments by
    /// anyone else, by the bot, the daemon's own comments (which start with
    /// "Amaru") and the notices of review bots are ignored. True when it took comments.
    async fn answered(&self, ticket: &Ticket) -> Result<bool> {
        let Some(blocked_at) = ticket.blocked_at.as_deref() else {
            return Ok(false);
        };
        let svc = self.svc();
        let project = svc
            .settings
            .project(&ticket.repo)
            .context("unknown project")?;
        let reviewers = &project.review.reviewers;
        let cursor = svc.store.comment_cursor(ticket.id, blocked_at)?;
        let replies = replies(&svc, ticket, reviewers, blocked_at, cursor.as_ref()).await?;
        let Some((by, text)) = guidance_of(&replies) else {
            return Ok(false);
        };
        let guided = crate::actions::guide_from_comment(&self.svc(), ticket.id, &text, &by).await?;
        log(&format!("{}: guidance from {by}", ticket.reference()));
        // The cursor moves only after the guidance is kept: if writing it
        // fails, the next poll takes the same comments again, which is
        // better than losing them.
        self.taken(&guided, blocked_at, cursor, &replies)?;
        Ok(true)
    }

    /// A ticket still blocked after its reviewers' comments became guidance
    /// (its workflow waits for an answer on the web page) reads only the
    /// comments after these at the next poll, so that it does not take them
    /// again. The cursor is kept apart from the ticket: the ticket row, its
    /// `blocked_at` (the worktree retention clock) and its version stay as
    /// they are, so a concurrent save of the ticket is not refused.
    fn taken(
        &self,
        guided: &Ticket,
        blocked_at: &str,
        cursor: Option<CommentCursor>,
        replies: &[IssueComment],
    ) -> Result<()> {
        if guided.state != State::Blocked {
            return Ok(());
        }
        let next = advance(cursor, replies)?;
        self.svc()
            .store
            .set_comment_cursor(guided.id, blocked_at, &next)
    }

    /// A closed issue ends its ticket. Merging a pull request that says
    /// "Closes #N" closes the issue too, often before the ticket sees the
    /// merge: the ticket is then done, not cancelled. A merge inside the fork
    /// takes nothing upstream, so it does not make a fork-first ticket done.
    async fn closed(&self, mut ticket: Ticket) -> Result<()> {
        let pr = match ticket.pr() {
            Some(own) => Some(self.svc().forge.pr(&own.repo, own.number).await?),
            None => None,
        };
        if let Some(pr) = merged_upstream(&ticket, pr.as_ref()) {
            keep_last_notes(&self.svc(), &ticket, pr).await;
            return self.merged_closed(ticket, &pr.head_sha).await;
        }
        let svc = self.svc();
        cancel_closed(&svc, &mut ticket)?;
        // Saved first, so the delete below never holds a stale copy. A pull
        // request closed with the issue is no longer a base GitHub would
        // close; an open one keeps its integration branch.
        let changed = if pr.is_some_and(|pr| !pr.open) {
            drop_integration(&svc, &mut ticket).await
        } else {
            drop_unused_integration(&svc, &mut ticket).await
        };
        if changed {
            svc.store.save(&mut ticket)?;
        }
        Ok(())
    }

    /// The issue closed because its pull request merged, at `head`: the
    /// ticket is done.
    async fn merged_closed(&self, mut ticket: Ticket, head: &str) -> Result<()> {
        let svc = self.svc_for(&ticket);
        let stale = ticket.clone();
        let finishing = Box::pin(finish(&svc, &mut ticket, head));
        self.quick(&stale, finishing).await?;
        log(&format!(
            "{}: pull request merged; done",
            ticket.reference()
        ));
        Ok(())
    }

    /// Tests written for another repository's issue or pull request
    /// outlive it: merging the pull request there closes it, and that is when
    /// the tests matter. Their own pull request ends them. An issue implemented
    /// here ends its ticket when it closes, like the project's own issues.
    fn tests_elsewhere(&self, ticket: &Ticket) -> bool {
        ticket.subject().external_repo().is_some()
            && self
                .svc()
                .settings
                .project(&ticket.repo)
                .is_some_and(|p| p.tests_for().is_some())
    }

    fn has_guidance(&self, ticket: &Ticket) -> Result<bool> {
        Ok(!self.svc().store.pending_guidance(ticket.id)?.is_empty())
    }

    /// Wake a ticket that waits for review because the operator has guidance
    /// for its agent: it runs the guidance turn and the checks, and pushes.
    fn take_guidance(&self, mut ticket: Ticket) -> Result<()> {
        log(&format!("{}: guidance for the agent", ticket.reference()));
        // The comments the round waited on are in the guidance round.
        ticket.review_quiet.wait = None;
        ticket.state = State::AddressingReview;
        let state = (
            "STATE",
            serde_json::json!({ "from": State::AwaitingReview }),
        );
        let svc = self.svc();
        go_on(&svc, &mut ticket, state, |t| {
            end_review(&svc, t, ReviewEnd::Changes)
        })
    }

    /// Stop a running ticket that was cancelled, whose agent has new
    /// guidance waiting, or whose checks the operator skipped: the scheduler
    /// then starts it again, guidance first.
    fn forward_stop(&self, ticket: &Ticket) -> Result<()> {
        let stored = self
            .svc()
            .store
            .get(ticket.id)?
            .context("ticket vanished")?;
        // Before the first agent turn there is nothing to interrupt: the
        // guidance goes into that turn's prompt.
        let early = matches!(stored.state, State::Queued | State::Preparing);
        // Only guidance that arrived after the ticket was dispatched is new:
        // guidance that existed before is what woke the ticket, and the
        // already-running job gives it to the agent (`Job::guide`).
        let dispatched_at = lock(&self.running)
            .get(&ticket.id)
            .map(|s| s.dispatched_at.clone());
        let guided = match dispatched_at {
            Some(at) if !early => self.svc().store.has_guidance_since(ticket.id, &at)?,
            _ => false,
        };
        // Checks the operator skipped stop at once; an agent turn does not.
        let skipped =
            stored.state == State::Checking && self.svc().store.wants_check_skip(ticket.id)?;
        if (stored.state == State::Cancelled || guided || skipped)
            && let Some(slot) = lock(&self.running).get(&ticket.id)
        {
            // The job may have finished in the meantime; nothing to stop then.
            let _ = slot.stop.send(true);
        }
        Ok(())
    }

    /// Whether the ticket has been blocked for longer than the retention.
    fn blocked_too_long(&self, ticket: &Ticket) -> Result<bool> {
        let svc = self.svc();
        let project = svc
            .settings
            .project(&ticket.repo)
            .context("unknown project")?;
        let Retention::For(keep) = project.workspace.keep_blocked else {
            return Ok(false);
        };
        let Some(since) = ticket.blocked_at.as_deref() else {
            return Ok(false);
        };
        let since: DateTime<Utc> = since.parse()?;
        let blocked = Utc::now().signed_duration_since(since);
        Ok(blocked.to_std().unwrap_or_default() >= keep)
    }

    /// Remove the worktree of a ticket blocked for longer than the retention.
    async fn clean_up(&self, mut ticket: Ticket) -> Result<()> {
        // A host that is away keeps its worktree until it is back.
        let svc = match self.svc().for_ticket(&ticket, crate::lifecycle::QUICK_WAIT) {
            Ok(svc) => svc,
            Err(e) if e.is::<crate::site::HostGone>() => return Ok(()),
            Err(e) => return Err(e),
        };
        if !self.blocked_too_long(&ticket)? {
            return Ok(());
        }
        if let Some(worktree) = ticket.worktree.take() {
            // Saved first: a save refused as a conflict, as when a job just
            // started on the ticket, leaves the worktree to the job.
            self.svc().store.save(&mut ticket)?;
            svc.workspace.remove(&ticket.repo, &worktree).await?;
            // The Disk page may still show the worktree from before the removal.
            self.svc().store.changes().publish(Notice::Worktrees);
            log(&format!(
                "{}: removed the blocked worktree",
                ticket.reference()
            ));
        }
        Ok(())
    }
}

/// What `reviewers` said on the ticket's item after `start`, or after the
/// `cursor` once some of it was taken (see `answers`).
pub(super) async fn replies(
    svc: &Services,
    ticket: &Ticket,
    reviewers: &[String],
    start: &str,
    cursor: Option<&CommentCursor>,
) -> Result<Vec<IssueComment>> {
    if reviewers.is_empty() {
        return Ok(Vec::new());
    }
    let Some(item) = ticket.forge_item() else {
        return Ok(Vec::new());
    };
    let since = cursor.map_or(start, |c| c.at.as_str());
    let comments = svc
        .items(&item)
        .comments_since(&item.repo, item.number, since)
        .await?;
    let bot = svc.settings.daemon.bot_login.as_deref();
    answers(comments, reviewers, bot, start, cursor)
}

/// Who gave the guidance the replies make, and its text: the replies one
/// after the other, cut to the size guidance may have.
pub(super) fn guidance_of(replies: &[IssueComment]) -> Option<(String, String)> {
    let first = replies.first()?;
    let by = format!("{} on the issue", first.author);
    let text: Vec<&str> = replies.iter().map(|c| c.body.trim()).collect();
    let text = cut(&text.join("\n\n"), crate::actions::MAX_GUIDANCE);
    Some((by, text))
}

/// The first `limit` bytes of `text`, cut on a character boundary.
fn cut(text: &str, limit: usize) -> String {
    let end = (0..=limit.min(text.len()))
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0);
    text[..end].to_owned()
}

/// The comments by one of `reviewers` not taken yet, leaving out the bot's,
/// the daemon's own (which start with "Amaru") and the notices of review bots,
/// which answer nothing: those made after the block (`blocked_at`), or, once
/// some were taken during it, after the cursor's time or at that time but not
/// among its ids.
fn answers(
    comments: Vec<IssueComment>,
    reviewers: &[String],
    bot: Option<&str>,
    blocked_at: &str,
    cursor: Option<&CommentCursor>,
) -> Result<Vec<IssueComment>> {
    let at: DateTime<Utc> = cursor.map_or(blocked_at, |c| c.at.as_str()).parse()?;
    let taken = cursor.map_or(&[][..], |c| c.ids.as_slice());
    Ok(comments
        .into_iter()
        .filter(|c| reviewers.iter().any(|r| r.eq_ignore_ascii_case(&c.author)))
        .filter(|c| bot.is_none_or(|b| !b.eq_ignore_ascii_case(&c.author)))
        .filter(|c| !c.body.trim_start().starts_with("Amaru ") && !is_bot_notice(c))
        .filter(|c| match c.created_at.parse::<DateTime<Utc>>() {
            Ok(t) => t > at || (t == at && cursor.is_some() && !taken.contains(&c.id)),
            Err(_) => false,
        })
        .collect())
}

/// The cursor after taking `replies`: their newest time, with the ids of
/// the replies made at that time, and those already taken at that time.
pub(super) fn advance(
    cursor: Option<CommentCursor>,
    replies: &[IssueComment],
) -> Result<CommentCursor> {
    let times = replies
        .iter()
        .map(|c| Ok((c.created_at.parse::<DateTime<Utc>>()?, c)))
        .collect::<Result<Vec<_>>>()?;
    let Some(&(newest, last)) = times.iter().max_by_key(|(t, _)| *t) else {
        return Ok(cursor.unwrap_or_default());
    };
    let same = |at: &str| at.parse::<DateTime<Utc>>().is_ok_and(|t| t == newest);
    let mut ids = cursor
        .filter(|c| same(&c.at))
        .map(|c| c.ids)
        .unwrap_or_default();
    for (t, c) in &times {
        if *t == newest && !ids.contains(&c.id) {
            ids.push(c.id.clone());
        }
    }
    Ok(CommentCursor {
        at: last.created_at.clone(),
        ids,
    })
}

/// The ticket's pull request when it merged upstream. A merge inside the fork
/// takes nothing upstream, so it does not count for a fork-first ticket.
fn merged_upstream<'a>(
    ticket: &Ticket,
    pr: Option<&'a crate::forge::PullRequest>,
) -> Option<&'a crate::forge::PullRequest> {
    pr.filter(|pr| pr.merged && !ticket.fork_first_unpromoted())
}
