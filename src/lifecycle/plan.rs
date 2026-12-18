//! The plan phase, shared by the classic pipeline and the workflow engine
//! (#29). Before the implementation starts, a triage turn decides how much
//! effort the ticket is worth and whether it needs a plan, and a planner turn
//! writes the plan when one is wanted. Neither changes any files: the plan is
//! kept in `.amaru/plan.md`, outside the branch, for the later turns to read.

use super::{Cancelled, Job, Phase, blocked, turn::as_refs};
use crate::{
    contract::{Report, StepOutcome, StepReport},
    settings::{Adaptive, Level, SelfReview},
    ticket::{EffortSource, Goal, State},
};
use anyhow::{Context, Result};
use serde_json::json;

/// Where the plan is kept, under the worktree. Excluded from git, like the
/// analysis file, so later turns and sessions read it but it never ships.
pub const PLAN_FILE: &str = ".amaru/plan.md";

/// What the three effort levels mean, for the triage prompt.
pub(super) const LEVELS: &str = "- **lite**: a small, well-understood, low-risk change — the least effort.\n\
    - **balanced**: a normal change — the default.\n\
    - **max**: a large, risky or uncertain change, or one that touches many parts — the most effort.";

/// How the plan phase ended.
pub(super) enum PlanEnd {
    /// Triage and/or the planner ran (or there was nothing to do but the
    /// phase applies): the ticket goes on to implement.
    Planned,
    /// The ticket has no plan phase (a discussion, an adopted ticket, an
    /// analysis goal, or a terminal ticket).
    Skipped,
    /// The planner needs a person to answer before the work can start.
    NeedsInput(Vec<String>),
}

