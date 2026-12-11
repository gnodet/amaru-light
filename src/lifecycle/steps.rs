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
        if self.ticket.origin == crate::ticket::Origin::Adopted {
            return self.prepare_adopted().await;
        }
        self.prepare_issue().await
    }

    async fn prepare_issue(&mut self) -> Result<State> {
        let (repo, number) = (self.ticket.repo.clone(), self.ticket.number);
        let issue = self.svc.source.issue(&repo, number).await?;
        if !issue.open {
            return Ok(State::Cancelled);
        }
        if self.ticket.origin == crate::ticket::Origin::Manual
            && let Some(state) = self.try_adopt_existing(number).await?
        {
            return Ok(state);
        }
        self.choose_goal(&issue.labels);
        self.ticket.title = issue.title;
        self.ticket.body = issue.body;
        self.ticket.key = issue.key;
        self.ticket.branch = Some(self.branch_name());
        self.ticket.reason = waiting_for(self.svc, self.project, &issue.blocked_by).await?;
        if let Some(reason) = &self.ticket.reason {
            self.log(reason);
            let _ = self.event("WAITING", &serde_json::json!({ "reason": reason }));
            return Ok(State::Waiting);
        }
        self.choose_base(&issue.blocked_by)?;
        self.start_mapped(&issue.labels)?;
        try_label(self.svc, &mut self.ticket, WORKING_LABEL).await;
        self.announce_issue(&repo, number).await?;
        Ok(State::Preparing)
    }

    async fn announce_issue(&self, repo: &str, number: u64) -> Result<()> {
        let branch = self.ticket.branch.clone().unwrap_or_default();
        let note = if self.ticket.goal == Goal::Analyze {
            "Amaru is analyzing this issue.".to_owned()
        } else {
            format!("Amaru is working on this issue on branch `{branch}`.")
        };
        self.svc.source.comment(repo, number, &note).await
    }

    async fn any_pr_for_issue(&self, number: u64) -> Option<crate::forge::PullRequest> {
        self.svc
            .forge
            .prs_for_issue(&self.ticket.repo, number)
            .await
            .ok()?
            .into_iter()
            .find(|pr| pr.open)
    }

    async fn try_adopt_existing(&mut self, number: u64) -> Result<Option<State>> {
        let Some(pr) = self.any_pr_for_issue(number).await else {
            return Ok(None);
        };
        if self.can_babysit(&pr).await {
            self.adopt_as_babysit(&pr);
            self.save()?;
            self.start_adopt_workflow()?;
            return Ok(Some(State::Preparing));
        }
        Ok(None)
    }

    /// Whether the daemon can push to the PR's head branch, so babysit
    /// mode works without the user having to claim the PR explicitly.
    async fn can_babysit(&self, pr: &crate::forge::PullRequest) -> bool {
        let push_repo = self.project.fork.as_deref().unwrap_or(&self.project.repo);
        if pr.head_repo.is_empty() || pr.head_repo.eq_ignore_ascii_case(push_repo) {
            return true;
        }
        if self.svc.forge.can_push(&pr.head_repo).await {
            return true;
        }
        pr.maintainer_can_modify && self.svc.forge.can_push(&self.project.repo).await
    }

    fn adopt_as_babysit(&mut self, pr: &crate::forge::PullRequest) {
        let push_repo = self.project.fork.as_deref().unwrap_or(&self.project.repo);
        self.ticket.origin = crate::ticket::Origin::Adopted;
        self.ticket.adopt_mode = Some(crate::ticket::AdoptMode::Babysit);
        self.ticket.pr_number = Some(pr.number);
        self.ticket.branch = Some(format!("{}adopt-{}", self.project.branch_prefix, pr.number));
        self.ticket.base = Some(self.project.base_branch.clone());
        if !pr.head_ref.is_empty() {
            self.ticket.head_ref = Some(pr.head_ref.clone());
        }
        let same = pr.head_repo.is_empty() || pr.head_repo.eq_ignore_ascii_case(push_repo);
        if !same {
            self.ticket.push_to = Some(pr.head_repo.clone());
        }
    }

    /// Prepare an adopted PR: the branch and PR already exist; start the
    /// adopt workflow and move to preparing the worktree.
    async fn prepare_adopted(&mut self) -> Result<State> {
        let pr_number = self
            .ticket
            .pr_number
            .context("adopted ticket has no pr_number")?;
        let repo = self.ticket.repo.clone();
        let pr = self.svc.forge.pr(&repo, pr_number).await?;
        if !pr.open {
            return Ok(State::Cancelled);
        }
        let babysit = self.ticket.adopt_mode == Some(crate::ticket::AdoptMode::Babysit);
        if babysit && self.ticket.head_ref.is_none() && !pr.head_ref.is_empty() {
            self.ticket.head_ref = Some(pr.head_ref.clone());
            self.save()?;
        }
        self.start_adopt_workflow()?;
        Ok(State::Preparing)
    }

    fn start_adopt_workflow(&self) -> Result<()> {
        let store = &self.svc.store;
        let query = crate::db::RunQuery {
            ticket: Some(self.ticket.id),
            limit: 1,
            ..crate::db::RunQuery::default()
        };
        if store.runs(&query)?.1 > 0 {
            return Ok(());
        }
        if let Some(workflow) = store.workflow(crate::workflow::builtin::ADOPT_ID)?
            && let Some(version) = workflow.published
        {
            crate::lifecycle::start_run(self.svc, self.ticket.id, &workflow.id, version)?;
        }
        Ok(())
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
        let path = if self.ticket.origin == crate::ticket::Origin::Adopted {
            let pr_number = self
                .ticket
                .pr_number
                .context("adopted ticket has no pr_number")?;
            self.svc
                .workspace
                .adopt(&target, &branch, pr_number)
                .await?
        } else {
            self.svc
                .workspace
                .create(&target, &branch, &self.base_ref()?)
                .await?
        };
        self.ticket.worktree = Some(path);
        Ok(if self.ticket.goal == Goal::Analyze {
            State::Analyzing
        } else {
            State::Implementing
        })
    }

    pub(super) async fn implement(&mut self) -> Result<State> {
        let resumed = self.ticket.session_id.is_some() && self.ticket.summary.is_some();
        Box::pin(self.write_context()).await?;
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

    /// Write issue (and PR) context to `.amaru/context/` so the agent has
    /// the full picture. Also refreshes the ticket body for Jira issues
    /// whose comments are part of the body.
    pub(super) async fn write_context(&mut self) -> Result<()> {
        let worktree = self.worktree()?;
        let dir = super::context::ensure_dir(&worktree)?;
        let (repo, number) = (self.ticket.repo.clone(), self.ticket.number);
        let issue = self.svc.source.issue(&repo, number).await?;
        if self.ticket.key.is_some() {
            self.ticket.body.clone_from(&issue.body);
        }
        super::context::write_issue(&dir, &issue)?;
        let comments = self.svc.source.all_comments(&repo, number).await?;
        super::context::write_comments(&dir, &comments)?;
        self.write_referenced(&dir, &repo, &issue, &comments)
            .await?;
        if let Some(pr_number) = self.ticket.pr_number
            && let Ok(pr) = self.svc.forge.pr(&repo, pr_number).await
        {
            super::context::write_pr(&dir, &pr)?;
        }
        Ok(())
    }

    async fn write_referenced(
        &self,
        dir: &std::path::Path,
        repo: &str,
        issue: &crate::forge::Issue,
        comments: &[crate::forge::IssueComment],
    ) -> Result<()> {
        let refs = super::context::find_references(&issue.body, comments, issue.number);
        for &ref_num in &refs {
            let Ok(ref_issue) = self.svc.source.issue(repo, ref_num).await else {
                continue;
            };
            let ref_comments = self
                .svc
                .source
                .all_comments(repo, ref_num)
                .await
                .unwrap_or_default();
            super::context::write_referenced_issue(dir, ref_num, &ref_issue, &ref_comments)?;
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
            return Box::pin(self.checks_failed(progress, failure)).await;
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
    #[allow(clippy::too_many_lines)]
    pub(super) async fn publish(&mut self) -> Result<State> {
        if let Some(next) = Box::pin(self.ready_to_push()).await? {
            return Ok(next);
        }
        let target = self.target();
        let branch = self.ticket.branch.clone().context("ticket has no branch")?;
        self.ensure_remotes().await?;
        let remote_ref = self.remote_branch()?;
        self.push_branch(&target, &remote_ref).await?;
        self.ticket.rebase_turns = 0;
        self.ticket.scope.turns = 0;
        let is_babysit = self.ticket.adopt_mode == Some(crate::ticket::AdoptMode::Babysit);
        let (pr, known) = if is_babysit && let Some(pr_number) = self.ticket.pr_number {
            let pr = self.svc.forge.pr(&self.ticket.repo, pr_number).await?;
            (pr, true)
        } else {
            let pr = self.ensure_pr(&target, &branch).await?;
            let known = self.ticket.pr_number == Some(pr.number);
            self.ticket.pr_number = Some(pr.number);
            (pr, known)
        };
        self.event(
            "BRANCH_PUSHED",
            &serde_json::json!({
                "branch": branch,
                "pr": pr.number,
                "pr_url": pr.url,
                "new_pr": !known,
                "sha": pr.head_sha,
            }),
        )?;
        self.save()?;
        if known {
            self.answer_review(pr.number).await?;
        }
        self.ticket.checks_skipped_by = None;
        self.ticket.flaky_checks.clear();
        if !known {
            let note = format!("Amaru opened {} for this issue.", pr.url);
            let (repo, number) = (&self.ticket.repo, self.ticket.number);
            self.svc.source.comment(repo, number, &note).await?;
        }
        self.wake_dependents();
        Ok(State::AwaitingReview)
    }

    /// Signal the scheduler to pick up tickets stacked on this one, so they
    /// rebase onto the branch that was just pushed.
    fn wake_dependents(&self) {
        let dependents = self
            .svc
            .store
            .dependents(&self.ticket.repo, self.ticket.number);
        if let Ok(deps) = dependents
            && !deps.is_empty()
        {
            self.log(&format!(
                "waking {} ticket(s) stacked on this one",
                deps.len()
            ));
            self.svc.wake.notify_one();
        }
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
        let is_takeover = t.adopt_mode == Some(crate::ticket::AdoptMode::Takeover);
        let link = if is_takeover {
            "Supersedes"
        } else {
            match (t.complete, jira) {
                _ if self.project.tickets_from.is_some() => "Tests for",
                (true, false) => "Closes",
                (true, true) => "Fixes",
                (false, _) => "Part of",
            }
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
/// dependency whose ticket has no pull request yet to stack on. When the
/// store has no ticket for a dependency, the forge is queried for open
/// pull requests that reference it with a closing keyword.
pub async fn waiting_for(
    svc: &super::Services,
    project: &crate::settings::ProjectSettings,
    blocked_by: &[u64],
) -> Result<Option<String>> {
    for &dependency in blocked_by {
        let parent = svc.store.open_ticket(&project.repo, dependency)?;
        if parent
            .as_ref()
            .is_some_and(|p| p.branch.is_some() && p.pr_number.is_some())
        {
            continue;
        }
        let external = svc.forge.prs_for_issue(&project.repo, dependency).await?;
        if external.iter().any(|pr| pr.open) {
            continue;
        }
        let dep_name = project.issue_name(dependency);
        let dep_ref = match &parent {
            Some(p) => format!("[{}](#/tickets/{})", dep_name, p.id),
            None => format!("{} (not claimed yet)", dep_name),
        };
        return Ok(Some(format!(
            "waiting for {}, which this issue depends on, to have a pull request",
            dep_ref
        )));
    }
    Ok(None)
}
