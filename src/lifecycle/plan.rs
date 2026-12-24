//! The plan phase, run as the first step of a workflow (#29). Before the
//! implementation starts, a triage turn decides how much effort the ticket is
//! worth and whether it needs a plan, and a planner turn writes the plan when
//! one is wanted. Neither changes any files: the plan is kept in
//! `.amaru/plan.md`, outside the branch, for the later turns to read.

use super::{Blocked, Job, Phase, turn::as_refs};
use crate::{
    contract::{StepOutcome, StepReport},
    settings::{Adaptive, Level, SelfReview},
    ticket::{EffortSource, Goal},
};
use anyhow::Result;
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
        let will_triage = assessed.is_none() && self.triage_needed();
        if !will_triage && !self.should_plan() {
            return Ok(PlanEnd::Planned);
        }
        // Plan is the first turn that reads the issue, so screen it and write
        // the context files to `.amaru/context/`, once for the triage and
        // planner turns that follow (their `{{context_manifest}}` lists them).
        Box::pin(self.prepare_agent_input()).await?;
        if will_triage {
            self.run_triage().await?;
        }
        if self.should_plan()
            && let Some(questions) = self.run_planner().await?
        {
            return Ok(PlanEnd::NeedsInput(questions));
        }
        Ok(PlanEnd::Planned)
    }

    /// Whether a triage turn should judge the ticket's effort: the project
    /// leaves the level or the plan to the ticket. A person's level is final,
    /// but triage still decides a plan they left on automatic.
    fn triage_needed(&self) -> bool {
        let effort = self.ticket.effort.as_ref();
        let project = self.project;
        let adaptive_plan = project.plan == Adaptive::Adaptive;
        // A person's level is final, so no triage to pick one. But when they
        // left the plan on automatic (`plan_needed` is `None`) on an adaptive
        // project, triage still runs to decide the plan: `raise_effort` leaves
        // a person's level alone, so it only sets the plan.
        if effort.is_some_and(|e| e.source == EffortSource::User) {
            return adaptive_plan && effort.and_then(|e| e.plan_needed).is_none();
        }
        let adaptive_review =
            project.review.self_review == SelfReview::Adaptive && effort.is_none();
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

    /// Whether a plan is written: the project always plans (`on`), triage asked
    /// for one (`adaptive`), or — when the project opted out (`off`) — a person
    /// asked for one for this ticket. `off` ignores triage's judgement, so a
    /// project that opted out never plans on its own.
    fn should_plan(&self) -> bool {
        let effort = self.ticket.effort.as_ref();
        match self.project.plan {
            Adaptive::On => true,
            Adaptive::Adaptive => effort.and_then(|e| e.plan_needed) == Some(true),
            Adaptive::Off => effort
                .is_some_and(|e| e.source == EffortSource::User && e.plan_needed == Some(true)),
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
            // The agent ran but could not judge (no result, a timeout): go on at
            // the default effort. Infrastructure errors (a signed-out agent, a
            // store error, a stall) are not a block, so they propagate and the
            // scheduler retries the ticket rather than guessing an effort.
            Err(e) => match e.downcast::<Blocked>() {
                Ok(Blocked(reason)) => self.triage_fallback(&reason).await,
                Err(other) => Err(other),
            },
        }
    }

    /// Record what triage judged: the level, clamped to the project's
    /// ceiling, and whether a plan is needed, with the `EFFORT_ASSESSED` event.
    fn apply_triage(&mut self, report: &StepReport) -> Result<()> {
        let judged = report.level.unwrap_or(self.project.effort.default);
        let level = judged.min(self.project.effort.max);
        let reasons = Self::triage_reasons(report);
        // A person's level is final: `raise_effort` leaves it, its source and
        // its reasons alone, and triage only decides the plan. Report what triage
        // did — no ceiling, the level the ticket runs at, triage's own reasons —
        // so the event and the log do not misreport a person's level.
        let by_user = self
            .ticket
            .effort
            .as_ref()
            .is_some_and(|e| e.source == EffortSource::User);
        self.ticket
            .raise_effort(level, EffortSource::Triage, false, reasons.clone());
        let plan_needed = report.plan_needed.unwrap_or(false);
        if let Some(effort) = self.ticket.effort.as_mut() {
            effort.plan_needed = Some(plan_needed);
        }
        self.save()?;
        let ran_at = self.ticket.effort_level(self.project);
        let mut effort = self.ticket.effort.clone().unwrap_or_default();
        let ceiling = if by_user {
            effort.reasons = reasons;
            false
        } else {
            level != judged
        };
        self.event(
            "EFFORT_ASSESSED",
            &super::effort_assessed("plan", &effort, ceiling),
        )?;
        let plan = if plan_needed { "needed" } else { "not needed" };
        self.log(&format!("triaged at {ran_at} effort, plan {plan}"));
        Ok(())
    }

    /// Triage's own reasons, or its summary when it gave none.
    fn triage_reasons(report: &StepReport) -> Vec<String> {
        let mut reasons = report.reasons.clone();
        if reasons.is_empty() && !report.summary.trim().is_empty() {
            reasons.push(report.summary.trim().to_owned());
        }
        reasons
    }

    /// Triage could not judge the ticket: fall back to the project's default
    /// effort (a person's level stands), record why, and explain on the issue
    /// why going on is safe.
    async fn triage_fallback(&mut self, reason: &str) -> Result<()> {
        let default = self.project.effort.default.min(self.project.effort.max);
        let reasons = vec![format!("triage failed: {reason}")];
        self.ticket
            .raise_effort(default, EffortSource::Default, false, reasons);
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
        // `raise_effort` leaves a person's level alone, so report the level the
        // ticket actually runs at, not the default it would otherwise use.
        let level = self.ticket.effort_level(self.project);
        let which = if effort.source == EffortSource::User {
            "the level a person set"
        } else {
            "the default effort"
        };
        self.log(&format!("triage failed ({reason}); using {which} {level}"));
        let body = format!(
            "Amaru could not triage the effort for this issue ({reason}). It is going on at \
             {which} ({level}), which is safe: the work still runs through the project's \
             checks and review."
        );
        super::comment_on(self.svc, &self.ticket, &body).await
    }

    /// Run the planner turn, save its plan and surface its essential
    /// questions; `Some(questions)` when it needs a person before it can plan.
    async fn run_planner(&mut self) -> Result<Option<Vec<String>>> {
        let agent = self.phase_agent(Phase::Plan)?;
        let prompt = self.svc.prompts.text("plan", &as_refs(&self.issue_vars()));
        // A person may answer the planner's essential question (on the web page
        // or in a comment); fold it into the next planner turn's prompt, as the
        // first implement turn and the analysis turn do with guidance.
        let prompt = self.with_guidance(prompt)?;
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

    /// Write the plan to the worktree, outside the branch, for later turns:
    /// through the ticket's site, as the worktree may be on a host.
    async fn save_plan(&self, plan: &str) -> Result<()> {
        let file = self.worktree()?.join(PLAN_FILE);
        let text = format!("{}\n", plan.trim());
        self.site().write(&file, text.as_bytes(), 0o644).await
    }

    /// The plan an earlier turn wrote, if there is one. A missing plan is the
    /// normal case (no plan was written, or a recreated worktree lost it, so the
    /// turn goes on without one); any other read error is logged, not hidden.
    /// Read through the ticket's site; a lost host is an error like the
    /// turn's other reads.
    pub(super) async fn read_plan(&self) -> Result<String> {
        // A person who turned the plan off for this ticket (`plan_needed` is
        // `Some(false)`) means it, unless the project always plans (`on`):
        // ignore any file a finished plan step left — which happens when the
        // choice lands while the planner runs — so the implement prompt, the
        // workflow step agents and the handover note all match the page.
        if self.project.plan != Adaptive::On
            && self
                .ticket
                .effort
                .as_ref()
                .is_some_and(|e| e.plan_needed == Some(false))
        {
            return Ok(String::new());
        }
        let Ok(worktree) = self.worktree() else {
            return Ok(String::new());
        };
        match self.site().read(&worktree.join(PLAN_FILE)).await {
            Ok(plan) => Ok(plan
                .map(|p| String::from_utf8_lossy(&p).into_owned())
                .unwrap_or_default()),
            Err(e) if e.is::<crate::site::HostGone>() => Err(e),
            Err(e) => {
                self.log(&format!("cannot read {PLAN_FILE}: {e}"));
                Ok(String::new())
            }
        }
    }

    /// The `## The plan` section for an implement or step prompt, empty when
    /// there is no plan.
    pub(super) async fn plan_section(&self) -> Result<String> {
        Ok(plan_section(&self.read_plan().await?))
    }
}

/// The `## The plan` section for `plan`, empty when there is none.
fn plan_section(plan: &str) -> String {
    if plan.trim().is_empty() {
        return String::new();
    }
    format!(
        "\n## The plan\n\n{}\n\nFollow this plan; if it is wrong, say where in your summary.\n",
        plan.trim()
    )
}
