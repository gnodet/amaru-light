//! Watching the pull request and acting on the feedback it receives.

use super::{Job, Services, WORKING_LABEL, blocked, turn::Session};
use crate::{
    forge::{Feedback, FeedbackKind, PullRequest, Target},
    settings::ProjectSettings,
    ticket::{ReviewRound, State, Ticket},
};
use anyhow::{Context, Result};
use serde_json::json;

/// Feedback the agent should act on: from an allowed reviewer or a failing
/// check, and not handled before.
fn actionable(
    project: &ProjectSettings,
    bot: Option<&str>,
    ticket: &Ticket,
    all: Vec<Feedback>,
) -> Vec<Feedback> {
    let review = &project.review;
    all.into_iter()
        .filter(|f| !ticket.handled_feedback.contains(&f.id))
        .filter(|f| bot.is_none_or(|b| !f.author.eq_ignore_ascii_case(b)))
        .filter(|f| match f.kind {
            FeedbackKind::FailedCheck => review.fix_ci,
            FeedbackKind::Conflict => review.respond,
            _ => {
                review.respond
                    && review
                        .reviewers
                        .iter()
                        .any(|r| r.eq_ignore_ascii_case(&f.author))
            }
        })
        .collect()
}

fn describe(feedback: &[Feedback]) -> String {
    feedback
        .iter()
        .map(|f| {
            let place = match (&f.path, f.line) {
                (Some(path), Some(line)) => format!(" on {path}:{line}"),
                (Some(path), None) => format!(" on {path}"),
                _ => String::new(),
            };
            format!(
                "- id `{}` ({:?} by {}{place}):\n  {}",
                f.id,
                f.kind,
                f.author,
                f.body.replace('\n', "\n  ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The pull request conflicts with its base: feedback that asks for a rebase.
/// Its id names the head commit, so a branch that conflicts again after a
/// rebase is new feedback.
fn conflict(ticket: &Ticket, pr: &PullRequest) -> Option<Feedback> {
    if pr.mergeable != Some(false) {
        return None;
    }
    let base = ticket
        .base_ref()
        .unwrap_or_else(|| "the base branch".into());
    Some(Feedback {
        id: format!("conflict-{}", pr.head_sha),
        kind: FeedbackKind::Conflict,
        author: "amaru".into(),
        body: format!(
            "The pull request has merge conflicts with `{base}`. Rebase the branch onto `{base}` and resolve them."
        ),
        path: None,
        line: None,
        node_id: None,
    })
}

async fn pending(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    pr: &PullRequest,
) -> Result<Vec<Feedback>> {
    let mut all = svc.forge.feedback(&ticket.repo, pr).await?;
    all.extend(conflict(ticket, pr));
    let bot = svc.settings.daemon.bot_login.as_deref();
    Ok(actionable(project, bot, ticket, all))
}

/// React to feedback the agent will act on, so the reviewer sees it is being
/// addressed. Best-effort: a token that may not react must not stop the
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
            let _ = svc.store.event(ticket.id, "REACTION_SKIPPED", &payload);
        }
    }
}

/// Mark a ticket whose pull request merged as done, and let it go.
/// If undelivered guidance exists, log it: the PR has merged, so
/// the guidance cannot be delivered to the merged branch.
pub async fn finish(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    let pending = svc.store.pending_guidance(ticket.id)?;
    if !pending.is_empty() {
        let ids: Vec<i64> = pending.iter().map(|g| g.id).collect();
        svc.store.event(
            ticket.id,
            "GUIDANCE_EXPIRED",
            &json!({ "ids": ids, "reason": "pull request merged" }),
        )?;
    }
    ticket.state = State::Done;
    svc.store.save(ticket)?;
    svc.store
        .event(ticket.id, "STATE", &json!({ "to": State::Done }))?;
    retarget_dependents(svc, ticket).await?;
    release(svc, ticket).await
}

/// When a ticket's PR merges, retarget tickets stacked on it: set their base
/// to the project's base branch, clear `stacked_on`, update the PR's base on
/// the forge, and wake them so `freshen` rebases onto the new base.
async fn retarget_dependents(svc: &Services, ticket: &Ticket) -> Result<()> {
    let Some(project) = svc.settings.project(&ticket.repo) else {
        return Ok(());
    };
    let dependents = svc.store.dependents(&ticket.repo, ticket.number)?;
    if dependents.is_empty() {
        return Ok(());
    }
    for mut dep in dependents {
        retarget_one(svc, project, ticket, &mut dep).await?;
    }
    svc.wake.notify_one();
    Ok(())
}

async fn retarget_one(
    svc: &Services,
    project: &ProjectSettings,
    parent: &Ticket,
    dep: &mut Ticket,
) -> Result<()> {
    let old = dep.base.replace(project.base_branch.clone());
    dep.stacked_on = None;
    dep.rebase_turns = 0;
    if dep.state == State::AwaitingReview {
        dep.state = State::Publishing;
    }
    svc.store.save(dep)?;
    let why = format!("{}#{} merged", parent.repo, parent.number);
    let payload = json!({ "from": old, "to": project.base_branch, "because": why });
    svc.store.event(dep.id, "RETARGETED", &payload)?;
    if let Some(pr) = dep.pr_number
        && project.fork.is_none()
        && let Err(e) = svc
            .forge
            .retarget_pr(&parent.repo, pr, &project.base_branch)
            .await
    {
        let ref_ = dep.reference();
        crate::scheduler::log(&format!("{ref_}: cannot retarget PR #{pr}: {e:#}"));
    }
    let from = old.as_deref().unwrap_or("(none)");
    crate::scheduler::log(&format!("{}: retargeted to {}", dep.reference(), from));
    Ok(())
}

/// Let go of a ticket whose work is over: the issue loses the working label
/// and the worktree is deleted.
pub(super) async fn release(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    svc.source
        .remove_label(&ticket.repo, ticket.number, WORKING_LABEL)
        .await?;
    if let Some(worktree) = ticket.worktree.take() {
        // A worktree that is already gone needs no cleanup.
        let _ = svc.workspace.remove(&ticket.repo, &worktree).await;
        svc.store.save(ticket)?;
    }
    Ok(())
}

/// Whether new feedback appeared since the last addressing attempt.
fn has_new_feedback(ticket: &Ticket, feedback: &[Feedback]) -> bool {
    if ticket.addressing_feedback.is_empty() {
        return true;
    }
    feedback
        .iter()
        .any(|f| !ticket.addressing_feedback.contains(&f.id))
}

/// Check a ticket waiting for review: merged, closed, or new feedback.
pub async fn poll_review(svc: &Services, mut ticket: Ticket) -> Result<Ticket> {
    let project = svc
        .settings
        .project(&ticket.repo)
        .context("unknown project")?;
    let number = ticket.pr_number.context("ticket has no pull request")?;
    let pr = svc.forge.pr(&ticket.repo, number).await?;
    if pr.merged {
        finish(svc, &mut ticket).await?;
    } else if !pr.open {
        ticket.reason = Some("the pull request was closed without merging".into());
        ticket.state = State::Cancelled;
        svc.store.save(&ticket)?;
        svc.store.event(
            ticket.id,
            "STATE",
            &json!({ "from": State::AwaitingReview, "to": State::Cancelled, "why": "pull request closed" }),
        )?;
        release(svc, &mut ticket).await?;
    } else {
        let feedback = pending(svc, project, &ticket, &pr).await?;
        if feedback.is_empty() || !has_new_feedback(&ticket, &feedback) {
            return Ok(ticket);
        }
        acknowledge(svc, project, &mut ticket, &feedback).await;
        ticket.addressing_feedback = feedback.iter().map(|f| f.id.clone()).collect();
        start_addressing(svc, &mut ticket)?;
    }
    Ok(ticket)
}

fn start_addressing(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    ticket.state = State::AddressingReview;
    svc.store.save(ticket)?;
    svc.store.event(
        ticket.id,
        "STATE",
        &json!({ "to": State::AddressingReview }),
    )
}

impl Job<'_> {
    /// Resume the session with the new feedback. The change then goes
    /// through the checks and is published like any other: the round is
    /// kept on the ticket until the branch is pushed and the feedback
    /// answered, so an interruption on the way (guidance, skipped checks, a
    /// restart) does not lose it.
    pub(super) async fn address_review(&mut self) -> Result<State> {
        let number = self
            .ticket
            .pr_number
            .context("ticket has no pull request")?;
        let pr = self.svc.forge.pr(&self.ticket.repo, number).await?;
        let feedback = Box::pin(self.screened_feedback(&pr)).await?;
        if feedback.is_empty() {
            self.ticket.review = None;
            return Ok(State::AwaitingReview);
        }
        let prompt = self.start_round(&pr, feedback).await?;
        let report = self.turn(&self.agent()?, &prompt, Session::Ticket).await?;
        let (report, challenges) = self.settle(report).await?;
        if let Some(round) = self.ticket.review.as_mut() {
            round.replies.clone_from(&report.replies);
            round.assumptions.clone_from(&report.assumptions);
        }
        let next = self.conclude(report, State::Checking, challenges).await?;
        Box::pin(self.repair_history()).await?;
        self.commit_leftovers("Address review feedback").await?;
        self.ticket.fix_rounds = 0;
        Ok(next)
    }

    /// Count the round, fetch the base and keep the round on the ticket;
    /// the prompt for the agent's turn.
    async fn start_round(&mut self, pr: &PullRequest, feedback: Vec<Feedback>) -> Result<String> {
        self.acknowledge(&feedback).await?;
        self.next_review_round()?;
        self.refresh().await?;
        Box::pin(self.write_context()).await?;
        self.write_review_context(pr, &feedback)?;
        let prompt = self.review_prompt(pr, &feedback)?;
        self.ticket.review = Some(ReviewRound {
            feedback,
            replies: Vec::new(),
            assumptions: Vec::new(),
        });
        self.save()?;
        Ok(prompt)
    }

    /// Write PR review context (reviews and diff) for the addressing turn.
    fn write_review_context(&self, pr: &PullRequest, feedback: &[Feedback]) -> Result<()> {
        let worktree = self.worktree()?;
        let dir = super::context::ensure_dir(&worktree)?;
        super::context::write_pr(&dir, pr)?;
        super::context::write_pr_reviews(&dir, feedback)?;
        let base = self.base_ref().unwrap_or_default();
        let range = format!("{base}..HEAD");
        let diff = std::process::Command::new("git")
            .args(["diff", &range])
            .current_dir(&worktree)
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .unwrap_or_default();
        super::context::write_pr_diff(&dir, &diff)
    }

    fn review_prompt(&self, pr: &PullRequest, feedback: &[Feedback]) -> Result<String> {
        let base = self.base_ref()?;
        let branch = self.ticket.branch.clone().unwrap_or_default();
        Ok(self.svc.prompts.render(
            "address_review",
            &[
                ("pr_url", &pr.url),
                ("feedback", &describe(feedback)),
                ("base", &base),
                ("branch", &branch),
            ],
        ))
    }

    /// Fetch the latest base, so that the agent can rebase onto it, and
    /// remember the commit the branch is at on `origin` before the agent
    /// turn: the lease a rewritten branch is pushed with.
    pub(super) async fn refresh(&mut self) -> Result<()> {
        self.ensure_remotes().await?;
        self.svc.workspace.sync(&self.target()).await?;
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

    /// The new feedback that the guard lets through.
    async fn screened_feedback(&mut self, pr: &PullRequest) -> Result<Vec<Feedback>> {
        let feedback = pending(self.svc, self.project, &self.ticket, pr).await?;
        self.screen_feedback(pr.number, feedback).await
    }

    /// React to feedback that arrived after the poll, and remember it.
    async fn acknowledge(&mut self, feedback: &[Feedback]) -> Result<()> {
        acknowledge(self.svc, self.project, &mut self.ticket, feedback).await;
        self.save()
    }

    fn next_review_round(&mut self) -> Result<()> {
        self.ticket.review_rounds += 1;
        let max = self.project.review.max_rounds;
        if self.ticket.review_rounds > max {
            return Err(blocked(format!(
                "review feedback is still open after {max} rounds"
            )));
        }
        Ok(())
    }

    /// Push the branch. A branch the agent rewrote, as by a rebase onto the
    /// base, replaces the one on `origin` only while that is still at the
    /// lease, where it was before the agent changed it: work someone else
    /// pushed meanwhile is never lost.
    pub(super) async fn push_branch(&mut self, target: &Target, branch: &str) -> Result<()> {
        let worktree = self.worktree()?;
        let workspace = &self.svc.workspace;
        match workspace.pushed(&worktree, branch).await? {
            Some(tip) if !workspace.contains(&worktree, &tip).await? => {
                // A ticket from before leases were kept: what origin has now.
                let expected = self.ticket.lease.clone().unwrap_or(tip);
                self.log("pushing the rebased branch");
                if let Err(e) = workspace
                    .force_push(&worktree, target, branch, &expected)
                    .await
                {
                    // Clear the stale lease so the next retry re-reads the
                    // remote via ls-remote instead of reusing the same value.
                    self.ticket.lease = None;
                    self.save()?;
                    return Err(e);
                }
            }
            _ => workspace.push(&worktree, target, branch).await?,
        }
        self.ticket.lease = None;
        self.save()
    }

    /// Answer the review round that was just pushed, and mark its feedback
    /// handled. The round is cleared first: a failure to answer must not
    /// make the agent address the same feedback again.
    pub(super) async fn answer_review(&mut self, pr: u64) -> Result<()> {
        let Some(round) = self.ticket.review.take() else {
            return Ok(());
        };
        self.ticket
            .handled_feedback
            .extend(round.feedback.iter().map(|f| f.id.clone()));
        self.ticket.addressing_feedback.clear();
        self.save()?;
        let repo = &self.ticket.repo;
        for item in &round.feedback {
            if let Some(reply) = round.replies.iter().find(|r| r.thread_id == item.id) {
                self.svc.forge.reply(repo, pr, item, &reply.body).await?;
            }
        }
        let summary = self.ticket.summary.clone().unwrap_or_default();
        let skipped = if self.ticket.checks_skipped_by.is_some() {
            "\n\nThe person who runs Amaru skipped the project checks for this change."
        } else {
            ""
        };
        let decisions = super::steps::decisions(&round.assumptions);
        let note = format!("Amaru addressed the latest feedback:\n\n{summary}{decisions}{skipped}");
        self.svc.source.comment(repo, pr, &note).await
    }
}
