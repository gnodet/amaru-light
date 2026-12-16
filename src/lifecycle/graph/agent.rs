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
        settle::{MAX_CHALLENGES, objection},
        turn::{Session, as_refs},
    },
    workflow::{
        model::{
            AgentStep, Contract, EdgeOn, Field, FieldType, Graph, Node, NodeKind, SessionMode,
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
fn field_error(f: &Field, value: &Value) -> Option<String> {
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

impl Job<'_> {
    pub(super) async fn agent_step(&mut self, t: &Task<'_>, spec: &AgentStep) -> Result<Exec> {
        self.timeout = spec
            .timeout_minutes
            .map(|m| Duration::from_secs(u64::from(m) * 60));
        let agent = self.step_agent(t.node)?.context("the step has no agent")?;
        let mode = session(spec.session);
        Box::pin(self.prepare_agent_input()).await?;
        let prompt = self.step_prompt(t, spec)?;
        let prompt = self.with_guidance(prompt)?;
        let report = self.step_turn(&agent, &prompt, mode).await?;
        let (report, invalid) = Box::pin(self.challenge((t, spec), &agent, report)).await?;
        self.commit_leftovers("Complete the agent's changes")
            .await?;
        if let Some(why) = invalid {
            let error = format!("the agent's result was not valid: {why}");
            return Ok(Exec::Ended(Box::new(Outcome::failed(error))));
        }
        self.record_report(&report).await?;
        Ok(Exec::Ended(Box::new(outcome(&report))))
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

    /// Keep what the agent reported on the ticket, and post the questions
    /// it went on without.
    async fn record_report(&mut self, report: &StepReport) -> Result<()> {
        self.ticket.summary = Some(report.summary.clone());
        self.ticket.complete = report.outcome == StepOutcome::Completed;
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
        let (repo, number) = (self.ticket.repo.clone(), self.ticket.number);
        self.svc.source.comment(&repo, number, &body).await
    }

    fn step_prompt(&self, t: &Task<'_>, spec: &AgentStep) -> Result<String> {
        let mut vars = self.issue_vars();
        vars.push(("workflow".into(), t.run.workflow_name.clone()));
        vars.push(("step".into(), t.node.name.clone()));
        vars.extend(contract_vars(&spec.contract));
        vars.push(("before".into(), self.before(t)?));
        vars.push(("handover".into(), self.handed_over(t)?));
        vars.push(("answers".into(), self.answers(t)?));
        vars.push(("plan".into(), self.plan_section()));
        // Last, so a prior output that happens to contain a `{{...}}` of its
        // own is never expanded by a var that follows it.
        vars.extend(self.prior_outputs(t)?);
        Ok(self.svc.prompts.render_step(
            &as_refs(&vars),
            &outputs_shape(&spec.outputs),
            &handover_text(t.graph, t.node, &spec.contract.handover),
        ))
    }

    /// What the run tells its implement step, on top of the issue. The step
    /// goes on from where it stopped only when it stopped in this run, no other
    /// agent step ran since, and what the ticket says it reported is its own.
    pub(super) fn brief(&self, t: &Task<'_>) -> Result<Brief> {
        let mut turns = self.svc.store.steps(t.run.id)?;
        turns.retain(|s| {
            let node = t.graph.node(&s.node);
            s.id != t.step.id
                && !s.status.is_active()
                && node.is_some_and(|n| n.kind.is_agent_turn())
        });
        let own = |s: &StepRun| s.node == t.node.id;
        let completed = |s: &StepRun| {
            let kind = s.outcome.as_ref().map(|o| o.kind);
            kind == Some(OutcomeKind::Completed)
        };
        let reported = self.ticket.summary.is_some() || turns.iter().all(own);
        let first = match turns.last() {
            // A new run of a ticket that ran before: the report is the old run's.
            None => self.ticket.summary.is_some(),
            Some(last) => completed(last) || !own(last) || !reported,
        };
        let reports = self.reports(t)?;
        let before = if reports.is_empty() {
            String::new()
        } else {
            format!("\n## What came before\n\n{reports}\n")
        };
        let notes = format!("{before}{}{}", self.handed_over(t)?, self.answers(t)?);
        Ok(Brief { first, notes })
    }

    fn before(&self, t: &Task<'_>) -> Result<String> {
        let reports = self.reports(t)?;
        if reports.is_empty() {
            return Ok("Nothing yet: this is the first step of the run.".into());
        }
        Ok(reports)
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

    /// The named outputs of the run's earlier agent steps, as template
    /// variables `<node_id>.<field>`, so a later step's contract can
    /// reference a prior output directly (e.g. `{{analyze.plan}}`). When a
    /// node ran more than once, the latest run wins, as conditions see it
    /// (`plan::lookup`); the steps come `ORDER BY id`, so iterate newest
    /// first and keep the first value met for each variable.
    fn prior_outputs(&self, t: &Task<'_>) -> Result<Vec<(String, String)>> {
        let mut vars = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for s in self.svc.store.steps(t.run.id)?.into_iter().rev() {
            if s.status != StepStatus::Done || s.id == t.step.id {
                continue;
            }
            let Some(node) = t.graph.node(&s.node) else {
                continue;
            };
            let NodeKind::Agent(_) = node.kind else {
                continue;
            };
            let Some(outcome) = s.outcome else {
                continue;
            };
            for (key, val) in &outcome.outputs {
                let name = format!("{}.{key}", s.node);
                if !seen.insert(name.clone()) {
                    continue;
                }
                let value = match val {
                    Value::String(v) => v.clone(),
                    other => other.to_string(),
                };
                vars.push((name, value));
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

    /// What people answered to earlier attempts of this step.
    fn answers(&self, t: &Task<'_>) -> Result<String> {
        let lines: Vec<String> = self
            .svc
            .store
            .interventions(None, Some(t.run.id), false)?
            .into_iter()
            .filter(|i| i.node == t.node.id && i.status == InterventionStatus::Answered)
            .filter_map(|i| answer_line(&i))
            .collect();
        if lines.is_empty() {
            return Ok(String::new());
        }
        Ok(format!(
            "\n## Answers from a person\n\n{}\n",
            lines.join("\n")
        ))
    }
}
