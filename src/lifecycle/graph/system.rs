//! System steps: the daemon's own pipeline steps, run as workflow steps.
//!
//! Each one calls the built-in step of the lifecycle, and turns the
//! `StepEnd` that step returns into an outcome. Their loops stay theirs:
//! checks still go back to the agent to fix, up to the project's fix
//! rounds.

use super::{Exec, agent::Task, shown};
use crate::{
    lifecycle::{
        Job, StepEnd, analyze::read_analysis, backport::Backported, blocked, plan::PlanEnd,
        promote::Drafts,
    },
    ticket::{Kind, Owed, State},
    workflow::{
        model::{Graph, NodeKind, SystemAction, SystemStep},
        plan::{Outcome, OutcomeKind, Question, StepStatus},
        records::Run,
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

/// The agent did its work: what it reported goes to later steps.
fn reported(summary: String) -> Exec {
    Exec::Ended(Box::new(Outcome {
        summary,
        ..Outcome::of(OutcomeKind::Completed)
    }))
}

/// Whether a step reads the comment of a rejection that sent the run back
/// to it as guidance, given when the person answers: a system step that takes
/// guidance does. Any other step finds it with its answers.
pub(super) fn rejection_is_guidance(kind: &NodeKind) -> bool {
    kind.action().is_some_and(takes_guidance)
}

/// Whether guidance takes a turn before the step's own work. The implement step
/// decides that itself, a cherry-pick starts the branch, and reviewers get it in
/// their prompts, as nobody changes the branch they read. A discussion's
/// `await_guidance` step does no work of its own: the user's next message
/// settles it.
const fn takes_guidance(action: SystemAction) -> bool {
    !matches!(
        action,
        SystemAction::Implement
            | SystemAction::CherryPick
            | SystemAction::AwaitReview
            | SystemAction::AwaitGuidance
            | SystemAction::Review
            | SystemAction::PostReview
            | SystemAction::RetryBuild
            | SystemAction::ReportBuild
    )
}

impl Job<'_> {
    pub(super) async fn system_step(&mut self, t: &Task<'_>, spec: &SystemStep) -> Result<Exec> {
        let step = spec.action;
        let action = shown::acting(&self.ticket, step);
        if takes_guidance(action) && !self.goes_without_slot(action) {
            // The step's own work follows whatever the guidance changed.
            Box::pin(self.guide("")).await?;
        }
        match action {
            SystemAction::Plan => Box::pin(self.plan_step()).await,
            SystemAction::Implement => Box::pin(self.implement_step(t)).await,
            SystemAction::Analyze => Box::pin(self.analyze_step(t)).await,
            SystemAction::RunChecks => Box::pin(self.checks_until_green()).await,
            SystemAction::SelfReview => Box::pin(self.review_step()).await,
            SystemAction::Publish if step == SystemAction::AwaitReview => {
                Box::pin(self.refresh_step()).await
            }
            SystemAction::Publish => Box::pin(self.publish_step()).await,
            SystemAction::AwaitReview | SystemAction::AwaitGuidance => Ok(Exec::Wait),
            SystemAction::AddressReview => Box::pin(self.address_step()).await,
            SystemAction::PostAnalysis => Box::pin(self.post_analysis()).await,
            SystemAction::Review => Box::pin(self.pull_review_step(t)).await,
            SystemAction::PostReview => Box::pin(self.post_review_step()).await,
            SystemAction::CherryPick => Box::pin(self.cherry_pick_step()).await,
            SystemAction::RetryBuild | SystemAction::ReportBuild => {
                Box::pin(self.build_step(t, spec)).await
            }
            // It reads the run's drafts: `execute` calls `promote_step`.
            SystemAction::Promote => anyhow::bail!("promote runs with its run"),
        }
    }

    async fn analyze_step(&mut self, t: &Task<'_>) -> Result<Exec> {
        let brief = self.brief(t)?;
        let summary = Box::pin(self.analyze(&brief.notes)).await?;
        Ok(reported(summary))
    }

    async fn cherry_pick_step(&mut self) -> Result<Exec> {
        Ok(match self.cherry_pick().await? {
            Backported::Clean => ended(&[("result", json!("clean"))]),
            Backported::Nothing => ended(&[("result", json!("nothing"))]),
            Backported::Conflicts { command, files } => ended(&[
                ("result", json!("conflicts")),
                ("command", json!(command)),
                ("conflicts", json!(files.join(", "))),
            ]),
        })
    }

    /// A self review or publish step that follows or came back to run remote
    /// checks holds no worker slot. Guidance that came meanwhile waits:
    /// `step_state` of this or the next step then asks for a slot for the turn.
    fn goes_without_slot(&self, action: SystemAction) -> bool {
        self.worker == Some(false)
            && matches!(action, SystemAction::SelfReview | SystemAction::Publish)
    }

    async fn build_step(&mut self, t: &Task<'_>, spec: &SystemStep) -> Result<Exec> {
        if spec.action == SystemAction::RetryBuild {
            return self.retry_build_step().await;
        }
        self.report_build_step(t, &spec.labels).await
    }

    /// Give the failed jobs another try. The run waits for them; a poll ends the
    /// wait (`build::poll`).
    async fn retry_build_step(&mut self) -> Result<Exec> {
        if let Some(passed) = self.retry_build().await? {
            return Ok(ended(&[("passed", json!(passed))]));
        }
        self.ticket.reason = Some("the second try of the failed jobs".into());
        self.save()?;
        Ok(Exec::Wait)
    }

    async fn report_build_step(&mut self, t: &Task<'_>, labels: &[String]) -> Result<Exec> {
        let steps = self.svc.store.steps(t.run.id)?;
        let this = steps.iter().find(|s| s.id == t.step.id);
        let before = this.and_then(|s| steps.iter().find(|b| Some(b.id) == s.from_step));
        let stopped = before
            .and_then(|s| s.outcome.as_ref())
            .filter(|o| o.kind != OutcomeKind::Completed);
        let why = stopped.map(|o| o.error.as_deref().unwrap_or(&o.summary));
        let issue = self.report_build(why, labels).await?;
        Ok(ended(&[("issue", json!(issue))]))
    }

    async fn pull_review_step(&mut self, t: &Task<'_>) -> Result<Exec> {
        let named = t.node.kind.named_agent();
        Ok(reported(Box::pin(self.review_pull(named)).await?))
    }

    async fn post_review_step(&mut self) -> Result<Exec> {
        let posted = self.post_review().await?;
        Ok(ended(&[
            ("verdict", json!(posted.verdict)),
            ("round", json!(posted.round)),
            ("more", json!(posted.more)),
        ]))
    }

    /// Have the agent work on the issue. Guidance on a step that already
    /// began takes its turn; a fresh start takes it into the prompt.
    async fn implement_step(&mut self, t: &Task<'_>) -> Result<Exec> {
        let brief = self.brief(t)?;
        if brief.first {
            // Another step's report: a stop before this step reports must not
            // be taken for it.
            self.ticket.summary = None;
            self.save()?;
        }
        if brief.first || !Box::pin(self.guide(&brief.notes)).await? {
            // A struggling level escalated (#31): redo this step from the top,
            // with the stronger agent in the fresh session escalation set up.
            if Box::pin(self.implement(&brief)).await? {
                return Ok(Exec::Yield);
            }
        }
        // Saved with the ticket when the step ends: a later step that says
        // nothing about it must not make the work complete.
        self.ticket.partial_in = (!self.ticket.complete).then_some(t.run.id);
        self.save()?;
        Ok(reported(self.ticket.summary.clone().unwrap_or_default()))
    }

    /// Put the ticket in `state`, which the page shows and the scheduler
    /// picks a worker slot by. False when the job must stop here because its
    /// slot does not fit that state.
    fn enter(&mut self, state: State) -> Result<bool> {
        self.ticket.state = state;
        self.save()?;
        Ok(self.slot_fits())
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
                let plan = self.read_plan().await?;
                let (level, plan_needed) = self.ticket.effort.as_deref().map_or_else(
                    || (self.project.effort.default, false),
                    |e| (e.level, e.plan_needed.unwrap_or(false)),
                );
                Ok(ended(&[
                    ("level", json!(level)),
                    ("plan_needed", json!(plan_needed)),
                    ("plan", json!(plan)),
                ]))
            }
        }
    }

    /// Run the checks, with the agent fixing failures, until they pass. Each
    /// check run and each fix takes the slot it needs, and no more: remote
    /// checks hold none while they run.
    async fn checks_until_green(&mut self) -> Result<Exec> {
        while self.enter(State::Checking)? {
            let end = Box::pin(self.check()).await?;
            self.save()?;
            if end == StepEnd::ChecksPassed {
                return Ok(ended(&[("passed", json!(true))]));
            }
        }
        Ok(Exec::Yield)
    }

    /// Run the checks this step owes, if any. False when the step has to
    /// yield first; `Ticket::recheck` brings it back here.
    async fn settle_recheck(&mut self) -> Result<bool> {
        if !self.ticket.recheck.is_due() {
            return Ok(true);
        }
        let ran = Box::pin(self.checks_until_green()).await?;
        Ok(!matches!(ran, Exec::Yield))
    }

    /// A second look at the change, as the project's `review.self` says.
    async fn review_step(&mut self) -> Result<Exec> {
        let mut changed = self.ticket.recheck.is_due();
        if !self.settle_recheck().await? {
            return Ok(Exec::Yield);
        }
        if self.project.review.self_review.is_on() && !self.ticket.self_reviewed {
            if !self.enter(State::SelfReview)? {
                return Ok(Exec::Yield);
            }
            changed |= Box::pin(self.self_review()).await? == StepEnd::Changed;
            if !self.settle_recheck().await? {
                return Ok(Exec::Yield);
            }
        }
        Ok(ended(&[("changed", json!(changed))]))
    }

    /// Push and open or update the pull request. A branch that guidance or
    /// the push preparation changed goes through the checks again first.
    async fn publish_step(&mut self) -> Result<Exec> {
        for _ in 0..MAX_PUBLISH_ROUNDS {
            if !self.settle_recheck().await? || !self.enter(State::Publishing)? {
                return Ok(Exec::Yield);
            }
            if let StepEnd::Published(pr) = Box::pin(self.publish()).await? {
                self.ticket.refresh = Owed::NotNeeded;
                return Ok(ended(&[("pull_request", json!(pr))]));
            }
            self.ticket.recheck = Owed::Due;
            self.save()?;
        }
        Err(blocked("the branch kept changing on the way to the push"))
    }

    /// Publish a stacked branch again after its base moved, then go back to
    /// waiting for the review: the run stays at this step throughout.
    async fn refresh_step(&mut self) -> Result<Exec> {
        if let Exec::Yield = Box::pin(self.publish_step()).await? {
            return Ok(Exec::Yield);
        }
        self.transition(State::AwaitingReview)?;
        Ok(Exec::Wait)
    }

    /// Answer review feedback in the ticket's session.
    async fn address_step(&mut self) -> Result<Exec> {
        if Box::pin(self.address_review()).await? == StepEnd::NoFeedback {
            Box::pin(self.guide("")).await?;
        }
        Ok(ended(&[]))
    }

    /// Post what the agent steps found on the issue.
    async fn post_analysis(&mut self) -> Result<Exec> {
        let worktree = self.worktree()?;
        let file = read_analysis(self.site(), &worktree).await?;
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
        self.comment_analysis(&text).await?;
        Ok(ended(&[]))
    }
}

