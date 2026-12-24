//! Promoting fork-first work upstream: the work of the Promote system step.
//!
//! A fork-first ticket's pull request is inside the project's fork until a
//! person presses Promote and approves the drafts. Promoting then opens the
//! upstream pull request from the same fork branch and closes the one inside
//! the fork. Each forge call is followed by a save of what it made, so a
//! daemon that stops halfway resumes at the first missing piece: `find_pr`
//! finds the upstream pull request again by its head, and a closed fork pull
//! request is not closed twice.

use super::{ContributorMoved, Job, Services, blocked};
use crate::{
    forge::{Feedback, FeedbackKind, NewPullRequest},
    settings::{GuardInput, ProjectSettings},
    ticket::{ForgeItem, Promotion, Ticket},
};
use anyhow::{Context, Result};
use serde_json::json;

/// The texts a person approved for the upstream side.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Drafts {
    /// The upstream issue's title and body, for a ticket from a fork issue.
    pub upstream_title: Option<String>,
    pub upstream_body: Option<String>,
    /// The upstream pull request's description.
    pub pr_body: String,
}

/// Whether `f` is a review or comment by one of the project's reviewers,
/// as the review path keeps them (`review.reviewers`, never the bot):
/// on a public fork anyone can comment, and the conversation shapes the
/// public upstream description.
fn said_by_reviewers(project: &ProjectSettings, bot: Option<&str>, f: &Feedback) -> bool {
    let said = matches!(
        f.kind,
        FeedbackKind::Review | FeedbackKind::LineComment | FeedbackKind::Comment
    );
    let reviewers = &project.review.reviewers;
    said && bot.is_none_or(|b| !f.author.eq_ignore_ascii_case(b))
        && reviewers.iter().any(|r| r.eq_ignore_ascii_case(&f.author))
}

/// The conversation of a pull request, as the agent reads it.
fn conversation(feedback: &[Feedback]) -> String {
    if feedback.is_empty() {
        return "None of the project's reviewers commented on it.".into();
    }
    let items: Vec<String> = feedback
        .iter()
        .map(|f| {
            format!(
                "- {} ({:?}):\n  {}",
                f.author,
                f.kind,
                f.body.trim().replace('\n', "\n  ")
            )
        })
        .collect();
    items.join("\n")
}

/// Why a stacked ticket cannot be promoted yet: a parent it stacks on is
/// not done, so its work is not upstream for this one to build on. `None`
/// when nothing stands in the way.
pub fn parent_not_done(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
) -> Result<Option<String>> {
    let kind = project.provider().kind();
    let mut open = None;
    for &parent in &ticket.stacked_on {
        open = svc.store.open_ticket(&ticket.repo, &kind, parent)?;
        if open.is_some() {
            break;
        }
    }
    Ok(open.map(|p| {
        format!(
            "this ticket builds on {}, which is {}: promote it once that one is done",
            p.reference(),
            p.state
        )
    }))
}

