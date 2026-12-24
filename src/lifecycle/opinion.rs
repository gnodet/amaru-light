//! A second opinion: when the ticket's agent runs out of fix rounds on a
//! failing check, another agent looks at it once before a person is asked.

use super::{Job, StepEnd, blocked, turn::Session, turn::as_refs};
use crate::{checks, contract::Status};
use anyhow::Result;
use serde_json::json;

impl Job<'_> {
    /// The agent that gives the second opinion: the project's reviewer
    /// agent when it is another one, else the first other agent that is
    /// signed in. An agent whose account may not run on the project is
    /// skipped. None when the ticket had one already, or there is none.
    fn second_agent(&self) -> Result<Option<String>> {
        if self.ticket.second_opinion.is_some() {
            return Ok(None);
        }
        let own = self.agent()?;
        let agents = &self.svc.settings.daemon.agents;
        let reviewer = self.project.review.reviewer_agent.iter();
        let host = self.ticket.host.as_deref();
        for a in reviewer.chain(agents.keys()) {
            let key = crate::scheduler::sign_in_key(host, a);
            if *a == own || !agents.contains_key(a) || !self.svc.sign_ins.ready(&key) {
                continue;
            }
            let account = self.svc.resolve(a)?.account;
            if self.svc.account_refusal(self.project, &account)?.is_none() {
                return Ok(Some(a.clone()));
            }
        }
        Ok(None)
    }

    fn second_opinion_prompt(&self, failure: &checks::Failure) -> String {
        let mut vars = self.issue_vars();
        vars.extend([
            ("rounds".to_owned(), self.project.max_fix_rounds.to_string()),
            ("check".to_owned(), failure.command.clone()),
            ("output".to_owned(), failure.output.clone()),
        ]);
        self.svc.prompts.render("second_opinion", &as_refs(&vars))
    }

    /// The stop for a check that nobody could fix.
    fn out_of_fixes(&self, failure: &checks::Failure) -> anyhow::Error {
        let after = self
            .ticket
            .second_opinion
            .as_ref()
            .map(|a| format!(" and a second opinion from {a}"))
            .unwrap_or_default();
        blocked(format!(
            "`{}` still fails after {} fix rounds{after}:\n\n{}",
            failure.command, self.project.max_fix_rounds, failure.output
        ))
    }

    /// The fix budget is spent: another agent tries once, in its own
    /// session, and the change goes through the checks again. Without
    /// another agent, or after its turn, the ticket stops.
    pub(super) async fn second_opinion(&mut self, failure: &checks::Failure) -> Result<StepEnd> {
        let max = self.project.max_fix_rounds;
        let Some(other) = self.second_agent()? else {
            return Err(self.out_of_fixes(failure));
        };
        self.log(&format!(
            "asking {other} for a second opinion on `{}`",
            failure.name
        ));
        self.event(
            "SECOND_OPINION",
            &json!({ "agent": other, "check": failure.name }),
        )?;
        self.ticket.second_opinion = Some(other.clone());
        self.save()?;
        let prompt = self.second_opinion_prompt(failure);
        let report = self.turn(&other, &prompt, Session::Separate).await?;
        self.forget_check_failure();
        self.commit_leftovers("Fix the project checks (second opinion)")
            .await?;
        if report.status != Status::Done {
            return Err(blocked(format!(
                "`{}` still fails after {max} fix rounds, and {other} could not fix it either: {}",
                failure.command, report.summary
            )));
        }
        Ok(StepEnd::Changed)
    }
}
