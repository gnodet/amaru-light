//! Agent steps: one turn of the step's agent under its execution contract.
//!
//! The agent decides how to reach the objective. The engine checks what it
//! reports against the step: a handover only to a declared step, the
//! outputs the step declares, and a block only for a reason a person must
//! act on. A report that fails a check goes back to the agent, up to
//! `MAX_CHALLENGES` times, and then fails the step.

use super::Exec;
use crate::{
    contract::{StepOutcome, StepReport},
    lifecycle::{
        Brief, Job,
        escalate::Struggle,
        settle::{MAX_CHALLENGES, objection},
        turn::{LEFT_OUT, Session, as_refs},
    },
    prompts::fill,
    workflow::{
        model::{
            AgentStep, Contract, EdgeOn, Field, FieldType, Graph, ImplementContract, Node,
            NodeKind, SessionMode,
        },
        plan::{Artifact, Handover, Outcome, OutcomeKind, Question, Step, StepStatus},
        records::{Intervention, InterventionStatus, Run, StepRun},
    },
};
use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use std::time::Duration;

/// The step an agent works on, and where it is.
pub(super) struct Task<'a> {
    pub run: &'a Run,
    pub graph: &'a Graph,
    pub node: &'a Node,
    pub step: &'a Step,
}

/// `**Label:** text`, or nothing for empty text.
fn line(label: &str, text: &str) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    format!("\n**{label}:** {}\n", text.trim())
}

/// A labelled list, or nothing for no items.
fn list(label: &str, items: &[String]) -> String {
    let items: Vec<String> = items
        .iter()
        .filter(|i| !i.trim().is_empty())
        .map(|i| format!("- {}", i.trim()))
        .collect();
    if items.is_empty() {
        return String::new();
    }
    format!("\n**{label}:**\n\n{}\n", items.join("\n"))
}

fn contract_vars(c: &Contract) -> Vec<(String, String)> {
    vec![
        ("objective".into(), c.objective.trim().to_owned()),
        ("scope".into(), line("Scope", &c.scope)),
        ("context".into(), line("Context", &c.context)),
        ("constraints".into(), list("Constraints", &c.constraints)),
        ("artifacts".into(), list("Expected artifacts", &c.artifacts)),
        ("criteria".into(), list("Done when", &c.criteria)),
        ("stop".into(), list("Stop and report when", &c.stop)),
    ]
}

/// The boundaries the workflow sets on top of the issue; empty for none.
fn own_contract(c: &ImplementContract) -> String {
    let set = [
        line("Scope", &c.scope),
        list("Constraints", &c.constraints),
        list("Done when", &c.criteria),
    ]
    .concat();
    if set.is_empty() {
        return set;
    }
    format!("\n## This project's workflow also asks\n{set}")
}

/// The `outputs` object the agent fills in, as an example.
fn outputs_shape(fields: &[Field]) -> String {
    let mut shape = Map::new();
    for f in fields {
        let kind = match f.kind {
            FieldType::Text => "text".to_owned(),
            FieldType::Number => "a number".to_owned(),
            FieldType::Boolean => "true or false".to_owned(),
            FieldType::Choice => format!("one of {}", f.options.join(", ")),
        };
        let required = if f.required { "required" } else { "optional" };
        let text = format!("{kind}, {required}: {}", f.description.trim());
        shape.insert(f.name.clone(), json!(text.trim_end_matches(": ")));
    }
    Value::Object(shape).to_string()
}

/// The steps this one may hand its work to.
fn handover_targets<'a>(graph: &'a Graph, node: &'a Node) -> Vec<&'a Node> {
    graph
        .outgoing(&node.id)
        .filter(|e| e.on == EdgeOn::Handover)
        .filter_map(|e| graph.node(&e.to))
        .collect()
}

fn handover_text(graph: &Graph, node: &Node, when: &[String]) -> String {
    let targets = handover_targets(graph, node);
    if targets.is_empty() {
        return "this step declares no step to hand over to, so never report it.".into();
    }
    let names: Vec<String> = targets
        .iter()
        .map(|n| format!("\"{}\" ({})", n.id, n.name))
        .collect();
    let mut text = format!(
        "put one of {} in \"handover.to\", with the context that step needs.",
        names.join(", ")
    );
    if !when.is_empty() {
        text.push_str(&format!(" Hand over when: {}.", when.join("; ")));
    }
    text
}