impl Job<'_> {
    /// Run the plan phase: triage the effort when it is wanted, then write a
    /// plan when the project or a person asks for one.
    pub(super) async fn plan_phase(&mut self) -> Result<PlanEnd> {
        // Analysis goals and terminal tickets have no plan phase. Discussions
        // and adopted tickets run workflows without a plan step, so they never
        // reach here.
        if self.ticket.goal() != Goal::Implement || self.ticket.state.is_terminal() {
            return Ok(PlanEnd::Skipped);
        }
        let assessed = self.ticket.effort.as_ref().and_then(|e| e.plan_needed);
        if assessed.is_none() && self.triage_needed() {
            self.run_triage().await?;
        }
        if self.should_plan()
            && let Some(questions) = self.run_planner().await?
        {
            return Ok(PlanEnd::NeedsInput(questions));
        }
        Ok(PlanEnd::Planned)
    }

    /// Whether the plan phase would do anything for this ticket, so the
    /// classic path enters `Planning` instead of going straight to
    /// `Implementing`. A project that does not opt in never sees it.
    pub(super) fn needs_plan_phase(&self) -> bool {
        self.ticket.goal() == Goal::Implement && (self.triage_needed() || self.should_plan())
    }

    /// Whether a triage turn should judge the ticket's effort: the level was
    /// not set by a person, and the project leaves the level or the plan to
    /// the ticket.
    fn triage_needed(&self) -> bool {
        // A person's level is final: no triage.
        if self
            .ticket
            .effort
            .as_ref()
            .is_some_and(|e| e.source == EffortSource::User)
        {
            return false;
        }
        let project = self.project;
        let adaptive_plan = project.plan == Adaptive::Adaptive;
        let adaptive_review =
            project.review.self_review == SelfReview::Adaptive && self.ticket.effort.is_none();
        // Several levels only warrant triage when an agent can judge them;
        // the adaptive modes require a triage agent at validation.
        let many = self.many_levels() && project.effort.triage.is_some();
        adaptive_plan || adaptive_review || many
    }

    /// Whether the project assigns agents to more than one effort level, so
    /// the level matters and triage picks it.
    fn many_levels(&self) -> bool {
        let agents = &self.project.effort.agents;
        let mut levels: Vec<Level> = [&agents.plan, &agents.implement, &agents.review]
            .into_iter()
            .flat_map(|m| m.keys().copied())
            .collect();
        levels.sort_unstable();
        levels.dedup();
        levels.len() > 1
    }

    /// Whether a plan is written: the project always plans, the ticket's
    /// effort says to, or a person (or a handover) asked for one.
    fn should_plan(&self) -> bool {
        let plan_needed = self.ticket.effort.as_ref().and_then(|e| e.plan_needed);
        match self.project.plan {
            Adaptive::On => true,
            Adaptive::Adaptive | Adaptive::Off => plan_needed == Some(true),
        }
    }

    /// Run the triage turn, falling back to the default effort when it fails
    /// so a shaky judgement never stops the work.
    async fn run_triage(&mut self) -> Result<()> {
        let Some(agent) = self.project.effort.triage.clone() else {
            // Several levels are configured but no agent judges them: carry on
            // at the default rather than guessing.
            return self.triage_fallback("no triage agent is configured").await;
        };
        let mut vars = self.issue_vars();
        vars.push(("levels".into(), LEVELS.to_owned()));
        let prompt = self.svc.prompts.text("triage_plan", &as_refs(&vars));
        match self.triage_turn(&agent, &prompt).await {
            Ok(report) => self.apply_triage(&report),
            Err(e) if e.is::<Cancelled>() => Err(e),
            Err(e) => self.triage_fallback(&format!("{e:#}")).await,
        }
    }

    /// Record what triage judged: the level, clamped to the project's
    /// ceiling, and whether a plan is needed, with the `EFFORT_ASSESSED` event.
    fn apply_triage(&mut self, report: &StepReport) -> Result<()> {
        let judged = report.level.unwrap_or(self.project.effort.default);
        let level = judged.min(self.project.effort.max);
        let ceiling = level != judged;
        let mut reasons = report.reasons.clone();
        if reasons.is_empty() && !report.summary.trim().is_empty() {
            reasons.push(report.summary.trim().to_owned());
        }
        self.ticket
            .raise_effort(level, EffortSource::Triage, reasons);
        let plan_needed = report.plan_needed.unwrap_or(false);
        if let Some(effort) = self.ticket.effort.as_mut() {
            effort.plan_needed = Some(plan_needed);
        }
        self.save()?;
        let effort = self.ticket.effort.clone().unwrap_or_default();
        self.event(
            "EFFORT_ASSESSED",
            &super::effort_assessed("plan", &effort, ceiling),
        )?;
        self.log(&format!(
            "triaged at {level} effort, plan {}",
            if plan_needed { "needed" } else { "not needed" }
        ));
        Ok(())
    }

    /// Triage could not judge the ticket: use the project's default effort,
    /// record why, and explain on the issue why going on is safe.
    async fn triage_fallback(&mut self, reason: &str) -> Result<()> {
        let level = self.project.effort.default.min(self.project.effort.max);
        let reasons = vec![format!("triage failed: {reason}")];
        self.ticket
            .raise_effort(level, EffortSource::Default, reasons);
        if let Some(effort) = self.ticket.effort.as_mut()
            && effort.plan_needed.is_none()
        {
            effort.plan_needed = Some(false);
        }
        self.save()?;
        let effort = self.ticket.effort.clone().unwrap_or_default();
        let mut payload = super::effort_assessed("plan", &effort, false);
        payload["triage_failed"] = json!(true);
        self.event("EFFORT_ASSESSED", &payload)?;
        self.log(&format!(
            "triage failed ({reason}); using the default effort {level}"
        ));
        let body = format!(
            "Amaru could not triage the effort for this issue ({reason}). It is going on at the \
             default effort ({level}), which is safe: the work still runs through the project's \
             checks and review."
        );
        let (repo, number) = (self.ticket.repo.clone(), self.ticket.number);
        self.svc.source.comment(&repo, number, &body).await
    }

    /// Run the planner turn, save its plan and surface its essential
    /// questions; `Some(questions)` when it needs a person before it can plan.
    async fn run_planner(&mut self) -> Result<Option<Vec<String>>> {
        let agent = self.phase_agent(Phase::Plan)?;
        let prompt = self.svc.prompts.text("plan", &as_refs(&self.issue_vars()));
        let report = self.plan_turn(&agent, &prompt).await?;
        let essential: Vec<String> = report
            .questions
            .iter()
            .filter(|q| q.essential && !q.text.trim().is_empty())
            .map(|q| q.text.trim().to_owned())
            .collect();
        if report.outcome == StepOutcome::NeedsInput && !essential.is_empty() {
            self.event("PLAN_NEEDS_INPUT", &json!({ "questions": essential }))?;
            return Ok(Some(essential));
        }
        if let Some(plan) = report
            .plan
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            self.save_plan(plan).await?;
            self.event("PLAN_WRITTEN", &json!({ "summary": report.summary }))?;
            self.log("wrote a plan for the implementation");
        }
        Ok(None)
    }

    /// Write the plan to the worktree, outside the branch, for later turns.
    pub(super) async fn save_plan(&self, plan: &str) -> Result<()> {
        let path = self.worktree()?.join(PLAN_FILE);
        self.site()
            .write(&path, format!("{}\n", plan.trim()).as_bytes(), 0o644)
            .await
    }

    /// The plan an earlier turn wrote, if there is one. Read through the
    /// Site so that a plan on a remote host is fetched from the host.
    /// A missing file is an empty plan; a Site error (including `HostGone`)
    /// and invalid UTF-8 propagate.
    pub(super) async fn read_plan(&self) -> Result<String> {
        let Ok(worktree) = self.worktree() else {
            return Ok(String::new());
        };
        match self.site().read(&worktree.join(PLAN_FILE)).await? {
            Some(data) => Ok(String::from_utf8(data)
                .with_context(|| format!("{PLAN_FILE} is not valid UTF-8"))?),
            None => Ok(String::new()),
        }
    }

    /// Remove the plan, so the ticket plans afresh after a handover.
    pub(super) async fn clear_plan(&self) -> Result<()> {
        let Ok(worktree) = self.worktree() else {
            return Ok(());
        };
        self.site().remove(&worktree.join(PLAN_FILE)).await
    }

    /// The `## The plan` section for an implement or step prompt, empty when
    /// there is no plan.
    pub(super) async fn plan_section(&self) -> Result<String> {
        let plan = self.read_plan().await?;
        if plan.trim().is_empty() {
            return Ok(String::new());
        }
        Ok(format!(
            "\n## The plan\n\n{}\n\nFollow this plan; if it is wrong, say where in your summary.\n",
            plan.trim()
        ))
    }

    /// The classic path's plan step: run the plan phase and go on to
    /// implement, or stop for an answer the planner needs.
    pub(super) async fn plan(&mut self) -> Result<State> {
        match Box::pin(self.plan_phase()).await? {
            PlanEnd::NeedsInput(questions) => {
                let list = questions
                    .iter()
                    .map(|q| format!("- {q}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let body = format!("Amaru needs answers before it can plan this work:\n\n{list}");
                let (repo, number) = (self.ticket.repo.clone(), self.ticket.number);
                self.svc.source.comment(&repo, number, &body).await?;
                Err(blocked(format!(
                    "waiting for an answer: {}",
                    questions.join(" ")
                )))
            }
            PlanEnd::Planned | PlanEnd::Skipped => Ok(State::Implementing),
        }
    }

    /// When an implement turn hands its work back to plan, go back to the plan
    /// phase once: mark a plan needed, drop the stale plan, and remember it so
    /// the ticket does not loop.
    pub(super) async fn handover_to_plan(&mut self, report: &Report) -> Result<Replan> {
        let Some(handover) = report
            .handover
            .as_ref()
            .filter(|h| h.to.trim().eq_ignore_ascii_case("plan"))
        else {
            return Ok(Replan::No);
        };
        // The implement turn always assessed the effort first, so it is set.
        let Some(effort) = self.ticket.effort.as_mut().filter(|e| !e.replanned) else {
            // A second handover after a re-plan: the level is out of its depth.
            self.log("the agent asked to plan again, but it already did once");
            return Ok(Replan::Exhausted);
        };
        effort.plan_needed = Some(true);
        effort.replanned = true;
        self.clear_plan().await?;
        self.save()?;
        self.event(
            "HANDOVER",
            &json!({ "from": "implement", "to": "plan", "reason": handover.reason }),
        )?;
        self.log("the agent handed the work back to plan: planning again");
        Ok(Replan::Yes)
    }
}

/// What an implement turn's handover to plan comes to.
pub(super) enum Replan {
    /// Go back to the plan phase and re-plan.
    Yes,
    /// Already re-planned once: the level struggles, so escalate if it can.
    Exhausted,
    /// Not a handover to plan.
    No,
}
