//! System steps: the daemon's own pipeline steps, run as workflow steps.
//!
//! Each one calls the step the built-in pipeline runs, and turns the
//! `StepEnd` that step returns into an outcome. Their loops stay theirs:
//! checks still go back to the agent to fix, up to the project's fix
//! rounds.

use super::Exec;
use crate::{
    lifecycle::{Job, StepEnd, analyze::read_analysis, blocked, plan::PlanEnd},
    ticket::State,
    workflow::{
        model::SystemAction,
        plan::{Outcome, OutcomeKind, Question},
    },
};
use anyhow::Result;
use serde_json::json;

/// How many times publishing may send the branch back to the checks.
const MAX_PUBLISH_ROUNDS: u32 = 5;

fn ended(outputs: &[(&str, serde_json::Value)]) -> Exec {
    let mut outcome = Outcome::of(OutcomeKind::Completed);
    for (key, value) in outputs {
        outcome.outputs.insert((*key).to_owned(), value.clone());
    }
    Exec::Ended(Box::new(outcome))
}

impl Job<'_> {
    pub(super) async fn system_step(&mut self, action: SystemAction) -> Result<Exec> {
        // The await actions do no work of their own: they rest until something
        // outside the run (a review, or the user's next message) arrives.
        if !matches!(
            action,
            SystemAction::AwaitReview | SystemAction::AwaitGuidance
        ) {
            // The step's own work follows whatever the guidance changed.
            Box::pin(self.guide()).await?;
        }
        match action {
            SystemAction::Plan => Box::pin(self.plan_step()).await,
            SystemAction::RunChecks => Box::pin(self.checks_until_green()).await,
            SystemAction::SelfReview => Box::pin(self.review_step()).await,
            SystemAction::Publish => Box::pin(self.publish_step()).await,
            SystemAction::AwaitReview | SystemAction::AwaitGuidance => Ok(Exec::Wait),
            SystemAction::AddressReview => Box::pin(self.address_step()).await,
            SystemAction::PostAnalysis => Box::pin(self.post_analysis()).await,
        }
    }

    /// Triage the effort and write a plan, as the plan phase does on both
    /// paths. Its outputs feed the workflow's later conditions and contracts.
    async fn plan_step(&mut self) -> Result<Exec> {
        match Box::pin(self.plan_phase()).await? {
            PlanEnd::NeedsInput(questions) => {
                let mut outcome = Outcome::of(OutcomeKind::NeedsInput);
                outcome.summary = "The plan needs answers before the work can start.".into();
                outcome.questions = questions
                    .into_iter()
                    .map(|text| Question {
                        text,
                        essential: true,
                    })
                    .collect();
                Ok(Exec::Ended(Box::new(outcome)))
            }
            PlanEnd::Skipped => Ok(ended(&[])),
            PlanEnd::Planned => {
                let (level, plan_needed) = self.ticket.effort.as_deref().map_or_else(
                    || (self.project.effort.default, false),
                    |e| (e.level, e.plan_needed.unwrap_or(false)),
                );
                Ok(ended(&[
                    ("level", json!(level)),
                    ("plan_needed", json!(plan_needed)),
                    ("plan", json!(self.read_plan())),
                ]))
            }
        }
    }

    /// Run the checks, with the agent fixing failures, until they pass.
    async fn checks_until_green(&mut self) -> Result<Exec> {
        loop {
            // Shown on the page, and what the scheduler holds a slot by.
            self.ticket.state = State::Checking;
            let end = Box::pin(self.check()).await?;
            self.save()?;
            if end == StepEnd::ChecksPassed {
                return Ok(ended(&[("passed", json!(true))]));
            }
            if self.worker == Some(false) {
                // The agent fixes the failure once the ticket has a slot.
                return Ok(Exec::Yield);
            }
        }
    }

    /// A second look at the change, as the project's `review.self` says.
    async fn review_step(&mut self) -> Result<Exec> {
        if !self.project.review.self_review.is_on() || self.ticket.self_reviewed {
            return Ok(ended(&[("changed", json!(false))]));
        }
        if Box::pin(self.self_review()).await? == StepEnd::Changed {
            Box::pin(self.checks_until_green()).await?;
            return Ok(ended(&[("changed", json!(true))]));
        }
        Ok(ended(&[("changed", json!(false))]))
    }

    /// Push and open or update the pull request. A branch the push
    /// preparation changed goes through the checks again first.
    async fn publish_step(&mut self) -> Result<Exec> {
        for _ in 0..MAX_PUBLISH_ROUNDS {
            self.ticket.state = State::Publishing;
            if let StepEnd::Published(pr) = Box::pin(self.publish()).await? {
                return Ok(ended(&[("pull_request", json!(pr))]));
            }
            if let Exec::Yield = Box::pin(self.checks_until_green()).await? {
                return Ok(Exec::Yield);
            }
        }
        Err(blocked("the branch kept changing on the way to the push"))
    }

    /// Answer review feedback in the ticket's session.
    async fn address_step(&mut self) -> Result<Exec> {
        if Box::pin(self.address_review()).await? == StepEnd::NoFeedback {
            Box::pin(self.guide()).await?;
        }
        Ok(ended(&[]))
    }

    /// Post what the agent steps found on the issue.
    async fn post_analysis(&mut self) -> Result<Exec> {
        let worktree = self.worktree()?;
        let file = read_analysis(&worktree)?;
        let text = if file.trim().is_empty() {
            self.ticket.summary.clone().unwrap_or_default()
        } else {
            file
        };
        if text.trim().is_empty() {
            return Err(blocked(
                "there is no analysis to post: no agent step wrote one",
            ));
        }
        let body = format!("Amaru's analysis of this issue:\n\n{}", text.trim());
        self.comment_on_issue(&body).await?;
        Ok(ended(&[]))
    }
}