/// Why a reported output does not fit its field, if it does not.
pub(super) fn field_error(f: &Field, value: &Value) -> Option<String> {
    let fits = match f.kind {
        FieldType::Text => value.is_string(),
        FieldType::Number => value.is_number(),
        FieldType::Boolean => value.is_boolean(),
        FieldType::Choice => value
            .as_str()
            .is_some_and(|v| f.options.iter().any(|o| o.eq_ignore_ascii_case(v))),
    };
    (!fits).then(|| match f.kind {
        FieldType::Choice => format!(
            "the output \"{}\" must be one of {}",
            f.name,
            f.options.join(", ")
        ),
        kind => format!("the output \"{}\" must be {kind:?}", f.name).to_lowercase(),
    })
}

/// Why the report does not fit the step, if it does not.
fn step_error(graph: &Graph, node: &Node, spec: &AgentStep, report: &StepReport) -> Option<String> {
    if report.outcome == StepOutcome::Handover {
        let Some(h) = &report.handover else {
            return Some(
                "it reports \"handover\" without a \"handover\" saying to which step".into(),
            );
        };
        if !handover_targets(graph, node).iter().any(|n| n.id == h.to) {
            return Some(format!(
                "\"{}\" is not a step it may hand over to: {}",
                h.to,
                handover_text(graph, node, &[])
            ));
        }
    }
    for f in &spec.outputs {
        match report.outputs.get(&f.name) {
            Some(v) if !v.is_null() => {
                if let Some(why) = field_error(f, v) {
                    return Some(why);
                }
            }
            _ if f.required && report.outcome == StepOutcome::Completed => {
                return Some(format!("it does not report the output \"{}\"", f.name));
            }
            _ => {}
        }
    }
    None
}

/// The kind of outcome a report amounts to, and the reason it stopped.
fn kind_of(report: &StepReport) -> (OutcomeKind, Option<String>) {
    let essential = report.questions.iter().find(|q| q.essential);
    match report.outcome {
        StepOutcome::Completed => (OutcomeKind::Completed, None),
        StepOutcome::NeedsInput => essential.map_or((OutcomeKind::Completed, None), |q| {
            (OutcomeKind::NeedsInput, Some(q.text.clone()))
        }),
        StepOutcome::Blocked => {
            let why = report.blocker.as_ref().map_or_else(
                || report.summary.clone(),
                |b| format!("{} ({}): {}", report.summary.trim(), b.kind, b.detail),
            );
            (OutcomeKind::Blocked, Some(why))
        }
        StepOutcome::Failed => (OutcomeKind::Failed, Some(report.summary.clone())),
        StepOutcome::Handover => (OutcomeKind::Handover, None),
    }
}

/// The engine's record of an accepted report.
fn outcome(report: &StepReport) -> Outcome {
    let (kind, error) = kind_of(report);
    let artifacts = report.artifacts.iter().map(|a| Artifact {
        kind: a.kind.clone(),
        path: a.path.clone(),
        description: a.description.clone(),
    });
    let questions = report.questions.iter().map(|q| Question {
        text: q.text.clone(),
        essential: q.essential,
    });
    Outcome {
        kind,
        summary: report.summary.clone(),
        outputs: report.outputs.clone(),
        artifacts: artifacts.collect(),
        assumptions: report.assumptions.clone(),
        files: report.files.clone(),
        questions: questions.collect(),
        handover: report.handover.as_ref().map(|h| Handover {
            to: h.to.clone(),
            reason: h.reason.clone(),
            context: h.context.clone(),
        }),
        error,
    }
}

