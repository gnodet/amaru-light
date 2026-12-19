//! Keeping unfinished tickets in step with GitHub and with the operator.

use super::{Scheduler, has_label, lock, log};
use crate::{
    forge::IssueComment,
    lifecycle::{
        BLOCKED_LABEL, finish, poll_review, sync_run, try_label, unblock, waiting_for,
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
        if self.is_running(ticket.id) {
            return self.forward_stop(&ticket);
        }
        if ticket.is_discussion() {
            return self.maintain_discussion(ticket);
        }
        if ticket.origin == crate::ticket::Origin::Adopted {
            return Box::pin(self.maintain_adopted(ticket)).await;
        }
        let issue = self.svc().source.issue(&ticket.repo, ticket.number).await?;
        if !issue.open && !self.tests_elsewhere(&ticket) {
            return self.closed(ticket).await;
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
                let t = poll_review(&self.svc(), ticket.clone()).await?;
                sync_run(&self.svc(), &t)
            }
            _ => Ok(()),
        }
    }

    async fn maintain_adopted(&self, ticket: Ticket) -> Result<()> {
        let pr_number = match ticket.pr_number {
            Some(n) => n,
            None if ticket.number_is_pr() => ticket.number,
            None => anyhow::bail!("{}: adopted without a pull request", ticket.reference()),
        };
        let pr = self.svc().forge.pr(&ticket.repo, pr_number).await?;
        if !pr.open {
            return self.closed(ticket).await;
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
                let ticket = poll_review(&self.svc(), ticket).await?;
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

    /// Keep a discussion in step with the operator. A discussion has no forge
    /// issue to poll and no pull request to review: its Discuss workflow run
    /// rests at `await_guidance` (shown as `AwaitingReview`). When the user
    /// sends a message, settle that step so the run loops back to the agent, and
    /// move the ticket onto a worker slot so the scheduler drives the reply.
    fn maintain_discussion(&self, mut ticket: Ticket) -> Result<()> {
        if ticket.state == State::AwaitingReview
            && self.has_guidance(&ticket)?
            && crate::lifecycle::deliver_guidance(&self.svc(), ticket.id)?
        {
            ticket.state = State::Implementing;
            log(&format!(
                "{}: a message for the discussion",
                ticket.reference()
            ));
            let payload =
                serde_json::json!({ "from": State::AwaitingReview, "to": State::Implementing });
            self.svc()
                .store
                .save_with_event(&mut ticket, None, "STATE", &payload)?;
        }
        Ok(())
    }

    /// Whether `label` is still on the item the ticket labels: its own
    /// number, as `try_label` writes it, whichever pull request the ticket
    /// tracks now. A pull request's labels come from the forge, since the
    /// ticket source only reads issues.
    async fn still_labelled(&self, ticket: &Ticket, label: &str) -> Result<bool> {
        let svc = self.svc();
        let labels = if ticket.number_is_pr() {
            svc.forge.pr_labels(&ticket.repo, ticket.number).await?
        } else {
            svc.source.issue(&ticket.repo, ticket.number).await?.labels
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
        let reason = waiting_for(&svc, project, blocked_by).await?;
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
        ticket.state = State::Queued;
        ticket.reason = None;
        log(&format!("{}: no longer waiting", ticket.reference()));
        let payload = serde_json::json!({ "from": State::Waiting, "to": State::Queued });
        self.svc()
            .store
            .save_with_event(&mut ticket, None, "STATE", &payload)
    }

    /// Resume a blocked ticket that one of the project's reviewers answered
    /// on its issue: their comments since it stopped become guidance for the
    /// agent (`actions::guide`, which keeps a ticket whose workflow waits
    /// for an answer on the web page blocked). Comments by anyone else, by
    /// the bot, and the daemon's own comments (which start with "Amaru"),
    /// are ignored. True when it took comments.
    async fn answered(&self, ticket: &Ticket) -> Result<bool> {
        let Some(since) = ticket.blocked_at.as_deref() else {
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
        let bot = svc.settings.daemon.bot_login.as_deref();
        let comments = svc
            .source
            .comments_since(&ticket.repo, ticket.number, since)
            .await?;
        let replies = answers(comments, reviewers, bot, since.parse()?);
        let Some(first) = replies.first() else {
            return Ok(false);
        };
        let by = format!("{} on the issue", first.author);
        let text: Vec<&str> = replies.iter().map(|c| c.body.trim()).collect();
        let text = cut(&text.join("\n\n"), crate::actions::MAX_GUIDANCE);
        let guided = crate::actions::guide(&self.svc(), ticket.id, &text, &by).await?;
        log(&format!("{}: guidance from {by}", ticket.reference()));
        self.taken(guided, &replies)?;
        Ok(true)
    }

    /// A ticket still blocked after its reviewers' comments became guidance
    /// (its workflow waits for an answer on the web page) reads comments
    /// after the newest one taken at the next poll, so that it does not take
    /// these again.
    fn taken(&self, mut guided: Ticket, replies: &[IssueComment]) -> Result<()> {
        if guided.state != State::Blocked {
            return Ok(());
        }
        guided.blocked_at = replies.iter().map(|c| c.created_at.clone()).max();
        self.svc().store.save(&mut guided)
    }

    /// A closed issue ends its ticket. Merging a pull request that says
    /// "Closes #N" closes the issue too, often before the ticket sees the
    /// merge: the ticket is then done, not cancelled.
    async fn closed(&self, mut ticket: Ticket) -> Result<()> {
        if let Some(number) = ticket.pr_number
            && self.svc().forge.pr(&ticket.repo, number).await?.merged
        {
            finish(&self.svc(), &mut ticket).await?;
            log(&format!(
                "{}: pull request merged; done",
                ticket.reference()
            ));
            return sync_run(&self.svc(), &ticket);
        }
        ticket.state = State::Cancelled;
        log(&format!("{} was closed; cancelled", ticket.reference()));
        self.svc().store.save(&mut ticket)?;
        sync_run(&self.svc(), &ticket)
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

    /// Remove the worktree of a ticket blocked for longer than the retention.
    async fn clean_up(&self, mut ticket: Ticket) -> Result<()> {
        let svc = self.svc();
        let project = svc
            .settings
            .project(&ticket.repo)
            .context("unknown project")?;
        let Retention::For(keep) = project.workspace.keep_blocked else {
            return Ok(());
        };
        let Some(since) = ticket.blocked_at.as_deref() else {
            return Ok(());
        };
        let since: DateTime<Utc> = since.parse()?;
        let expired = Utc::now()
            .signed_duration_since(since)
            .to_std()
            .unwrap_or_default()
            >= keep;
        if let (true, Some(worktree)) = (expired, ticket.worktree.take()) {
            // Saved first: a save refused as a conflict, as when a job just
            // started on the ticket, leaves the worktree to the job.
            self.svc().store.save(&mut ticket)?;
            self.svc().workspace.remove(&ticket.repo, &worktree).await?;
            log(&format!(
                "{}: removed the blocked worktree",
                ticket.reference()
            ));
        }
        Ok(())
    }
}

/// The first `limit` bytes of `text`, cut on a character boundary.
fn cut(text: &str, limit: usize) -> String {
    let end = (0..=limit.min(text.len()))
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0);
    text[..end].to_owned()
}

/// The comments made after `stopped` by one of `reviewers`, leaving out the
/// bot's and the daemon's own (which start with "Amaru").
fn answers(
    comments: Vec<IssueComment>,
    reviewers: &[String],
    bot: Option<&str>,
    stopped: DateTime<Utc>,
) -> Vec<IssueComment> {
    comments
        .into_iter()
        .filter(|c| reviewers.iter().any(|r| r.eq_ignore_ascii_case(&c.author)))
        .filter(|c| bot.is_none_or(|b| !b.eq_ignore_ascii_case(&c.author)))
        .filter(|c| !c.body.trim_start().starts_with("Amaru "))
        .filter(|c| {
            c.created_at
                .parse::<DateTime<Utc>>()
                .is_ok_and(|t| t > stopped)
        })
        .collect()
}
