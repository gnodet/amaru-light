//! Keeping unfinished tickets in step with GitHub and with the operator.

use super::{Scheduler, has_label, lock, log};
use crate::{
    db::CommentCursor,
    forge::{IssueComment, PullRequest},
    lifecycle::{
        BLOCKED_LABEL, drop_integration, drop_unused_integration, end_with_pull, ended_pull,
        finish, poll_review_with, stack_conflict_holds, sync_run, try_label, unblock, waiting_for,
        waits_on_page,
    },
    settings::Retention,
    ticket::{State, Ticket},
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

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
        if ticket.origin == crate::ticket::Origin::Adopted {
            return Box::pin(self.maintain_adopted(ticket)).await;
        }
        let item = ticket.forge_item().context("the ticket has no issue")?;
        let issue = self.svc().source.issue(&item.repo, item.number).await?;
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
            State::Blocked => self.clean_up(ticket.clone()).await,
            State::Waiting => self.wake(ticket.clone(), &issue.blocked_by).await,
            State::AwaitingReview if self.has_guidance(ticket)? => {
                self.take_guidance(ticket.clone())
            }
            State::AwaitingReview => {
                // The issue just read gives the dependencies a ticket on an
                // integration branch follows, at no extra forge call.
                let deps = Some(issue.blocked_by.as_slice());
                let t = self.reviewed(ticket, deps).await?;
                sync_run(&self.svc(), &t)
            }
            _ => Box::pin(self.at_work(ticket)).await,
        }
    }

    /// A ticket whose job is not running: its pull request may have merged or
    /// been closed.
    async fn at_work(&self, ticket: &mut Ticket) -> Result<()> {
        match ended_pull(&self.svc(), ticket).await? {
            Some(pr) => self.end_with(ticket, &pr).await,
            None => Ok(()),
        }
    }

    /// End a ticket no job works on with its pull request, with its host given
    /// a short time to answer.
    async fn end_with(&self, ticket: &mut Ticket, pr: &PullRequest) -> Result<()> {
        let svc = self.svc_for(ticket);
        let stale = ticket.clone();
        let ending = Box::pin(end_with_pull(&svc, ticket, pr));
        self.quick(&stale, ending).await
    }

    /// Stop the job of a ticket whose pull request merged or was closed: the
    /// job ends the ticket. One that still waits for its worker slot or its
    /// host ends here, and leaves the queue.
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
        let waits = lock(&self.running).get(&id).is_some_and(|s| !s.seated);
        let ended = if waits {
            self.end_with(&mut ticket, &pr).await
        } else {
            Ok(())
        };
        if let Some(slot) = lock(&self.running).get(&id) {
            // The job may have finished in the meantime; nothing to stop then.
            let _ = slot.stop.send(true);
        }
        ended
    }

    /// Poll the review of a ticket, with a host given a short time to answer.
    /// `blocked_by` are its issue's dependencies, when it was just read.
    async fn reviewed(&self, ticket: &Ticket, blocked_by: Option<&[u64]>) -> Result<Ticket> {
        let svc = self.svc_for(ticket);
        let poll = Box::pin(poll_review_with(&svc, ticket.clone(), blocked_by));
        self.quick(ticket, poll).await
    }

    async fn maintain_adopted(&self, ticket: Ticket) -> Result<()> {
        // A pull request adopted by its number is the ticket's item.
        let (repo, number) = match (ticket.pr(), ticket.forge_item()) {
            (Some(pr), _) => (pr.repo, pr.number),
            (None, Some(item)) if ticket.number_is_pr() => (item.repo, item.number),
            _ => anyhow::bail!("{}: adopted without a pull request", ticket.reference()),
        };
        let pr = self.svc().forge.pr(&repo, number).await?;
        if !pr.open {
            return Box::pin(self.closed(ticket)).await;
        }
        let label_removed = ticket.state == State::Blocked
            && ticket.labels.iter().any(|l| l == BLOCKED_LABEL)
            && !self.still_labelled(&ticket, BLOCKED_LABEL).await?;
        match ticket.state {
            State::Blocked if self.answered(&ticket).await? => Ok(()),
            State::Blocked if label_removed => self.label_removed(ticket).await,
            State::Blocked => self.clean_up(ticket).await,
            State::AwaitingReview if self.has_guidance(&ticket)? => self.take_guidance(ticket),
            State::AwaitingReview => {
                let ticket = self.reviewed(&ticket, None).await?;
                sync_run(&self.svc(), &ticket)
            }
            _ => Ok(()),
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
        unblock(&mut ticket);
        log(&format!("{} unblocked", ticket.reference()));
        svc.store.save(&mut ticket)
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
        let labels = if ticket.number_is_pr() {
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
    /// guidance for the agent (`actions::guide`, which keeps a ticket whose
    /// workflow waits for an answer on the web page blocked). Comments by
    /// anyone else, by the bot, and the daemon's own comments (which start
    /// with "Amaru"), are ignored. True when it took comments.
    async fn answered(&self, ticket: &Ticket) -> Result<bool> {
        let (Some(blocked_at), Some(item)) = (ticket.blocked_at.as_deref(), ticket.forge_item())
        else {
            return Ok(false);
        };
        let svc = self.svc();
        let project = svc
            .settings
            .project(&ticket.repo)
            .context("unknown project")?;
        let reviewers = &project.review.reviewers;
        if reviewers.is_empty() {
            return Ok(false);
        }
        let cursor = svc.store.comment_cursor(ticket.id, blocked_at)?;
        let since = cursor.as_ref().map_or(blocked_at, |c| c.at.as_str());
        let bot = svc.settings.daemon.bot_login.as_deref();
        let comments = svc
            .source
            .comments_since(&item.repo, item.number, since)
            .await?;
        let replies = answers(comments, reviewers, bot, blocked_at, cursor.as_ref())?;
        let Some((by, text)) = guidance_of(&replies) else {
            return Ok(false);
        };
        let guided = crate::actions::guide(&self.svc(), ticket.id, &text, &by).await?;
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
    /// merge: the ticket is then done, not cancelled.
    async fn closed(&self, mut ticket: Ticket) -> Result<()> {
        let pr = match ticket.pr() {
            Some(pr) => Some(self.svc().forge.pr(&pr.repo, pr.number).await?),
            None => None,
        };
        if let Some(pr) = pr
            .as_ref()
            .filter(|pr| pr.merged && !ticket.fork_first_unpromoted())
        {
            let svc = self.svc_for(&ticket);
            let stale = ticket.clone();
            let finishing = Box::pin(finish(&svc, &mut ticket, &pr.head_sha));
            self.quick(&stale, finishing).await?;
            log(&format!(
                "{}: pull request merged; done",
                ticket.reference()
            ));
            return sync_run(&self.svc(), &ticket);
        }
        ticket.state = State::Cancelled;
        log(&format!("{} was closed; cancelled", ticket.reference()));
        self.svc().store.save(&mut ticket)?;
        sync_run(&self.svc(), &ticket)?;
        self.closed_integration(ticket, pr.is_some_and(|pr| !pr.open))
            .await
    }

    /// Delete the integration branch of a ticket cancelled with its issue,
    /// which is saved already, so the delete never holds a stale copy. A
    /// pull request closed with the issue is no longer a base GitHub would
    /// close; an open one keeps its integration branch.
    async fn closed_integration(&self, mut ticket: Ticket, pr_closed: bool) -> Result<()> {
        let svc = self.svc_for(&ticket);
        let changed = if pr_closed {
            drop_integration(&svc, &mut ticket).await
        } else {
            drop_unused_integration(&svc, &mut ticket).await
        };
        if changed {
            svc.store.save(&mut ticket)?;
        }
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
        ticket.state = State::Checking;
        log(&format!("{}: guidance for the agent", ticket.reference()));
        let payload = serde_json::json!({ "from": State::AwaitingReview, "to": State::Checking });
        self.svc()
            .store
            .save_with_event(&mut ticket, None, "STATE", &payload)?;
        sync_run(&self.svc(), &ticket)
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
        let Some(workspace) = self.workspace_of(&ticket) else {
            return Ok(());
        };
        if !self.blocked_too_long(&ticket)? {
            return Ok(());
        }
        if let Some(worktree) = ticket.worktree.take() {
            // Saved first: a save refused as a conflict, as when a job just
            // started on the ticket, leaves the worktree to the job.
            self.svc().store.save(&mut ticket)?;
            workspace.remove(&ticket.repo, &worktree).await?;
            log(&format!(
                "{}: removed the blocked worktree",
                ticket.reference()
            ));
        }
        Ok(())
    }
}

/// Who gave the guidance the replies make, and its text: the replies one
/// after the other, cut to the size guidance may have.
fn guidance_of(replies: &[IssueComment]) -> Option<(String, String)> {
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

/// The comments by one of `reviewers` not taken yet, leaving out the bot's
/// and the daemon's own (which start with "Amaru"): those made after the
/// block (`blocked_at`), or, once some were taken during it, after the
/// cursor's time or at that time but not among its ids.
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
        .filter(|c| !c.body.trim_start().starts_with("Amaru "))
        .filter(|c| match c.created_at.parse::<DateTime<Utc>>() {
            Ok(t) => t > at || (t == at && cursor.is_some() && !taken.contains(&c.id)),
            Err(_) => false,
        })
        .collect())
}

/// The cursor after taking `replies`: their newest time, with the ids of
/// the replies made at that time, and those already taken at that time.
fn advance(cursor: Option<CommentCursor>, replies: &[IssueComment]) -> Result<CommentCursor> {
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