/// An answer a person gave, with the questions it answers.
fn answer_line(i: &Intervention) -> Option<String> {
    let r = i.response.as_ref()?;
    let answer = r["answer"].as_str().or_else(|| r["comment"].as_str())?;
    let asked: Vec<&str> = i.request["questions"]
        .as_array()
        .map(|q| q.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    Some(format!(
        "- {}\n  **Answer:** {}",
        asked.join(" "),
        answer.trim()
    ))
}

const fn session(mode: SessionMode) -> Session {
    match mode {
        SessionMode::Continue => Session::Ticket,
        SessionMode::Fresh => Session::Separate,
    }
}

/// Appended to the prompt of an implementation's agent step: a step that
/// commits gives the summary the pull request's description shows.
const STEP_DESCRIBES: &str = "\n\nWhen you commit changes in this step, Amaru shows your summary as the summary of the whole change in the pull request's description: write it for the whole change on the branch as it is now, not only for this step.";

/// Whether a step's agent follows the ticket's effort level: an agent step with
/// no explicit `agent`. A step that names its agent is the author's choice, and
/// never escalates onto another one (#31).
fn follows_level(node: &Node) -> bool {
    matches!(&node.kind, NodeKind::Agent(a) if a.agent.is_empty())
}

impl Job<'_> {
    pub(super) async fn agent_step(&mut self, t: &Task<'_>, spec: &AgentStep) -> Result<Exec> {
        self.timeout = spec
            .timeout_minutes
            .map(|m| Duration::from_secs(u64::from(m) * 60));
        let agent = self.step_agent(t.node)?.context("the step has no agent")?;
        let mode = session(spec.session);
        Box::pin(self.prepare_agent_input()).await?;
        let (prompt, drafts) = Box::pin(self.step_input(t, spec)).await?;
        let before = self.head().await?;
        let report = self.step_turn(&agent, &prompt, mode).await?;
        let (report, invalid) = Box::pin(self.challenge((t, spec), &agent, report)).await?;
        self.commit_leftovers("Complete the agent's changes")
            .await?;
        if let Some(why) = invalid {
            // A step whose agent follows the level, challenged to exhaustion, is
            // a struggling level: redo it at a stronger one, retrying this step
            // with the new agent in a fresh session (#31). A step with an
            // explicit agent keeps it, and fails as before.
            // The refused report is not on the ticket: `record_report` keeps
            // only an accepted one.
            let struggle = Struggle {
                refused: Some((&report.summary, &why)),
                ..Struggle::new("challenged to exhaustion")
            };
            if follows_level(t.node) && Box::pin(self.escalate(struggle)).await?.is_some() {
                return Ok(Exec::Yield);
            }
            let error = format!("the agent's result was not valid: {why}");
            return Ok(Exec::Ended(Box::new(Outcome::failed(error))));
        }
        self.record_report(t.run.id, &report, !drafts).await?;
        if !drafts {
            self.describe_step(&before, &report).await?;
        }
        Ok(Exec::Ended(Box::new(outcome(&report))))
    }

    /// The step's prompt, and whether the step drafts the upstream text of a
    /// promotion: such drafts say nothing about the branch's change.
    async fn step_input(&mut self, t: &Task<'_>, spec: &AgentStep) -> Result<(String, bool)> {
        let (promotion, drafts) = Box::pin(self.step_promotion(spec)).await?;
        let prompt = self.step_prompt(t, spec, &promotion).await?;
        let describes = if drafts { "" } else { self.step_describes() };
        Ok((self.with_guidance(prompt)? + describes, drafts))
    }

    /// What an implementation's step is told about the summary of the
    /// change: empty for another goal, which keeps none.
    fn step_describes(&self) -> &'static str {
        if self.ticket.impl_data().is_some() {
            STEP_DESCRIBES
        } else {
            ""
        }
    }

    /// A step that changed the branch from `before` and finished says what
    /// the change is now; one that only looked at it (a review, an analysis)
    /// does not, and neither does the reason a step that stopped gives.
    async fn describe_step(&mut self, before: &str, report: &StepReport) -> Result<()> {
        if matches!(
            kind_of(report).0,
            OutcomeKind::Completed | OutcomeKind::Handover
        ) {
            self.describe_if_moved(before, Some(report.summary.clone()))
                .await?;
        }
        Ok(())
    }

    /// Send a report that does not fit the step back to the agent; returns
    /// the last report and why it still does not fit, if it does not.
    async fn challenge(
        &mut self,
        (t, spec): (&Task<'_>, &AgentStep),
        agent: &str,
        mut report: StepReport,
    ) -> Result<(StepReport, Option<String>)> {
        let tests_for = self.project.tests_for().map(str::to_owned);
        for round in 1..=MAX_CHALLENGES + 1 {
            let why = step_error(t.graph, t.node, spec, &report)
                .or_else(|| objection(&report.legacy(), tests_for.as_deref()));
            let Some(why) = why else {
                return Ok((report, None));
            };
            if round > MAX_CHALLENGES {
                return Ok((report, Some(why)));
            }
            self.log(&format!("sending the step's report back: {why}"));
            self.event(
                "REPORT_CHALLENGED",
                &json!({ "why": why, "outcome": format!("{:?}", report.outcome),
                         "summary": report.summary, "round": round }),
            )?;
            let prompt = self.svc.prompts.with_step_contract(
                "step_challenge",
                &[("why", &why)],
                &outputs_shape(&spec.outputs),
                &handover_text(t.graph, t.node, &spec.contract.handover),
            );
            report = self
                .step_turn(agent, &prompt, session(spec.session))
                .await?;
        }
        Ok((report, None))
    }

    /// Whether the work is complete now, and what the run's later steps go by.
    fn note_complete(&mut self, run: i64, report: &StepReport) {
        let completed = report.outcome == StepOutcome::Completed;
        // A step that stopped is not over: what it still has to do is not
        // left out.
        let over = matches!(
            kind_of(report).0,
            OutcomeKind::Completed | OutcomeKind::Handover
        );
        if let Some(complete) = report.complete.filter(|_| over) {
            self.ticket.partial_in = (!complete).then_some(run);
        }
        self.ticket.complete = completed && self.ticket.partial_in != Some(run);
    }

    /// Keep what the agent reported on the ticket, and post the questions
    /// it went on without.
    /// `of_the_work` is false for the step that drafts the upstream texts:
    /// its summary is about the drafts, and the ticket's summary stays the
    /// work's, for the next draft's `{{summary}}` and the page.
    async fn record_report(
        &mut self,
        run: i64,
        report: &StepReport,
        of_the_work: bool,
    ) -> Result<()> {
        if of_the_work {
            self.ticket.summary = Some(report.summary.clone());
            self.note_complete(run, report);
        }
        for assumption in &report.assumptions {
            if !self.ticket.assumptions.contains(assumption) {
                self.ticket.assumptions.push(assumption.clone());
            }
        }
        self.save()?;
        let open: Vec<String> = report
            .questions
            .iter()
            .filter(|q| !q.essential && !q.text.trim().is_empty())
            .map(|q| format!("- {}", q.text.trim()))
            .collect();
        if open.is_empty() {
            return Ok(());
        }
        let body = format!(
            "Amaru's agent went on with its own assumptions, and left these questions for later:\n\n{}",
            open.join("\n")
        );
        crate::lifecycle::comment_on(self.svc, &self.ticket, &body).await
    }

    /// What fills a step's `{{promotion}}`, and whether the step drafts the
    /// promotion texts at all: only an objective holding the placeholder does.
    async fn step_promotion(&mut self, spec: &AgentStep) -> Result<(String, bool)> {
        let placeholder = crate::workflow::builtin::PROMOTION_PLACEHOLDER;
        if !spec.contract.objective.contains(placeholder) {
            return Ok((String::new(), false));
        }
        Ok((Box::pin(self.promotion_brief()).await?, true))
    }

    /// The step's prompt. `promotion` fills the objective's `{{promotion}}`,
    /// which only the objective may hold: it follows the contract's own
    /// variables and comes before the earlier steps' outputs.
    async fn step_prompt(&self, t: &Task<'_>, spec: &AgentStep, promotion: &str) -> Result<String> {
        let mut vars = self.issue_vars();
        vars.push(("workflow".into(), t.run.workflow_name.clone()));
        vars.push(("step".into(), t.node.name.clone()));
        vars.extend(contract_vars(&spec.contract));
        vars.push(("promotion".into(), promotion.to_owned()));
        vars.push(("before".into(), self.before(t)?));
        // Both the step-to-step handover context and, after an escalation, the
        // note the stronger agent reads (#31).
        vars.push((
            "handover".into(),
            format!(
                "{}{}",
                self.handed_over(t)?,
                self.escalation_handover().await?
            ),
        ));
        vars.push(("answers".into(), self.answers(t)?));
        vars.push(("plan".into(), self.plan_section().await?));
        // Last, so a prior output that happens to contain a `{{...}}` of its
        // own is never expanded by a var that follows it.
        vars.extend(self.prior_outputs(t)?);
        Ok(self.svc.prompts.render_step(
            &as_refs(&vars),
            &outputs_shape(&spec.outputs),
            &handover_text(t.graph, t.node, &spec.contract.handover),
        ))
    }

    /// The ended steps of a run that an agent worked on, without `except`.
    fn agent_turns(&self, run: &Run, graph: &Graph, except: i64) -> Result<Vec<StepRun>> {
        let mut turns = self.svc.store.steps(run.id)?;
        turns.retain(|s| {
            let node = graph.node(&s.node);
            s.id != except
                && s.started_at.is_some()
                && !s.status.is_active()
                && node.is_some_and(|n| n.kind.is_agent_turn())
        });
        Ok(turns)
    }

    /// The ticket's run before `run`.
    fn run_before(&self, run: &Run) -> Result<Option<Run>> {
        let query = crate::db::RunQuery {
            ticket: Some(run.ticket_id),
            limit: 2,
            ..crate::db::RunQuery::default()
        };
        let runs = self.svc.store.runs(&query)?.0;
        Ok(runs.into_iter().find(|r| r.id < run.id))
    }

    /// Whether the implement step starts from the issue. It goes on from where
    /// it stopped when it stopped last, in this run or, when no agent worked in
    /// this one yet, in the run before it, and what the ticket says it reported
    /// is its own.
    fn starts_from_issue(&self, t: &Task<'_>) -> Result<bool> {
        let mut turns = self.agent_turns(t.run, t.graph, t.step.id)?;
        if turns.is_empty() {
            let Some(before) = self.run_before(t.run)? else {
                return Ok(false);
            };
            let Some(graph) = super::entry::readable_graph(self.svc, &before)? else {
                return Ok(true);
            };
            turns = self.agent_turns(&before, &graph, t.step.id)?;
        }
        let own = |s: &StepRun| s.node == t.node.id;
        let completed = |s: &StepRun| {
            let kind = s.outcome.as_ref().map(|o| o.kind);
            kind == Some(OutcomeKind::Completed)
        };
        let reported = self.ticket.summary.is_some() || turns.iter().all(own);
        Ok(match turns.last() {
            None => self.ticket.summary.is_some(),
            Some(last) => completed(last) || !own(last) || !reported,
        })
    }

    /// What the run tells its implement step, on top of the issue.
    pub(super) fn brief(&self, t: &Task<'_>) -> Result<Brief> {
        let first = self.starts_from_issue(t)?;
        let reports = self.reports(t)?;
        let before = if reports.is_empty() {
            String::new()
        } else {
            format!("\n## What came before\n\n{reports}\n")
        };
        let own = match &t.node.kind {
            NodeKind::System(s) => s.contract.as_deref().map(own_contract).unwrap_or_default(),
            _ => String::new(),
        };
        let own = fill(&own, &as_refs(&self.prior_outputs(t)?));
        let notes = format!("{own}{before}{}{}", self.handed_over(t)?, self.answers(t)?);
        Ok(Brief { first, notes })
    }

    fn before(&self, t: &Task<'_>) -> Result<String> {
        // A discussion with a session has its earlier replies already: a
        // resumed session in its transcript, a new one under "The conversation
        // so far". Listing them here again would grow every prompt with each
        // reply. A turn without a session, as after an escalation, does not get
        // that context, so it keeps the reports.
        if self.ticket.is_discussion() && self.ticket.session_id.is_some() {
            return Ok(
                "Your earlier replies in this discussion are part of the conversation, \
                       and are not repeated here."
                    .into(),
            );
        }
        let mut reports = self.reports(t)?;
        if reports.is_empty() {
            reports = self.nothing_before(t)?;
        }
        if self.ticket.partial_in == Some(t.run.id) {
            return Ok(format!("{reports}\n\n{LEFT_OUT}"));
        }
        Ok(reports)
    }

    /// What to say when no agent step of the run reported yet: the run may have
    /// started in the middle, with the work of the run before it.
    fn nothing_before(&self, t: &Task<'_>) -> Result<String> {
        let steps = self.svc.store.steps(t.run.id)?;
        let midway = steps.first().is_some_and(|s| s.node != t.graph.start);
        Ok(match &self.ticket.summary {
            Some(said) if midway => format!(
                "An earlier run did the work so far, and its commits are on the branch. The last \
                 report on it was:\n\n{}",
                said.trim()
            ),
            _ if midway => {
                "An earlier run did the work so far: its commits are on the branch.".into()
            }
            _ => "Nothing yet: this is the first step of the run.".into(),
        })
    }

    /// What the earlier agent steps of the run reported.
    fn reports(&self, t: &Task<'_>) -> Result<String> {
        let lines: Vec<String> = self
            .svc
            .store
            .steps(t.run.id)?
            .into_iter()
            .filter(|s| s.status == StepStatus::Done && s.id != t.step.id)
            .filter_map(|s| {
                let node = t.graph.node(&s.node)?;
                if !node.kind.is_agent_turn() {
                    return None;
                }
                // A summary is Markdown and may hold a list: indent its
                // later lines so they stay inside this step's item.
                let summary = s.outcome?.summary.trim().replace('\n', "\n  ");
                Some(format!("- **{}**: {summary}", node.name))
            })
            .collect();
        Ok(lines.join("\n"))
    }

    /// The named outputs of the run's earlier agent, system and plugin steps, as
    /// template variables `<node_id>.<field>`, so a later step's contract can
    /// reference a prior output directly (e.g. `{{plan.plan}}`). When a
    /// node ran more than once, the latest run wins, as conditions see it
    /// (`plan::lookup`); the steps come `ORDER BY id`, so iterate newest
    /// first and keep the first value met for each variable.
    pub(super) fn prior_outputs(&self, t: &Task<'_>) -> Result<Vec<(String, String)>> {
        let text = |(name, value)| match value {
            Value::String(text) => (name, text),
            other => (name, other.to_string()),
        };
        Ok(self.prior_values(t)?.into_iter().map(text).collect())
    }

    /// What earlier steps reported, as `node.output` with its latest value.
    pub(super) fn prior_values(&self, t: &Task<'_>) -> Result<Vec<(String, Value)>> {
        let mut vars = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for s in self.svc.store.steps(t.run.id)?.into_iter().rev() {
            if s.status != StepStatus::Done || s.id == t.step.id {
                continue;
            }
            let Some(node) = t.graph.node(&s.node) else {
                continue;
            };
            // These publish named outputs a later contract can name (e.g.
            // `{{plan.plan}}` from the plan system step, #29); other kinds
            // (conditions, ends) have none to expose.
            if !node.kind.has_outputs() {
                continue;
            }
            let Some(outcome) = s.outcome else {
                continue;
            };
            for (key, val) in &outcome.outputs {
                let name = format!("{}.{key}", s.node);
                if !seen.insert(name.clone()) {
                    continue;
                }
                vars.push((name, val.clone()));
            }
        }
        Ok(vars)
    }

    /// The context of the step that handed its work to this one.
    fn handed_over(&self, t: &Task<'_>) -> Result<String> {
        let Some(from) = t.step.from_step else {
            return Ok(String::new());
        };
        let Some(step) = self.svc.store.step(from)? else {
            return Ok(String::new());
        };
        let Some(outcome) = step.outcome.filter(|o| o.kind == OutcomeKind::Handover) else {
            return Ok(String::new());
        };
        let Some(h) = outcome.handover.filter(|h| h.to == t.node.id) else {
            return Ok(String::new());
        };
        let name = t
            .graph
            .node(&step.node)
            .map_or(step.node.as_str(), |n| n.name.as_str());
        Ok(format!(
            "\n## Handed over to you\n\n**{name}** handed this work to you: {}\n\n{}\n",
            h.reason.trim(),
            h.context.trim()
        ))
    }

    /// The answers people gave this step, and why a rejection sent the run
    /// back to it.
    fn answers(&self, t: &Task<'_>) -> Result<String> {
        let mut lines: Vec<String> = self
            .svc
            .store
            .interventions(None, Some(t.run.id), false)?
            .into_iter()
            .filter(|i| i.node == t.node.id && i.status == InterventionStatus::Answered)
            .filter_map(|i| answer_line(&i))
            .collect();
        let from = t.step.from_step;
        let as_guidance = super::system::rejection_is_guidance(&t.node.kind);
        let comment = if as_guidance {
            None
        } else {
            super::rejection_comment(self.svc, from)?
        };
        if let Some(comment) = comment {
            lines.push(format!(
                "- Why was the work sent back to this step?\n  **Answer:** {comment}"
            ));
        }
        if lines.is_empty() {
            return Ok(String::new());
        }
        Ok(format!(
            "\n## Answers from a person\n\n{}\n",
            lines.join("\n")
        ))
    }
}
