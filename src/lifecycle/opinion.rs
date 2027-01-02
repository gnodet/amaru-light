//! A second opinion: when the ticket's agent runs out of fix rounds on a
//! failing check, another agent looks at it once before a person is asked.

use super::{Job, Resolved, StepEnd, blocked, turn::Session, turn::as_refs};
use crate::{
    checks,
    contract::{Report, Status},
    login,
};
use anyhow::Result;
use serde_json::json;

impl Job<'_> {
    /// The agent that gives the second opinion: the project's reviewer
    /// agent when it is another one, else the first other agent that is
    /// signed in: another runtime than the ticket's, as the same one without
    /// its profile is no second opinion. One that waits for its usage limit is
    /// only asked when there is no other. So is one whose credentials were
    /// rejected when nothing would show a new sign-in (`SignIns::rejected_unseen`),
    /// until someone signs in on the page, a turn on the login succeeds or a check
    /// finds it signed out. An agent whose account may not run on the project is
    /// skipped. None when the ticket had one already, or there is none.
    async fn second_agent(&self) -> Result<Option<String>> {
        if self.ticket.second_opinion.is_some() {
            return Ok(None);
        }
        let own = self.agent()?;
        let runtime = self.svc.resolve(&own)?.runtime;
        let agents = &self.svc.settings.daemon.agents;
        let reviewer = self.project.review.reviewer_agent.iter();
        let mut fallback = None;
        for a in reviewer.chain(agents.keys().filter(|name| **name != runtime)) {
            if *a == own || !self.svc.knows_agent(a)? {
                continue;
            }
            let resolved = self.svc.resolve(a)?;
            let refused = self.svc.account_refusal(self.project, &resolved.account)?;
            if refused.is_some() || !self.signed_in_now(a, &resolved).await? {
                continue;
            }
            let rejected = self.svc.sign_ins.rejected_unseen(&resolved.login());
            if !rejected && self.svc.limit_on(&resolved)?.is_none() {
                return Ok(Some(a.clone()));
            }
            fallback.get_or_insert_with(|| a.clone());
        }
        Ok(fallback)
    }

    /// Ask the CLI whether `agent` is signed in, and log why not. The
    /// scheduler's last check does not tell: it covers only the agents that
    /// projects and tickets name, by that name, and one that they no longer
    /// name is not checked again.
    /// On a host's ticket the status command runs on the host, where the
    /// second opinion would run; a host that went away is an error.
    async fn signed_in_now(&self, agent: &str, resolved: &Resolved) -> Result<bool> {
        let found = login::readiness_at(self.site(), &resolved.settings).await?;
        let why = if !found.ready {
            found.detail.lines().next().unwrap_or_default()
        } else if self.svc.sign_ins.rejected(&resolved.login(), &found) {
            // The status command does not see it.
            "its credentials were rejected"
        } else {
            return Ok(true);
        };
        self.log(&format!("not asking {agent} for a second opinion: {why}"));
        Ok(false)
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

    /// The opinion of a turn that `ran`. One that failed, as at a usage limit or
    /// without a network, gave none: the ticket still has one to ask for.
    fn given(&mut self, ran: Result<Report>) -> Result<Report> {
        if ran.is_err() {
            self.ticket.second_opinion = None;
            self.save()?;
        }
        ran
    }

    /// The fix budget is spent: another agent tries once, in its own
    /// session, and the change goes through the checks again. Without
    /// another agent, or after its turn, the ticket stops.
    pub(super) async fn second_opinion(&mut self, failure: &checks::Failure) -> Result<StepEnd> {
        let max = self.project.max_fix_rounds;
        let Some(other) = self.second_agent().await? else {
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
        let ran = self.turn(&other, &prompt, Session::Separate).await;
        let report = self.given(ran)?;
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