impl Job<'_> {
    /// The upstream pull request when the ticket is promoted already, after
    /// closing the fork pull request if that was left undone; an error for a
    /// ticket that cannot be promoted.
    pub(super) async fn promoted_already(&mut self) -> Result<Option<u64>> {
        if !self.ticket.fork_first() {
            return Err(blocked(
                "nothing to promote: this ticket does not work on the fork first",
            ));
        }
        if self.ticket.state.is_terminal() {
            return Err(blocked(format!(
                "nothing to promote: the ticket is {}",
                self.ticket.state
            )));
        }
        let Some(promotion) = self.ticket.promotion().cloned() else {
            return Ok(None);
        };
        let Some(upstream) = promotion.upstream_pr else {
            return Ok(None);
        };
        self.finish_promotion(&promotion, (upstream, true)).await?;
        Ok(Some(upstream))
    }

    /// The `promote` prompt, which the objective of the step that drafts the
    /// upstream texts holds as `{{promotion}}`: the issue, the ticket's
    /// summary and what the project's reviewers said on the fork pull
    /// request. That is third parties' text, so it goes through the guard;
    /// a rejected item is only left out here (no reply, not marked handled),
    /// as the step runs again on every draft.
    pub(super) async fn promotion_brief(&mut self) -> Result<String> {
        let own = self
            .ticket
            .pr()
            .context("nothing to promote: the ticket has no pull request")?;
        let pr = self.svc.forge.pr(&own.repo, own.number).await?;
        let all = self.svc.forge.feedback(&own.repo, &pr).await?.feedback;
        let bot = self.svc.settings.daemon.bot_login.clone();
        let said = all
            .into_iter()
            .filter(|f| said_by_reviewers(self.project, bot.as_deref(), f))
            .collect();
        let what = |f: &Feedback| format!("{:?} `{}` by {}", f.kind, f.id, f.author);
        let said = Box::pin(self.keep_passed(GuardInput::Review, said, what, |f| &f.body)).await?;
        let vars = [
            ("issue", self.ticket.reference()),
            ("repo", self.project.repo.clone()),
            ("pr_url", pr.url),
            ("issue_texts", self.issue_texts()),
            ("summary", self.ticket.summary.clone().unwrap_or_default()),
            ("conversation", conversation(&said)),
        ];
        let vars: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
        Ok(self.svc.prompts.text("promote", &vars))
    }

    /// What the agent writes about the upstream issue: nothing when it
    /// exists already.
    fn issue_texts(&self) -> String {
        match self.ticket.upstream_issue() {
            Some(n) => format!(
                "The upstream issue is {}#{n}: leave \"upstream_title\" and \"upstream_body\" out.",
                self.project.repo
            ),
            None => "There is no upstream issue yet: also write its title and body, as \"upstream_title\" and \"upstream_body\", saying what the work found rather than copying the fork issue.".into(),
        }
    }

    /// Check that the work can go upstream, and record the fork pull request
    /// the upstream one replaces on the first attempt.
    pub(super) async fn start_promotion(&mut self) -> Result<u64> {
        if let Some(reason) = parent_not_done(self.svc, self.project, &self.ticket)? {
            return Err(blocked(reason));
        }
        let fork_pr = match self.ticket.promotion() {
            Some(p) => p.fork_pr,
            None => {
                self.ticket
                    .pr()
                    .context("nothing to promote: the ticket has no pull request")?
                    .number
            }
        };
        self.fork_pr_not_closed(fork_pr).await?;
        let d = self.ticket.impl_data_mut_or_err()?;
        if d.promotion.is_none() {
            d.promotion = Some(Box::new(Promotion {
                fork_pr,
                ..Promotion::default()
            }));
            self.save()?;
        }
        Ok(fork_pr)
    }

    /// Refuse a fork pull request closed without merging: while the approval
    /// was open it was not watched.
    async fn fork_pr_not_closed(&self, fork_pr: u64) -> Result<()> {
        let fork = self
            .ticket
            .fork()
            .context("nothing to promote: the ticket has no fork")?;
        let pr = self.svc.forge.pr(fork, fork_pr).await?;
        if !pr.open && !pr.merged {
            return Err(blocked(format!(
                "the pull request {fork}#{fork_pr} was closed without merging: there is nothing to promote"
            )));
        }
        Ok(())
    }

    /// Push the branch and open the upstream pull request, then close the
    /// fork one and say so. `None` when the branch changed on the way: it
    /// goes through the checks before another attempt.
    pub(super) async fn promote(&mut self, fork_pr: u64, drafts: &Drafts) -> Result<Option<u64>> {
        if !Box::pin(self.push_for_promotion()).await? {
            return Ok(None);
        }
        let number = Box::pin(self.open_upstream_pr(drafts)).await?;
        let promotion = self.ticket.promotion().cloned().unwrap_or(Promotion {
            fork_pr,
            ..Promotion::default()
        });
        self.finish_promotion(&promotion, (number, false)).await?;
        Ok(Some(number))
    }

    /// Close the fork pull request and tell the upstream issue, each once
    /// whatever crash came between them and the upstream pull request.
    /// `again` when an earlier attempt recorded the upstream pull request
    /// (`promoted_already`): a crash between its comment on the issue and the
    /// save that records it leaves `announced` unset, so the issue's comments
    /// say whether it was.
    async fn finish_promotion(
        &mut self,
        promotion: &Promotion,
        (upstream, again): (u64, bool),
    ) -> Result<()> {
        if !promotion.fork_pr_closed {
            self.close_fork_pr(promotion.fork_pr, upstream).await?;
        }
        if promotion.announced {
            return Ok(());
        }
        let issue = self.ticket.upstream_issue();
        let item = issue.map(|number| ForgeItem {
            repo: self.project.repo.clone(),
            number,
            pull: false,
        });
        let repo = &self.project.repo;
        let note = format!("Amaru opened {repo}#{upstream} for this issue.");
        if !(again && said_before(self.svc, item.as_ref(), &note).await?) {
            announce(self.svc, &self.ticket, item.as_ref(), &note).await?;
        }
        let d = self.ticket.impl_data_mut_or_err()?;
        if let Some(p) = d.promotion.as_mut() {
            p.announced = true;
        }
        self.save()?;
        let fork_pr = promotion.fork_pr;
        let payload =
            json!({ "fork_pr": fork_pr, "upstream_issue": issue, "upstream_pr": upstream });
        self.event("PROMOTED", &payload)?;
        self.log(&format!("promoted to {repo}#{upstream}"));
        Ok(())
    }

    /// Put the branch in order and push it, as publishing does. False when
    /// the branch changed on the way, or someone pushed to it meanwhile.
    async fn push_for_promotion(&mut self) -> Result<bool> {
        if Box::pin(self.ready_to_push()).await? {
            return Ok(false);
        }
        let target = self.target();
        self.ensure_remotes().await?;
        let remote_ref = self.remote_branch()?;
        match self.push_branch(&target, &remote_ref).await {
            Ok(()) => Ok(true),
            Err(e) if e.is::<ContributorMoved>() => {
                self.log("someone pushed to the branch again; taking their commits in first");
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// Find or open the upstream pull request from the fork branch, and
    /// make it the ticket's pull request in the same save.
    async fn open_upstream_pr(&mut self, drafts: &Drafts) -> Result<u64> {
        let target = self.target();
        let branch = self.ticket.branch.clone().context("ticket has no branch")?;
        let existing = self.svc.forge.find_pr(&target, &branch).await?;
        let pr = match existing.filter(|pr| pr.open) {
            Some(pr) => pr,
            None => {
                let new = self.upstream_pr(&branch, drafts)?;
                self.svc.forge.open_pr(&target, &new).await?
            }
        };
        let d = self.ticket.impl_data_mut_or_err()?;
        if let Some(promotion) = d.promotion.as_mut() {
            promotion.upstream_pr = Some(pr.number);
        }
        // What the fork pull request's reviewers decided, and its round, were
        // about that one, even when the upstream one has the same number.
        self.ticket.leave_pull();
        self.ticket.work_on_pull(pr.number);
        // Feedback being addressed was on the fork pull request, and a merge
        // inside the fork no longer matters. Review rounds count again on
        // the upstream pull request: `review.max_rounds` is about upstream
        // reviewers, not the ones inside the fork.
        self.ticket.addressing_feedback.clear();
        self.ticket.review_rounds = 0;
        self.ticket.reason = None;
        self.save()?;
        Ok(pr.number)
    }

    /// The upstream pull request: the approved description, the issue it
    /// fixes, and the checks that passed.
    fn upstream_pr(&self, branch: &str, drafts: &Drafts) -> Result<NewPullRequest> {
        let issue = self
            .ticket
            .upstream_issue()
            .context("nothing to promote: the ticket has no upstream issue")?;
        let body = format!(
            "{}\n\nFixes #{issue}\n\n## Verification\n{}\n\n_Opened by Amaru Light._",
            drafts.pr_body.trim(),
            self.verification(),
        );
        // The description is the agent's draft: screened like any other.
        let body = self
            .svc
            .redact_outgoing(&self.ticket, "pull request", &body)?;
        Ok(NewPullRequest {
            branch: branch.to_owned(),
            base: self.project.base_branch.clone(),
            title: self.pr_title(),
            body,
        })
    }

    /// Close the fork pull request the upstream one replaces: see
    /// [`close_fork_pr`].
    async fn close_fork_pr(&mut self, fork_pr: u64, upstream: u64) -> Result<()> {
        let closing = Closing { fork_pr, upstream };
        close_fork_pr(self.svc, self.project, &mut self.ticket, closing).await
    }
}

/// Whether the ticket's issue has a comment that says `note` already. One
/// more GitHub call, made only when a promotion is attempted again.
async fn said_before(svc: &Services, item: Option<&ForgeItem>, note: &str) -> Result<bool> {
    let Some(item) = item else {
        return Ok(false);
    };
    let all = svc
        .items(item)
        .all_comments(&item.repo, item.number)
        .await?;
    Ok(all.iter().any(|c| c.author_is_bot && c.body.trim() == note))
}

/// Comment on the upstream issue, which need not be the ticket's own item
/// (`Ticket::upstream_issue`), with any known secret taken out; nothing when
/// there is none.
async fn announce(
    svc: &Services,
    ticket: &Ticket,
    item: Option<&ForgeItem>,
    note: &str,
) -> Result<()> {
    let Some(item) = item else {
        return Ok(());
    };
    let note = svc.redact_outgoing(ticket, "comment", note)?;
    svc.items(item)
        .comment(&item.repo, item.number, &note)
        .await
}

/// The fork pull request to close, and the upstream one that replaces it.
#[derive(Clone, Copy, Debug)]
pub struct Closing {
    pub fork_pr: u64,
    pub upstream: u64,
}

/// Close the fork pull request a promoted ticket's upstream one replaces,
/// unless it is closed already, and record it. A failure is logged, not
/// fatal: the upstream pull request is what matters, and the next attempt
/// (the step run again, or the next review poll) tries again. Only the
/// first failure is logged and recorded, so a fork that is gone does not
/// add an event on every poll.
pub async fn close_fork_pr(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &mut Ticket,
    closing: Closing,
) -> Result<()> {
    let Some(fork) = ticket.fork().map(str::to_owned) else {
        return Ok(());
    };
    let note = format!("Promoted to {}#{}.", project.repo, closing.upstream);
    let fork_pr = closing.fork_pr;
    let closed = match svc.forge.pr(&fork, fork_pr).await {
        Ok(pr) if !pr.open => Ok(()),
        // Say where the work went, then close: as GitHub's own close with a
        // comment does.
        Ok(_) => match svc.forge.comment_on_pr(&fork, fork_pr, &note).await {
            Ok(()) => svc.forge.close_pr(&fork, fork_pr).await,
            Err(e) => Err(e),
        },
        Err(e) => Err(e),
    };
    let d = ticket.impl_data_mut_or_err()?;
    let Some(promotion) = d.promotion.as_mut() else {
        return Ok(());
    };
    match closed {
        Ok(()) => promotion.fork_pr_closed = true,
        Err(_) if promotion.fork_close_error.is_some() => return Ok(()),
        Err(e) => {
            let error = format!("{e:#}");
            promotion.fork_close_error = Some(error.clone());
            svc.store.save(ticket)?;
            return close_failed(svc, ticket, &format!("{fork}#{fork_pr}"), &error);
        }
    }
    svc.store.save(ticket)
}

/// Say once that the fork pull request `pr` could not be closed.
fn close_failed(svc: &Services, ticket: &Ticket, pr: &str, error: &str) -> Result<()> {
    let reference = ticket.reference();
    crate::scheduler::log(&format!("{reference}: cannot close {pr}: {error}"));
    let payload = json!({ "pr": pr, "error": error });
    svc.store.event(ticket.id, "FORK_PR_NOT_CLOSED", &payload)
}