/// A text output of a step, trimmed; `None` when empty or missing.
fn text_output(outcome: &Outcome, name: &str) -> Option<String> {
    let text = outcome.outputs.get(name)?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

impl Job<'_> {
    /// Open the upstream pull request for work done on the fork, from the
    /// drafts a person approved. A ticket promoted already ends at once, so
    /// running the step again opens nothing twice. Never waits: the engine
    /// only knows how to end a review wait.
    pub(super) async fn promote_step(&mut self, run: &Run, graph: &Graph) -> Result<Exec> {
        if let Some(pr) = Box::pin(self.promoted_already()).await? {
            return Ok(ended(&[("pull_request", json!(pr))]));
        }
        let drafts = self.drafts(run, graph)?;
        let fork_pr = Box::pin(self.start_promotion()).await?;
        Box::pin(self.ensure_upstream_issue(&drafts)).await?;
        for _ in 0..MAX_PUBLISH_ROUNDS {
            self.ticket.state = State::Publishing;
            if let Some(pr) = Box::pin(self.promote(fork_pr, &drafts)).await? {
                return Ok(ended(&[("pull_request", json!(pr))]));
            }
            if let Exec::Yield = Box::pin(self.checks_until_green()).await? {
                return Ok(Exec::Yield);
            }
        }
        Err(blocked("the branch kept changing on the way to the push"))
    }

    /// The upstream texts: the outputs of the run's latest completed agent
    /// step that declares a `pr_body`, whatever the step is called.
    fn drafts(&self, run: &Run, graph: &Graph) -> Result<Drafts> {
        let steps = self.svc.store.steps(run.id)?;
        let declares = |node: &str| {
            matches!(graph.node(node).map(|n| &n.kind),
                Some(NodeKind::Agent(a)) if a.outputs.iter().any(|f| f.name == "pr_body"))
        };
        let latest = steps
            .into_iter()
            .rev()
            .filter(|s| s.status == StepStatus::Done && declares(&s.node))
            .find_map(|s| s.outcome);
        let missing = || blocked("no step wrote the upstream text: nothing to promote");
        let outcome = latest.ok_or_else(missing)?;
        let drafts = Drafts {
            upstream_title: text_output(&outcome, "upstream_title"),
            upstream_body: text_output(&outcome, "upstream_body"),
            pr_body: text_output(&outcome, "pr_body").ok_or_else(missing)?,
        };
        // A fork issue needs the texts of the upstream issue it opens, until
        // that issue exists: then the prompt tells the agent to leave them out.
        if matches!(self.ticket.kind, Kind::Fork(_)) && self.ticket.upstream_issue().is_none() {
            crate::lifecycle::promote::issue_drafts(&drafts)?;
        }
        Ok(drafts)
    }
}
