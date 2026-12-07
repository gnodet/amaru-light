//! The steps from a laimed issue to an open pull request.

use super::{Job, WORKING_LABEL, blocked, try_label, turn::Session, turn::as_refs};
use crate::{
    checks::{self, Progress},
    contract::Status,
    forge::{NewPullRequest, PullRequest, Target},
    settings::{GuardInput, SelfReview},
    ticket::{Goal, State, slug},
};
use anyhow::{Context, Result};

impl Job<'_> {
    /// Read the issue, pick the branch and its base, and announce the work.
    pub(super) async fn prepare(&mut self) -> Result<State> {
        let (repo, number) = (self.ticket.repo.clone(), self.ticket.number);
        let issue = self.svc.source.issue(&repo, number).await?;
        if !issue.open {
            return Ok(State::Cancelled);
        }
        self.choose_goal(&issue.labels);
        self.ticket.title = issue.title;
        self.ticket.body = issue.body;
        self.ticket.key = issue.key;
        self.ticket.branch = Some(self.branch_name());
        self.ticket.reason = waiting_for(self.svc, self.project, &issue.blocked_by)?;
        if let Some(reason) = &self.ticket.reason {
            self.log(reason);
            return Ok(State::Waiting);
        }
        self.choose_base(&issue.blocked_by)?;
        self.start_mapped(&issue.labels)?;
        try_label(self.svc, &mut self.ticket, WORKING_LABEL).await;
        let branch = self.ticket.branch.clone().unwrap_or_default();
        let note = if self.ticket.goal == Goal::Analyze {
            "Amaru is analyzing this issue.".to_owned()
        } else {
            format!("Amaru is working on this issue on branch `{branch}`.")
        };
        self.svc.source.comment(&repo, number, &note).await?;
        Ok(State::Preparing)
    }

    /// Analyze the issue instead of implementing it, when its labels say so.
    fn choose_goal(&mut self, labels: &[String]) {
        let label = self.project.intake.analyze_label.as_deref();
        if label.is_some_and(|a| labels.iter().any(|l| l.eq_ignore_ascii_case(a))) {
            self.ticket.goal = Goal::Analyze;
        }
    }

    /// Start the workflow the project maps to the issue's labels, once.
    fn start_mapped(&self, labels: &[String]) -> Result<()> {
        let store = &self.svc.store;
        let query = crate::db::RunQuery {
            ticket: Some(self.ticket.id),
            limit: 1,
            ..crate::db::RunQuery::default()
        };
        if self.ticket.goal != Goal::Implement || store.runs(&query)?.1 > 0 {
            return Ok(());
        }
        if let Some(workflow) = store.workflow_for(&self.ticket.repo, labels)? {
            self.start_run(&workflow)?;
        }
        Ok(())
    }

    fn branch_name(&self) -> String {
        format!(
            "{}{}-{}",
            self.project.branch_prefix,
            self.ticket.label(),
            slug(&self.ticket.title)
        )
    }

    /// Start from the base branch, or stack on the ticket this one depends on.
    fn choose_base(&mut self, blocked_by: &[u64]) -> Result<()> {
        self.ticket.base = Some(self.project.base_branch.clone());
        self.ticket.stacked_on = None;
        for &dependency in blocked_by {
            let parent = self.svc.store.open_ticket(&self.ticket.repo, dependency)?;
            if let Some(branch) = parent.and_then(|p| p.branch.filter(|_| p.pr_number.is_some())) {
                self.ticket.base = Some(branch);
                self.ticket.stacked_on = Some(dependency);
                break;
            }
        }
        Ok(())
    }

    pub(super) async fn create_worktree(&mut self) -> Result<State> {
        let target = self.target();
        self.ensure_fork().await?;
        self.log(&format!("syncing {}", target.upstream));
        self.svc.workspace.sync(&target).await?;
        let branch = self.ticket.branch.clone().context("ticket has no branch")?;
        let path = self
            .svc
            .workspace
            .create(&target, &branch, &self.base_ref()?)
            .await?;
        self.ticket.worktree = Some(path);
        Ok(if self.ticket.goal == Goal::Analyze {
            State::Analyzing
        } else {
            State::Implementing
        })
    }

    pub(super) async fn implement(&mut self) -> Result<State> {
        let resumed = self.ticket.session_id.is_some() && self.ticket.summary.is_some();
        if resumed {
            self.refresh_jira_body().await?;
        }
        Box::pin(self.screen_issue()).await?;
        let mut vars = self.issue_vars();
        let name = match (resumed, self.project.tickets_from.is_some()) {
            (true, _) => "continue",
            (false, true) => "test",
            (false, false) => "implement",
        };
        vars.push((
            "reason".into(),
            self.ticket.summary.clone().unwrap_or_default(),
        ));
        let prompt = self.svc.prompts.render(name, &as_refs(&vars));
        let prompt = self.with_guidance(prompt)?;
        let report = self.turn(&self.agent()?, &prompt, Session::Ticket).await?;
        let next = self.accept(report, State::Checking).await?;
        self.commit_leftovers("Complete the agent's changes")
            .await?;
        self.require_commits().await?;
        Ok(next)
    }

    /// Stop the ticket when its branch has nothing on top of the base.
    pub(super) async fn require_commits(&self) -> Result<()> {
        let worktree = self.worktree()?;
        let ahead = self
            .svc
            .workspace
            .ahead(&worktree, &self.base_ref()?)
            .await?;
        if ahead == 0 {
            return Err(blocked("the agent finished without committing any change"));
        }
        Ok(())
    }

    /// The agent cannot read Jira itself: give it the latest comments.
    async fn refresh_jira_body(&mut self) -> Result<()> {
        if self.ticket.key.is_some() {
            let (repo, number) = (self.ticket.repo.clone(), self.ticket.number);
            self.ticket.body = self.svc.source.issue(&repo, number).await?.body;
        }
        Ok(())
    }

    /// The state after the checks pass.
    fn after_checks(&self) -> State {
        let review = self.project.review.self_review != SelfReview::Off;
        if review && !self.ticket.self_reviewed {
            State::SelfReview
        } else {
            State::Publishing
        }
    }

    /// Whether the fix rounds counted so far are more than the budget.
    const fn out_of_fix_rounds(&self) -> bool {
        self.ticket.fix_rounds > self.project.max_fix_rounds
    }

    /// The agent finished a turn after a check failed: the next checks run
    /// that check again.
    pub(super) fn forget_check_failure(&mut self) {
        if let Some(progress) = self.ticket.checks.as_mut() {
            progress.failure = None;
        }
    }

    /// Use up the operator's request to skip the checks; true when there was one.
    fn skip_checks(&mut self) -> Result<bool> {
        let Some(by) = self.svc.store.take_check_skip(self.ticket.id)? else {
            return Ok(false);
        };
        self.log("skipping the checks, as the operator asked");
        self.event("CHECKS_SKIPPED", &serde_json::json!({ "by": by }))?;
        self.ticket.checks_skipped_by = Some(by);
        Ok(true)
    }

    /// Run the checks, unless the operator skipped them; on failure, resume
    /// the session to fix them. Each result is saved as it comes: a daemon
    /// restarted in the middle does not run again the checks that passed on
    /// the same commit, and sends a failure the agent was fixing back to it.
    pub(super) async fn check(&mut self) -> Result<State> {
        if self.skip_checks()? {
            self.ticket.checks = None;
            return Ok(self.after_checks());
        }
        let worktree = self.worktree()?;
        let mut progress = self.progress(&worktree).await?;
        if let Some(failure) = progress.unfixed(&self.project.checks).cloned() {
            self.ticket.checks = Some(progress);
            self.log(&format!(
                "check `{}` failed on this commit; the agent fixes it",
                failure.name
            ));
            return self.fix_checks(&failure).await;
        }
        progress.failure = None;
        if let Some(failure) = self.run_checks(&worktree, &mut progress).await? {
            return self.checks_failed(progress, failure).await;
        }
        self.log("checks passed");
        self.ticket.checks_skipped_by = None;
        self.ticket.checks = None;
        Ok(self.after_checks())
    }

    /// How far the checks of the worktree's commit got; nowhere when the
    /// ticket's progress is for another commit.
    async fn progress(&mut self, worktree: &std::path::Path) -> Result<Box<Progress>> {
        let commit = self.svc.workspace.head(worktree).await?;
        Ok(self
            .ticket
            .checks
            .take()
            .filter(|p| p.commit == commit)
            .unwrap_or_else(|| Box::new(Progress::new(&commit))))
    }

    /// Run the checks that did not pass on the commit yet, saving each pass;
    /// the first failure.
    async fn run_checks(
        &mut self,
        worktree: &std::path::Path,
        progress: &mut Progress,
    ) -> Result<Option<checks::Failure>> {
        self.log("running the checks");
        let project = self.project;
        for check in &project.checks {
            if progress.has_passed(check) {
                self.log(&format!(
                    "check `{}` passed on this commit already",
                    check.name
                ));
                continue;
            }
            let cancel = self.cancel.clone();
            if let Some(failure) = checks::run_one(check, worktree, cancel).await? {
                return Ok(Some(failure));
            }
            progress.pass(check);
            self.ticket.checks = Some(Box::new(progress.clone()));
            self.save()?;
        }
        Ok(None)
    }

    /// A check failed: run it again in case it is flaky; when it fails again,
    /// record the failure and count the fix round, then give it to the agent.
    async fn checks_failed(
        &mut self,
        mut progress: Box<Progress>,
        failure: checks::Failure,
    ) -> Result<State> {
        self.log(&format!(
            "check `{}` failed ({})",
            failure.name, failure.exit
        ));
        self.event("CHECK_FAILED", &serde_json::to_value(&failure)?)?;
        let Some(failure) = self.rerun(failure).await? else {
            self.ticket.checks = None;
            return Ok(self.after_checks());
        };
        self.ticket.fix_rounds += 1;
        progress.failure = Some(failure.clone());
        self.ticket.checks = Some(progress);
        self.save()?;
        if self.worker == Some(false) {
            // The checks hold no slot, and the agent needs one: the scheduler
            // goes on with the ticket on a slot.
            self.log("the agent fixes it once it has a worker slot");
            return Ok(State::Checking);
        }
        self.fix_checks(&failure).await
    }

    /// Run a failed local check again, with the checks after it, before
    /// spending a fix round on it: one that passes the second time is flaky,
    /// not broken, and the pull request says so. Checks that run remotely
    /// are not run twice. The failure that stands, if any.
    async fn rerun(&mut self, failure: checks::Failure) -> Result<Option<checks::Failure>> {
        let checks = &self.project.checks;
        let Some(at) = checks.iter().position(|c| c.name == failure.name) else {
            return Ok(Some(failure));
        };
        if checks[at].remote {
            return Ok(Some(failure));
        }
        self.log(&format!("running `{}` again", failure.name));
        let worktree = self.worktree()?;
        let again = checks::run(&checks[at..], &worktree, self.cancel.clone()).await?;
        if again.is_none() {
            self.log(&format!("`{}` passed the second time: flaky", failure.name));
            self.event("CHECK_FLAKY", &serde_json::json!({ "check": failure.name }))?;
            if !self.ticket.flaky_checks.contains(&failure.name) {
                self.ticket.flaky_checks.push(failure.name);
            }
            self.ticket.checks_skipped_by = None;
        }
        Ok(again)
    }

    /// Resume the session to fix a failing check, whose fix round is
    /// counted already.
    async fn fix_checks(&mut self, failure: &checks::Failure) -> Result<State> {
        if self.out_of_fix_rounds() {
            return Box::pin(self.second_opinion(failure)).await;
        }
        let what = format!("the output of `{}`", failure.name);
        Box::pin(self.screen_or_block(GuardInput::Checks, &what, &failure.output)).await?;
        let vars = [
            ("check", failure.command.as_str()),
            ("output", failure.output.as_str()),
        ];
        let prompt = self.svc.prompts.render("fix_checks", &vars);
        let agent = self.agent()?;
        let report = self.turn(&agent, &prompt, Session::Ticket).await?;
        self.forget_check_failure();
        let next = self.accept(report, State::Checking).await?;
        self.commit_leftovers("Fix the project checks").await?;
        Ok(next)
    }

    /// An independent reviewer session looks at the change before it is published.
    pub(super) async fn self_review(&mut self) -> Result<State> {
        let reviewer = match self.project.review.self_review {
            SelfReview::OtherAgent => self.project.review.reviewer_agent.clone(),
            _ => None,
        };
        let reviewer = match reviewer {
            Some(reviewer) => reviewer,
            None => self.agent()?,
        };
        let prompt = self
            .svc
            .prompts
            .render("self_review", &as_refs(&self.issue_vars()));
        let review = self.turn(&reviewer, &prompt, Session::Separate).await?;
        self.ticket.self_reviewed = true;
        self.event("SELF_REVIEW", &serde_json::json!({ "status": format!("{:?}", review.status), "summary": review.summary }))?;
        if review.status == Status::Done {
            return Ok(State::Publishing);
        }
        let prompt = self
            .svc
            .prompts
            .render("address_self_review", &[("findings", &review.summary)]);
        let report = self.turn(&self.agent()?, &prompt, Session::Ticket).await?;
        let next = self.accept(report, State::Checking).await?;
        self.commit_leftovers("Address the review findings").await?;
        Ok(next)
    }

    /// Push the branch and open (or find) the pull request. On a branch
    /// that has a pull request already, this ends a review round or a
    /// guidance turn: a rebased branch replaces the one on `origin`, and the
    /// feedback the round addressed is answered.
    pub(super) async fn publish(&mut self) -> Result<State> {
        if let Some(next) = Box::pin(self.ready_to_push()).await? {
            return Ok(next);
        }
        let target = self.target();
        let branch = self.ticket.branch.clone().context("ticket has no branch")?;
        self.ensure_remotes().await?;
        self.push_branch(&target, &branch).await?;
        self.ticket.rebase_turns = 0;
        self.ticket.scope.turns = 0;
        let pr = self.ensure_pr(&target, &branch).await?;
        let known = self.ticket.pr_number == Some(pr.number);
        self.ticket.pr_number = Some(pr.number);
        self.save()?;
        if known {
            self.answer_review(pr.number).await?;
        }
        self.ticket.checks_skipped_by = None;
        self.ticket.flaky_checks.clear();
        if !known {
            // A new pull request: link it from the issue.
            let note = format!("Amaru opened {} for this issue.", pr.url);
            let (repo, number) = (&self.ticket.repo, self.ticket.number);
            self.svc.source.comment(repo, number, &note).await?;
        }
        Ok(State::AwaitingReview)
    }

    /// Put the branch in order for the push: history repaired, leftovers
    /// committed, work on it, and on the latest base. The state to go to
    /// instead of pushing, if the agent changed the branch on the way.
    async fn ready_to_push(&mut self) -> Result<Option<State>> {
        Box::pin(self.repair_history()).await?;
        self.commit_leftovers("Complete the agent's changes")
            .await?;
        if self.ticket.pr_number.is_none() {
            self.require_commits().await?;
        }
        if let Some(next) = Box::pin(self.keep_to_the_change()).await? {
            return Ok(Some(next));
        }
        Box::pin(self.freshen()).await
    }

    async fn ensure_pr(&self, target: &Target, branch: &str) -> Result<PullRequest> {
        let existing = self.svc.forge.find_pr(target, branch).await?;
        match existing.filter(|pr| pr.open) {
            Some(pr) => Ok(pr),
            None => {
                self.svc
                    .forge
                    .open_pr(target, &self.new_pr(branch).await?)
                    .await
            }
        }
    }

    async fn new_pr(&self, branch: &str) -> Result<NewPullRequest> {
        let t = &self.ticket;
        // A pull request from a fork cannot target another fork branch, so a
        // stacked fork ticket targets the base branch and says so.
        let stacked_base = t.stacked_on.is_some() && self.project.fork.is_none();
        let base = if stacked_base { t.base.clone() } else { None };
        let worktree = self.worktree()?;
        let (log, _) = self
            .svc
            .workspace
            .summary(&worktree, &self.base_ref()?)
            .await?;
        Ok(NewPullRequest {
            branch: branch.to_owned(),
            base: base.unwrap_or_else(|| self.project.base_branch.clone()),
            title: self.pr_title(),
            body: self.pr_body(&log),
        })
    }

    /// The issue title; a Jira ticket's starts with its key, as projects such
    /// as Apache Camel require, and tests name the item they test.
    fn pr_title(&self) -> String {
        let t = &self.ticket;
        if let Some(from) = &self.project.tickets_from {
            return format!("Tests for {from}#{}: {}", t.number, t.title);
        }
        match &t.key {
            Some(key) if !t.title.starts_with(key.as_str()) => format!("{key}: {}", t.title),
            _ => t.title.clone(),
        }
    }

    /// How the pull request names its issue: `#42`, `owner/name#42` in the
    /// repository the tickets come from, or a link to Jira.
    fn issue_link(&self, number: u64) -> String {
        match (&self.project.jira, &self.project.tickets_from) {
            (Some(jira), _) => format!("[{}]({})", jira.key(number), jira.browse_url(number)),
            (None, Some(from)) => format!("{from}#{number}"),
            (None, None) => format!("#{number}"),
        }
    }

    fn pr_body(&self, log: &str) -> String {
        let t = &self.ticket;
        let jira = self.project.jira.is_some();
        // Tests in another repository close nothing there.
        let link = match (t.complete, jira) {
            _ if self.project.tickets_from.is_some() => "Tests for",
            (true, false) => "Closes",
            (true, true) => "Fixes",
            (false, _) => "Part of",
        };
        let stacked = t
            .stacked_on
            .map(|n| {
                format!(
                    "\n\nThis builds on the work for {}, which is not merged yet.",
                    self.issue_link(n)
                )
            })
            .unwrap_or_default();
        let summary = t.summary.clone().unwrap_or_default();
        let decisions = decisions(&t.assumptions);
        format!(
            "{link} {}{stacked}\n\n## Summary\n{summary}{decisions}\n\n## Commits\n{log}\n## Verification\n{}\n\n_Opened by Amaru Light._",
            self.issue_link(t.number),
            self.verification(),
        )
    }

    /// What the pull request says about the checks.
    fn verification(&self) -> String {
        if self.ticket.checks_skipped_by.is_some() {
            return "The person who runs Amaru skipped the project checks.".into();
        }
        let checks: Vec<String> = self
            .project
            .checks
            .iter()
            .map(|c| {
                if self.ticket.flaky_checks.contains(&c.name) {
                    format!(
                        "- `{}` passed on a second run, after failing once: it looks flaky",
                        c.run
                    )
                } else {
                    format!("- `{}` passed", c.run)
                }
            })
            .collect();
        checks.join("\n")
    }
}

/// The choices the agent made where the issue was silent, as a section for
/// the reviewer; empty when it made none.
pub(super) fn decisions(assumptions: &[String]) -> String {
    if assumptions.is_empty() {
        return String::new();
    }
    let items: Vec<String> = assumptions
        .iter()
        .map(|a| format!("- {}", a.trim()))
        .collect();
    format!(
        "\n\n## Decisions to review\nThe issue left these open; the agent chose:\n{}",
        items.join("\n")
    )
}

/// What an issue that depends on `blocked_by` waits for, if anything: a
/// dependency whose ticket has no pull request yet to stack on.
pub fn waiting_for(
    svc: &super::Services,
    project: &crate::settings::ProjectSettings,
    blocked_by: &[u64],
) -> Result<Option<String>> {
    for &dependency in blocked_by {
        let parent = svc.store.open_ticket(&project.repo, dependency)?;
        if !parent.is_some_and(|p| p.branch.is_some() && p.pr_number.is_some()) {
            return Ok(Some(format!(
                "waiting for {}, which this issue depends on, to have a pull request",
                project.issue_name(dependency)
            )));
        }
    }
    Ok(None)
}
