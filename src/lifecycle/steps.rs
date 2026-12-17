//! The steps from a laimed issue to an open pull request.

use super::{Job, StepEnd, WORKING_LABEL, blocked, try_label, turn::Session, turn::as_refs};
use crate::{
    checks::{self, Progress},
    contract::Status,
    forge::{NewPullRequest, PullRequest, Target},
    settings::{GuardInput, SelfReview},
    ticket::{Goal, Kind, State, slug},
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
        self.choose_goal(&issue.labels);
        // An analysis changes no code, so a pull request does not stand in
        // its way; any other claim, manual or autonomous, adopts it.
        if self.ticket.goal != Goal::Analyze
            && let Some(state) = self.try_adopt_existing(number).await?
        {
            return Ok(state);
        }
        self.ticket.title = issue.title;
        self.ticket.body = issue.body;
        self.ticket.key = issue.key;
        self.ticket.branch = Some(self.branch_name());
        self.ticket.reason = waiting_for(self.svc, self.project, &issue.blocked_by).await?;
        if let Some(reason) = &self.ticket.reason {
            self.log(reason);
            self.note_event("WAITING", &serde_json::json!({ "reason": reason }));
            return Ok(State::Waiting);
        }
        self.choose_base(&issue.blocked_by)?;
        self.start_mapped(&issue.labels)?;
        try_label(self.svc, &mut self.ticket, WORKING_LABEL).await;
        self.announce_issue().await?;
        Ok(State::Preparing)
    }

    async fn announce_issue(&self) -> Result<()> {
        let branch = self.ticket.branch.clone().unwrap_or_default();
        let note = if self.ticket.goal == Goal::Analyze {
            "Amaru is analyzing this issue.".to_owned()
        } else {
            format!("Amaru is working on this issue on branch `{branch}`.")
        };
        self.comment_on_issue(&note).await
    }

    /// An open pull request for the issue, found the way its kind is
    /// referenced. A failed lookup fails the turn: implementing from scratch
    /// could open a second pull request.
    async fn any_pr_for_issue(&self, number: u64) -> Result<Option<crate::forge::PullRequest>> {
        // `prepare_issue` runs before the Jira key is stored, so derive the
        // reference from the project, which maps the number to the right kind.
        let issue = self.project.issue_ref(number);
        let prs = self
            .svc
            .forge
            .prs_for_issue(&self.ticket.repo, &issue)
            .await?;
        Ok(prs.into_iter().find(|pr| pr.open))
    }

    /// Adopt an open pull request that already addresses the issue, the way
    /// a person chose. The daemon never picks the mode itself: without one,
    /// or when babysitting needs a push access the daemon lacks, the ticket
    /// stops and asks.
    async fn try_adopt_existing(&mut self, number: u64) -> Result<Option<State>> {
        let Some(pr) = self.any_pr_for_issue(number).await? else {
            return Ok(None);
        };
        let reference = self.ticket.reference();
        let Some(mode) = self.ticket.impl_data().and_then(|d| d.adopt_mode) else {
            return Err(self.ask_for_mode(
                &pr,
                format!(
                    "PR #{n} addresses this issue — choose babysit or takeover on the web \
                     page, or with `amaru claim {reference} --babysit` / `--takeover`. \
                     Babysit pushes to its branch; takeover continues it in a new pull request",
                    n = pr.number,
                ),
            ));
        };
        let push_to = match mode {
            crate::ticket::AdoptMode::Takeover => None,
            crate::ticket::AdoptMode::Babysit => self.babysit_target(&pr).await?,
        };
        self.adopt_existing_pr(pr, mode, push_to).await.map(Some)
    }

    /// Where babysitting `pr` pushes, or a stop that asks a person again
    /// when the daemon cannot push to its branch.
    async fn babysit_target(&mut self, pr: &PullRequest) -> Result<Option<String>> {
        if let Some(push_to) = crate::actions::push_target(self.svc, self.project, pr).await? {
            return Ok(push_to);
        }
        let reason = format!(
            "cannot babysit PR #{n}: the daemon cannot push to {repo}. Choose takeover with \
             `amaru claim {reference} --takeover`, or give it write access there and choose \
             babysit again",
            n = pr.number,
            repo = pr.head_repo,
            reference = self.ticket.reference(),
        );
        Err(self.ask_for_mode(pr, reason))
    }

    /// Stop until a person chooses how to adopt `pr`: claiming the ticket
    /// again with a mode settles it (`actions::claim`).
    fn ask_for_mode(&mut self, pr: &PullRequest, reason: String) -> anyhow::Error {
        // Record what the block waits for, or fail loudly: a block without
        // `awaiting_mode` would strand the ticket, as nothing would treat it
        // as waiting for a mode choice (`maintain`, `claimed_again`).
        match self.ticket.impl_data_mut_or_err() {
            Ok(d) => {
                d.adopt_mode = None;
                d.awaiting_mode = Some(pr.number);
                blocked(reason)
            }
            Err(e) => e,
        }
    }

    async fn adopt_existing_pr(
        &mut self,
        pr: PullRequest,
        mode: crate::ticket::AdoptMode,
        push_to: Option<String>,
    ) -> Result<State> {
        self.log(&format!("adopting existing PR #{} ({mode:?})", pr.number));
        self.ticket.origin = crate::ticket::Origin::Adopted;
        let d = self.ticket.impl_data_mut_or_err()?;
        d.adopt_mode = Some(mode);
        d.awaiting_mode = None;
        self.ticket.pr_number = Some(pr.number);
        let branch = format!("{}adopt-{}", self.project.branch_prefix, pr.number);
        self.ticket.branch = Some(branch);
        self.ticket.base = Some(self.project.base_branch.clone());
        match mode {
            crate::ticket::AdoptMode::Babysit => {
                self.ticket.head_ref = Some(pr.head_ref.clone()).filter(|r| !r.is_empty());
                self.ticket.babysit_head_sha = Some(pr.head_sha.clone()).filter(|s| !s.is_empty());
                self.ticket.push_to = push_to;
            }
            crate::ticket::AdoptMode::Takeover => {
                self.ticket.impl_data_mut_or_err()?.supersedes = Some(pr.number);
                // `prs_for_issue` finds only pull requests that close the
                // issue: the work taken over claims to complete it, until an
                // agent turn reports otherwise.
                self.ticket.complete = true;
            }
        }
        self.save()?;
        self.start_adopt_workflow()?;
        Ok(State::Preparing)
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
        self.require_adopt_mode()?;
        let babysit = self.ticket.impl_data().and_then(|d| d.adopt_mode)
            == Some(crate::ticket::AdoptMode::Babysit);
        if babysit {
            let mut changed = false;
            if self.ticket.head_ref.is_none() && !pr.head_ref.is_empty() {
                self.ticket.head_ref = Some(pr.head_ref.clone());
                changed = true;
            }
            if self.ticket.babysit_head_sha.is_none() && !pr.head_sha.is_empty() {
                self.ticket.babysit_head_sha = Some(pr.head_sha.clone());
                changed = true;
            }
            if changed {
                self.save()?;
            }
        }
        self.start_adopt_workflow()?;
        Ok(State::Preparing)
    }

    /// An adopted ticket from before babysit and takeover existed has no
    /// mode, and guessing one could push to someone else's branch or open a
    /// second pull request: a person decides.
    fn require_adopt_mode(&self) -> Result<()> {
        if self.ticket.origin != crate::ticket::Origin::Adopted
            || self
                .ticket
                .impl_data()
                .is_some_and(|d| d.adopt_mode.is_some())
        {
            return Ok(());
        }
        let reference = self.ticket.reference();
        Err(blocked(format!(
            "{reference} was adopted before Amaru asked how to adopt a pull request, so it has \
             no mode. Cancel this ticket and claim the pull request again to choose one: in the \
             web Claim dialog with the Babysit/Takeover selector, or with \
             `amaru claim {reference} --babysit` or `amaru claim {reference} --takeover`."
        )))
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
            self.ticket.set_analyze();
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
            let parent = self.svc.store.open_ticket(
                &self.ticket.repo,
                &Kind::issues_of(self.project),
                dependency,
            )?;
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
        self.ensure_stacked_base(&target).await?;
        let path = if self.ticket.origin == crate::ticket::Origin::Adopted {
            self.adopt_worktree(&target, &branch).await?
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

    /// A stacked branch starts from its parent's `origin/<branch>`, so fetch
    /// that tracking ref before the worktree is created from it.
    async fn ensure_stacked_base(&self, target: &Target) -> Result<()> {
        if let Some(parent_branch) = self
            .ticket
            .base
            .clone()
            .filter(|_| self.ticket.stacked_on.is_some())
        {
            let mirror = self.svc.workspace.mirror(&target.upstream);
            self.svc
                .workspace
                .fetch_ref(&mirror, &parent_branch)
                .await?;
        }
        Ok(())
    }

    /// A worktree on the adopted pull request's head. The files it changes
    /// already belong to the change: the agent is not asked whether to keep
    /// its author's work.
    async fn adopt_worktree(
        &mut self,
        target: &Target,
        branch: &str,
    ) -> Result<std::path::PathBuf> {
        let pr_number = self
            .ticket
            .pr_number
            .context("adopted ticket has no pr_number")?;
        let worktree = self.svc.workspace.adopt(target, branch, pr_number).await?;
        let changed = self
            .svc
            .workspace
            .changed(&worktree, &self.base_ref()?)
            .await?;
        let files = &mut self.ticket.scope.files;
        for file in changed {
            if !files.contains(&file) {
                files.push(file);
            }
        }
        // Remember the commit the worktree is on, so a later catch-up takes in
        // the commits someone else pushes before the daemon pushes its own.
        // Ask Git, not GitHub: the worktree came from `refs/pull/N/head`, which
        // GitHub updates asynchronously, so `ls-remote` of the head branch can
        // already be ahead; recording that tip would mark a commit not in HEAD
        // as seen and force-push over it on the first publish.
        self.ticket.remote_seen = Some(self.svc.workspace.head(&worktree).await?);
        Ok(worktree)
    }

    pub(super) async fn implement(&mut self) -> Result<State> {
        let resumed = self.ticket.session_id.is_some() && self.ticket.summary.is_some();
        Box::pin(self.prepare_agent_input()).await?;
        let mut vars = self.issue_vars();
        let tests = self.ticket.subject().tested_repo().is_some();
        let name = match (resumed, tests) {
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
        self.accept(report).await?;
        self.commit_leftovers("Complete the agent's changes")
            .await?;
        self.require_commits().await?;
        Ok(State::Checking)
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

    /// The classic lifecycle's next state after a shared step ended.
    pub(super) fn next_state(&self, end: StepEnd) -> State {
        match end {
            StepEnd::ChecksPassed => self.after_checks(),
            StepEnd::ReviewPassed => State::Publishing,
            StepEnd::Changed | StepEnd::NeedsFix => State::Checking,
            StepEnd::Published(_) | StepEnd::NoFeedback => State::AwaitingReview,
        }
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
    pub(super) async fn check(&mut self) -> Result<StepEnd> {
        if self.skip_checks()? {
            self.ticket.checks = None;
            return Ok(StepEnd::ChecksPassed);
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
        Ok(StepEnd::ChecksPassed)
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
    ) -> Result<StepEnd> {
        self.log(&format!(
            "check `{}` failed ({})",
            failure.name, failure.exit
        ));
        self.event("CHECK_FAILED", &serde_json::to_value(&failure)?)?;
        let Some(failure) = self.rerun(failure).await? else {
            self.ticket.checks = None;
            return Ok(StepEnd::ChecksPassed);
        };
        self.ticket.fix_rounds += 1;
        progress.failure = Some(failure.clone());
        self.ticket.checks = Some(progress);
        self.save()?;
        if self.worker == Some(false) {
            // The checks hold no slot, and the agent needs one: the scheduler
            // goes on with the ticket on a slot.
            self.log("the agent fixes it once it has a worker slot");
            return Ok(StepEnd::NeedsFix);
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
    async fn fix_checks(&mut self, failure: &checks::Failure) -> Result<StepEnd> {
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
        self.accept(report).await?;
        self.commit_leftovers("Fix the project checks").await?;
        Ok(StepEnd::Changed)
    }

    /// An independent reviewer session looks at the change before it is published.
    pub(super) async fn self_review(&mut self) -> Result<StepEnd> {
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
            return Ok(StepEnd::ReviewPassed);
        }
        let prompt = self
            .svc
            .prompts
            .render("address_self_review", &[("findings", &review.summary)]);
        let report = self.turn(&self.agent()?, &prompt, Session::Ticket).await?;
        self.accept(report).await?;
        self.commit_leftovers("Address the review findings").await?;
        Ok(StepEnd::Changed)
    }

    /// Push the branch and open (or find) the pull request. On a branch
    /// that has a pull request already, this ends a review round or a
    /// guidance turn: a rebased branch replaces the one on `origin`, and the
    /// feedback the round addressed is answered. `Changed` instead, without
    /// a push, when the agent changed the branch on the way.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn publish(&mut self) -> Result<StepEnd> {
        let is_babysit = self.ticket.impl_data().and_then(|d| d.adopt_mode)
            == Some(crate::ticket::AdoptMode::Babysit);
        // Babysit builds on the contributor's branch: bring in any commits
        // they pushed since Amaru last looked *before* the branch is repaired
        // or rebased onto its base, so the base rebase lands on top of their
        // work instead of replaying the base under it.
        if is_babysit {
            Box::pin(self.catch_up_babysit()).await?;
        }
        if Box::pin(self.ready_to_push()).await? {
            return Ok(StepEnd::Changed);
        }
        self.require_adopt_mode()?;
        let target = self.target();
        let branch = self.ticket.branch.clone().context("ticket has no branch")?;
        self.ensure_remotes().await?;
        let remote_ref = self.remote_branch()?;
        let push = if is_babysit {
            // Babysit pushes to the contributor's own branch, over the tip it
            // caught up to, so a commit they pushed since never gets lost.
            Box::pin(self.babysit_push(&target, &remote_ref)).await
        } else {
            self.push_branch(&target, &remote_ref).await
        };
        if let Err(e) = push {
            if e.is::<super::ContributorMoved>() {
                // Someone pushed after the catch-up: the next round takes their
                // commits in rather than force over them.
                self.log("someone pushed to the branch again; taking their commits in next round");
                return Ok(StepEnd::Changed);
            }
            return Err(self.lost_push_access().await?.unwrap_or(e));
        }
        self.ticket.rebase_turns = 0;
        self.ticket.scope.turns = 0;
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
            self.answer_review(&pr).await?;
        }
        self.ticket.checks_skipped_by = None;
        self.ticket.flaky_checks.clear();
        if !known {
            let note = format!("Amaru opened {} for this issue.", pr.url);
            self.comment_on_issue(&note).await?;
        }
        self.wake_dependents();
        Ok(StepEnd::Published(pr.number))
    }

    /// After a failed push, the reason to stop when babysitting a pull
    /// request the daemon can no longer push to: retrying would fail the
    /// same way, and only a person can give the access back or choose a
    /// takeover. None for any other failure.
    async fn lost_push_access(&self) -> Result<Option<anyhow::Error>> {
        let babysit = self.ticket.impl_data().and_then(|d| d.adopt_mode)
            == Some(crate::ticket::AdoptMode::Babysit);
        let Some(pr_number) = self.ticket.pr_number.filter(|_| babysit) else {
            return Ok(None);
        };
        let pr = self.svc.forge.pr(&self.ticket.repo, pr_number).await?;
        if crate::actions::push_target(self.svc, self.project, &pr)
            .await?
            .is_some()
        {
            return Ok(None);
        }
        Ok(Some(blocked(format!(
            "Amaru can no longer push to {repo}, the branch of PR #{pr_number}. Give it write \
             access there again and unblock this ticket, or cancel it and claim the pull \
             request with `--takeover`",
            repo = pr.head_repo,
        ))))
    }

    /// Queue the tickets stacked on this one for maintenance now, so they
    /// rebase onto the branch that was just pushed without waiting for the next
    /// regular poll. Best-effort: a store error is logged, not dropped.
    fn wake_dependents(&self) {
        match self
            .svc
            .store
            .dependents(&self.ticket.repo, self.ticket.number)
        {
            Ok(deps) if !deps.is_empty() => {
                self.log(&format!(
                    "waking {} ticket(s) stacked on this one",
                    deps.len()
                ));
                for dep in deps {
                    self.svc.queue_wake(dep.id);
                }
            }
            Ok(_) => {}
            Err(e) => self.log(&format!("cannot look up dependents to wake: {e:#}")),
        }
    }

    /// Push Amaru's work to the babysat branch, force-pushing with a lease on
    /// the tip the catch-up based on (`babysit_head_sha`), so a commit the
    /// contributor pushed since is never overwritten — the lease is checked
    /// against that tip, not the branch's live tip, so a race fails the push
    /// and the next round catches up. A plain push when the branch is not on
    /// the remote yet (nothing to protect). The commit Amaru leaves is
    /// remembered for next time.
    async fn babysit_push(&mut self, target: &Target, branch: &str) -> Result<()> {
        let worktree = self.worktree()?;
        let on_remote = self
            .svc
            .workspace
            .pushed(&worktree, branch)
            .await?
            .is_some();
        match self.ticket.babysit_head_sha.clone().filter(|_| on_remote) {
            Some(lease) => {
                self.svc
                    .workspace
                    .force_push(&worktree, target, branch, &lease)
                    .await?;
            }
            None => self.svc.workspace.push(&worktree, target, branch).await?,
        }
        self.after_babysit_push().await
    }

    /// Remember the commit Amaru's push left on the babysat branch, so the
    /// next round's lease is checked against it.
    async fn after_babysit_push(&mut self) -> Result<()> {
        self.ticket.babysit_head_sha = Some(self.svc.workspace.head(&self.worktree()?).await?);
        self.ticket.babysit_commits = None;
        self.ticket.lease = None;
        self.save()
    }

    /// Build on the babysat branch's commits the contributor pushed since Amaru
    /// last looked: replay Amaru's own commits onto the branch's current tip
    /// with `rebase --onto`, and record the contributor's files in the change's
    /// scope, the way the adopted pull request's files are, so a later scope
    /// turn does not take them out of the contributor's own pull request. The
    /// fetched tip is kept as `babysit_head_sha`, the lease the push uses.
    /// Gives back the contributor's new commits (empty when there are none);
    /// stops the ticket when they conflict with Amaru's work.
    ///
    /// Whether the contributor pushed is decided by comparing the fetched tip
    /// with `babysit_head_sha` — not by whether `HEAD` contains the tip, which
    /// is also false after Amaru rebased the branch onto a moved base.
    pub(super) async fn catch_up_babysit(&mut self) -> Result<Vec<String>> {
        let branch = self.remote_branch()?;
        let target = self.target();
        let worktree = self.worktree()?;
        let Some(remote) = self
            .svc
            .workspace
            .fetch_branch(&worktree, &target, &branch)
            .await?
        else {
            // The branch is not on the remote yet: nothing to catch up to.
            return Ok(Vec::new());
        };
        let Some(base) = self.babysit_baseline(&remote).await? else {
            return Ok(Vec::new());
        };
        Box::pin(self.incorporate_contributor(&branch, &base, &remote)).await
    }

    /// The commit to replay Amaru's work from, given the babysat branch's tip
    /// `remote`, or `None` when there is nothing to replay. The tip is
    /// remembered as `babysit_head_sha` in the nothing-to-replay cases.
    async fn babysit_baseline(&mut self, remote: &str) -> Result<Option<String>> {
        let seen = self.ticket.babysit_head_sha.clone();
        if seen.as_deref() == Some(remote) {
            // The contributor pushed nothing since Amaru last looked.
            return Ok(None);
        }
        let worktree = self.worktree()?;
        if self.svc.workspace.contains(&worktree, remote).await? {
            // HEAD already has every commit on the branch: it started from this
            // tip (a re-created worktree, or a push between the claim and the
            // job), or a person rebased onto it after a conflict. Nothing to
            // replay, so just take the tip as the new baseline.
            self.ticket.babysit_head_sha = Some(remote.to_owned());
            self.ticket.babysit_commits = None;
            self.save()?;
            return Ok(None);
        }
        let Some(seen) = seen else {
            // No recorded tip (a ticket from before the sha was kept): the
            // merge-base is the baseline, so Amaru's commits are replayed, not
            // dropped by the lease.
            let base = self
                .svc
                .workspace
                .merge_base(&worktree, "HEAD", remote)
                .await?;
            return Ok(Some(base));
        };
        if self.svc.workspace.contains(&worktree, &seen).await? {
            // The branch was not rewritten since the last push: Amaru's commits
            // sit directly on the tip Amaru last saw, so replay from there.
            return Ok(Some(seen));
        }
        // Amaru rewrote its branch (freshen onto a moved base, or
        // repair_history) without pushing it, so the last-seen tip is no longer
        // an ancestor of HEAD. Replaying from it would drag the base's and the
        // contributor's commits onto the contributor's tip; replay only Amaru's
        // own commits instead.
        self.rewritten_babysit_base(&seen).await
    }

    /// The base to replay only Amaru's own commits from after the babysat branch
    /// was rewritten since the last push: the commit `babysit_commits` back from
    /// HEAD. Blocks rather than guess when that count is missing or no longer
    /// matches Amaru's commits (the agent's rebase squashed or dropped one), so
    /// the base's and the contributor's commits are never replayed onto the tip.
    async fn rewritten_babysit_base(&mut self, seen: &str) -> Result<Option<String>> {
        let worktree = self.worktree()?;
        let Some(n) = self.ticket.babysit_commits else {
            return Err(self.rewrite_conflict("Amaru has no record of its own commit count"));
        };
        // Cross-check: Amaru's commits are HEAD minus the base and the
        // contributor's own commits. The base moved on and the contributor's
        // count comes from the tip Amaru last saw; if they do not leave exactly
        // `n` commits, the recorded count is stale and `HEAD~n` would cut into
        // the contributor's work.
        let base_ref = self.base_ref()?;
        self.svc.workspace.sync(&self.target()).await?;
        let above = self.svc.workspace.ahead(&worktree, &base_ref).await?;
        let fork = self
            .svc
            .workspace
            .merge_base(&worktree, seen, &base_ref)
            .await?;
        let contributor = self
            .svc
            .workspace
            .count(&worktree, &format!("{fork}..{seen}"))
            .await?;
        if above.saturating_sub(contributor) != u64::from(n) {
            return Err(self.rewrite_conflict("Amaru's own commit count changed in the rebase"));
        }
        let base = self
            .svc
            .workspace
            .resolve(&worktree, &format!("HEAD~{n}"))
            .await?;
        Ok(Some(base))
    }

    /// Block when Amaru rebased its babysat branch onto the moved base and the
    /// contributor pushed to it meanwhile, and Amaru cannot tell its own commits
    /// apart to replay only them. Names the worktree and does not blame the
    /// contributor's files, which are not the cause.
    fn rewrite_conflict(&self, why: &str) -> anyhow::Error {
        let worktree = self
            .ticket
            .worktree
            .as_ref()
            .map(|w| format!(" in Amaru's worktree at `{}`", w.display()))
            .unwrap_or_default();
        blocked(format!(
            "Amaru rebased the babysat branch `{branch}` onto its moved base, and the \
             contributor pushed to it meanwhile ({why}). Rebase Amaru's own commits onto the \
             contributor's branch{worktree} and unblock this ticket, or cancel it and claim the \
             pull request with `amaru claim {reference} --takeover`.",
            branch = self
                .ticket
                .head_ref
                .as_deref()
                .unwrap_or("the pull request's branch"),
            reference = self.ticket.reference(),
        ))
    }

    /// Replay Amaru's commits since `base` onto the contributor's new tip
    /// `remote`, record the files they changed in the change's scope, and
    /// remember the tip as `babysit_head_sha`; a conflict stops the ticket.
    async fn incorporate_contributor(
        &mut self,
        branch: &str,
        base: &str,
        remote: &str,
    ) -> Result<Vec<String>> {
        let worktree = self.worktree()?;
        let (incorporated, files) = self.contributor_delta(&worktree, base, remote).await?;
        if let Some(conflicts) = self
            .svc
            .workspace
            .rebase_onto_conflicts(&worktree, remote, base)
            .await?
        {
            return Err(self.babysit_conflict(branch, &conflicts));
        }
        self.add_to_scope(files);
        self.ticket.babysit_head_sha = Some(remote.to_owned());
        self.ticket.babysit_commits = None;
        self.note_contributor_commits(branch, &incorporated);
        self.save()?;
        Ok(incorporated)
    }

    /// The contributor's new commits (as `<sha> <subject>`) and the files they
    /// changed, counted against the tip Amaru last saw rather than the replay
    /// base, which after a rewrite is `HEAD~n` and shares no commit ids with
    /// the contributor's branch.
    async fn contributor_delta(
        &self,
        worktree: &std::path::Path,
        base: &str,
        remote: &str,
    ) -> Result<(Vec<String>, Vec<String>)> {
        let from = self
            .ticket
            .babysit_head_sha
            .clone()
            .unwrap_or_else(|| base.to_owned());
        let commits = self
            .svc
            .workspace
            .commits_between(worktree, &from, remote)
            .await?;
        let files = self
            .svc
            .workspace
            .changed_between(worktree, &from, remote)
            .await?;
        Ok((commits, files))
    }

    /// Add files to the change's scope, keeping each one once.
    fn add_to_scope(&mut self, files: Vec<String>) {
        for file in files {
            if !self.ticket.scope.files.contains(&file) {
                self.ticket.scope.files.push(file);
            }
        }
    }

    /// Log and record the contributor commits a babysit catch-up brought in.
    fn note_contributor_commits(&self, branch: &str, incorporated: &[String]) {
        if incorporated.is_empty() {
            return;
        }
        self.log(&format!(
            "the contributor pushed {} commit(s) to `{branch}`; building on them",
            incorporated.len()
        ));
        self.note_event(
            "CONTRIBUTOR_COMMITS",
            &serde_json::json!({ "branch": branch, "commits": incorporated }),
        );
    }

    /// The reason to stop when Amaru cannot build its work on top of the
    /// commits the contributor pushed to the babysat branch: the files that
    /// conflict, where Amaru's branch is, and what a person must do.
    fn babysit_conflict(&self, branch: &str, files: &[String]) -> anyhow::Error {
        let where_ = if files.is_empty() {
            String::new()
        } else {
            format!(" in {}", files.join(", "))
        };
        let worktree = self
            .ticket
            .worktree
            .as_ref()
            .map(|w| format!(" in Amaru's worktree at `{}`", w.display()))
            .unwrap_or_default();
        blocked(format!(
            "the contributor pushed commits to `{branch}` that conflict with Amaru's work{where_}. \
             Rebase Amaru's branch onto the contributor's{worktree} and resolve the conflicts, \
             then unblock this ticket, or cancel it and claim the pull request with \
             `amaru claim {reference} --takeover`.",
            reference = self.ticket.reference(),
        ))
    }

    /// Put the branch in order for the push: history repaired, leftovers
    /// committed, work on it, and on the latest base. True when the agent
    /// changed the branch on the way, so it goes through the checks first.
    async fn ready_to_push(&mut self) -> Result<bool> {
        Box::pin(self.repair_history()).await?;
        self.commit_leftovers("Complete the agent's changes")
            .await?;
        if self.ticket.pr_number.is_none() {
            self.require_commits().await?;
        }
        if Box::pin(self.keep_to_the_change()).await? {
            return Ok(true);
        }
        // Take in the pull request author's pushes before the base moved on:
        // the contributor's commits first, then the base.
        if Box::pin(self.catch_up(true)).await? {
            return Ok(true);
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
        let subject = t.subject();
        if subject.tested_repo().is_some() {
            return format!("Tests for {}: {}", subject.short(), t.title);
        }
        match subject.jira_key() {
            Some(key) if !t.title.starts_with(key) => format!("{key}: {}", t.title),
            _ => t.title.clone(),
        }
    }

    /// How the pull request names another issue of the project, such as
    /// the one it stacks on: `#42`, `owner/name#42` in the repository the
    /// tickets come from, or a link to Jira.
    fn issue_link(&self, number: u64) -> String {
        match (&self.project.jira, &self.project.tickets_from) {
            (Some(jira), _) => format!("[{}]({})", jira.key(number), jira.browse_url(number)),
            (None, Some(from)) => format!("{from}#{number}"),
            (None, None) => format!("#{number}"),
        }
    }

    fn pr_body(&self, log: &str) -> String {
        let t = &self.ticket;
        let subject = t.subject();
        // A takeover of a pull request supersedes it; one that came from an
        // issue closes the issue as usual, and names the pull request too.
        let link = if t.number_is_pr() {
            "Supersedes"
        } else {
            subject.closing_word(t.complete)
        };
        let supersedes = t
            .impl_data()
            .and_then(|d| d.supersedes)
            .filter(|_| !t.number_is_pr())
            .map(|n| format!("\n\nSupersedes #{n}."))
            .unwrap_or_default();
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
            "{link} {}{supersedes}{stacked}\n\n## Summary\n{summary}{decisions}\n\n## Commits\n{log}\n## Verification\n{}\n\n_Opened by Amaru Light._",
            subject.markdown(self.project.jira.as_ref()),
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
        let parent = svc
            .store
            .open_ticket(&project.repo, &Kind::issues_of(project), dependency)?;
        if parent
            .as_ref()
            .is_some_and(|p| p.branch.is_some() && p.pr_number.is_some())
        {
            continue;
        }
        let dep_issue = project.issue_ref(dependency);
        let external = svc.forge.prs_for_issue(&project.repo, &dep_issue).await?;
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
