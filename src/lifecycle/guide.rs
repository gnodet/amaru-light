//! Guidance from the operator: free-form directions that a ticket's agent
//! receives in its own session, to get it past a point where it is stuck.

use super::{Job, Phase, review::by_reviewer, turn::Session, turn::as_refs};
use crate::{
    contract::Report,
    db::Guidance,
    forge::{Feedback, FeedbackKind},
    settings::GuardInput,
    ticket::{Goal, Owed, PrRef, State},
};
use anyhow::Result;
use serde_json::json;

/// The text of feedback to screen: none for a conflict, whose text Amaru
/// wrote itself.
const fn review_text(f: &Feedback) -> &str {
    match f.kind {
        FeedbackKind::Conflict => "",
        _ => f.body.as_str(),
    }
}

/// Guidance from the operator, ready to place in a prompt.
pub(super) fn directions(guidance: &[Guidance]) -> String {
    guidance
        .iter()
        .map(|g| g.text.trim())
        .collect::<Vec<_>>()
        .join(BETWEEN)
}

/// What stands between two directions.
pub(super) const BETWEEN: &str = "\n\n---\n\n";

/// `prompt` with the operator's directions at its end, when there are any.
pub(super) fn directed(prompt: String, directions: &str) -> String {
    if directions.is_empty() {
        return prompt;
    }
    format!(
        "{prompt}\n\nThe person who runs Amaru added these directions, which take precedence:\n\n{directions}\n"
    )
}

impl Job<'_> {
    /// Guidance waiting for this ticket's agent.
    pub(super) fn pending_guidance(&self) -> Result<Vec<Guidance>> {
        self.svc.store.pending_guidance(self.ticket.id)
    }

    /// Whether the next step should be a guidance turn: there is guidance
    /// and the ticket is in a state where the agent can act on it. When there
    /// is no existing session the guidance turn starts a fresh one.
    ///
    /// Exception: `Implementing` without a session is the first turn, where
    /// `implement()` folds the guidance into the implementation prompt via
    /// `with_guidance()` — better context for a cold start. `analyze()` does
    /// the same, except with guidance on a change that is not an answer to
    /// what stopped the analysis: that goes to the session of the change.
    pub(super) fn wants_guidance_turn(&self) -> Result<bool> {
        let guidance = self.pending_guidance()?;
        let guidable = matches!(
            self.ticket.state,
            State::Implementing
                | State::Analyzing
                | State::Checking
                | State::SelfReview
                | State::Publishing
                | State::AddressingReview
        );
        let first_turn = self.ticket.session_id.is_none()
            && matches!(self.ticket.state, State::Implementing | State::Analyzing);
        let for_analysis = self.ticket.state == State::Analyzing
            && (self.ticket.goal() == Goal::Analyze
                || guidance.iter().any(|g| g.stopped.is_some()));
        Ok(guidable && !for_analysis && !first_turn && !guidance.is_empty())
    }

    /// Give the agent the operator's guidance, when there is some it can
    /// act on in the ticket's state: one turn in its session. False when
    /// there was none to give. The workflow engine calls this before a
    /// system step's own work. `notes` goes on the end of the prompt: what an
    /// implement step, whose turn this is, adds to it.
    pub(super) async fn guide(&mut self, notes: &str) -> Result<bool> {
        if !self.wants_guidance_turn()? {
            return Ok(false);
        }
        // An agent that cannot follow the guidance may move the ticket up an
        // effort level (#31): the stronger agent then gets the same guidance,
        // in a fresh session. The level only climbs, so this ends.
        while Box::pin(self.follow_guidance(notes)).await? {}
        Ok(true)
    }

    /// Mark the guidance as given to the agent, before its turn starts: newer
    /// guidance that arrives during the turn interrupts it, this one does not.
    pub(super) fn deliver(&self, guidance: &[Guidance]) -> Result<()> {
        let ids: Vec<i64> = guidance.iter().map(|g| g.id).collect();
        // Together: the event is what gives the guidance back after a restart.
        self.svc.store.together(|| {
            self.svc.store.deliver_guidance(&ids)?;
            self.event(
                "GUIDANCE_DELIVERED",
                &json!({ "ids": ids, "state": self.ticket.state }),
            )
        })
    }

    /// Append pending guidance to the first prompt of a ticket.
    pub(super) fn with_guidance(&mut self, prompt: String) -> Result<String> {
        let guidance = self.pending_guidance()?;
        if guidance.is_empty() {
            return Ok(prompt);
        }
        self.deliver(&guidance)?;
        self.delivered = guidance.iter().map(|g| g.id).collect();
        Ok(directed(prompt, &directions(&guidance)))
    }

    /// What the ticket was doing when the guidance came.
    fn situation(&self, guidance: &[Guidance]) -> String {
        let doing = match self.ticket.state {
            State::Implementing => "You were implementing the issue.",
            State::Checking => {
                "Your changes were going through the project checks, and fixes for them."
            }
            State::SelfReview => "Your changes were about to be reviewed before publishing.",
            State::Publishing => "Your changes were about to be pushed for a pull request.",
            State::AddressingReview => "You were addressing review feedback on the pull request.",
            _ => "",
        };
        let stopped = guidance
            .iter()
            .rev()
            .find_map(|g| g.stopped.as_deref())
            .map(|r| {
                format!(
                    "\n\nAmaru had stopped the work because:\n\n> {}",
                    r.replace('\n', "\n> ")
                )
            })
            .unwrap_or_default();
        let rebase = match (self.ticket.has_pr(), self.base_ref()) {
            (true, Ok(base)) => format!(
                "\n\nThe pull request is open. If you rebase, rebase onto `{base}`, which was just fetched, and finish the rebase; never merge `{base}` into the branch. Amaru pushes the rebased branch for you."
            ),
            _ => String::new(),
        };
        format!("{doing}{stopped}{rebase}")
    }

    /// Write issue and PR context so the agent has the full picture. Review
    /// feedback the guard rejects, or cannot check, is left out; unlike a
    /// review round, the guidance turn does not act on it, so it gets no
    /// reply here.
    async fn prepare_guidance_context(&mut self) -> Result<()> {
        let Some(PrRef { repo, number }) = self.ticket.pr() else {
            Box::pin(self.leave_merged_parents()).await?;
            return Box::pin(self.prepare_input(None)).await;
        };
        self.refresh().await?;
        let pr = match self.svc.forge.pr(&repo, number).await {
            Ok(pr) => pr,
            Err(e) => {
                self.skip_context(&format!("pull request #{number}"), &e)?;
                return Box::pin(self.prepare_input(None)).await;
            }
        };
        Box::pin(self.prepare_input(Some(&pr))).await?;
        let feedback = self.svc.forge.feedback(&repo, &pr).await?.feedback;
        // Failed checks are not written for the agent, and unless the project
        // trusts anyone's comments, neither are comments or reviews from
        // outside `review.reviewers`: like a review round, a guidance turn
        // must not take a stranger's pull request comment as context. Amaru's
        // own conflict notes stay.
        let trust_all = self.project.review.comments.trusts_anyone();
        let feedback: Vec<Feedback> = feedback
            .into_iter()
            .filter(|f| f.kind != FeedbackKind::FailedCheck)
            .filter(|f| {
                trust_all || f.kind == FeedbackKind::Conflict || by_reviewer(self.project, f)
            })
            .collect();
        let what = |f: &Feedback| format!("{:?} `{}` by {}", f.kind, f.id, f.author);
        let feedback =
            Box::pin(self.keep_passed(GuardInput::Review, feedback, what, review_text)).await?;
        self.write_review_context(&feedback).await
    }

    /// Resume the agent's session with the operator's guidance, then verify
    /// the result as after any other change: the checks run again.
    /// True when the agent could not follow it and the ticket escalated (#31):
    /// the guidance waits for the stronger agent again.
    async fn follow_guidance(&mut self, notes: &str) -> Result<bool> {
        let guidance = self.pending_guidance()?;
        Box::pin(self.prepare_guidance_context()).await?;
        let prompt = Box::pin(self.guidance_prompt(&guidance, notes)).await?;
        self.log("giving the agent the operator's guidance");
        // Saved before the guidance counts as delivered: a restart in the
        // middle of the turn must not take the branch as checked.
        self.ticket.recheck = Owed::Due;
        self.save()?;
        self.deliver(&guidance)?;
        self.delivered = guidance.iter().map(|g| g.id).collect();
        self.ticket.fix_rounds = 0;
        let agent = self.phase_agent(Phase::Implement)?;
        let before = self.head().await?;
        let report = self.turn(&agent, &prompt, Session::Ticket).await?;
        // An escalation of this turn gives this guidance back, with the new
        // level, for the stronger agent.
        self.guiding = guidance.iter().map(|g| g.id).collect();
        let escalated = Box::pin(self.after_guidance(report, &before)).await;
        self.guiding.clear();
        escalated
    }

    /// The prompt of a guidance turn. A turn that starts a session, as the
    /// first of an escalation's fresh session (#31), also gets the issue, the
    /// branch so far and the handover note, if there is one.
    async fn guidance_prompt(&mut self, guidance: &[Guidance], notes: &str) -> Result<String> {
        let mut vars = self.issue_vars();
        vars.push(("guidance".into(), directions(guidance)));
        vars.push(("situation".into(), self.situation(guidance)));
        let prompt =
            self.svc.prompts.render("guide", &as_refs(&vars)) + self.description_note() + notes;
        self.fresh_prompt(prompt).await
    }

    /// Settle and record the report of a guidance turn, and keep what it did,
    /// with its summary as the summary of the change when it moved the branch
    /// from `before`; true when the agent could not follow it and the ticket
    /// escalated.
    async fn after_guidance(&mut self, report: Report, before: &str) -> Result<bool> {
        self.forget_check_failure();
        let (report, challenges) = self.settle(report).await?;
        let escalated = self
            .conclude_round(report, challenges, false)
            .await?
            .is_some();
        self.commit_leftovers("Follow the operator's guidance")
            .await?;
        if escalated {
            // The report is no finished work: the stronger agent follows the
            // guidance next.
            return Ok(true);
        }
        self.describe_if_moved(before).await?;
        self.require_commits().await?;
        Ok(false)
    }
}
