//! The steps from a laimed issue to an open pull request.

use super::{
    Cancelled, Job, Phase, StepEnd, WORKING_LABEL, blocked, effort_assessed, ended_pull,
    plan::LEVELS, plan::Replan, risk, try_label, turn::Session, turn::as_refs,
};
use crate::{
    checks::{self, Progress},
    contract::{Report, Status},
    forge::{NewPullRequest, PullRequest, Target},
    lifecycle::risk::RiskAssessment,
    settings::{GuardInput, Level, SelfReview},
    ticket::{
        Effort, EffortSource, Goal, IssueRef, Kind, Owed, ReviewEffort, State, Subject, slug,
    },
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
        let (_, issue) = self.read_issue().await?;
        if !issue.open {
            return Ok(State::Cancelled);
        }
        self.choose_goal(&issue.labels);
        // An analysis changes no code, so a pull request does not stand in
        // its way; any other claim, manual or autonomous, adopts it.
        if self.ticket.goal() != Goal::Analyze
            && let Some(state) = self.try_adopt_existing(self.ticket.number).await?
        {
            return Ok(state);
        }
        self.ticket.title = issue.title;
        self.ticket.body = issue.body;
        self.ticket.key = issue.key;
        self.ticket.branch = Some(self.branch_name());
        let siblings = self.ticket.kind.siblings(self.project);
        self.ticket.reason =
            waiting_for(self.svc, self.project, &siblings, &issue.blocked_by).await?;
        if let Some(state) = self.waits() {
            return Ok(state);
        }
        // Before the issue hears of the work: parents that conflict leave
        // the ticket waiting, with nothing posted.
        self.ticket.reason = self.choose_base(&issue.blocked_by).await?;
        if let Some(state) = self.waits() {
            return Ok(state);
        }
        self.start_mapped(&issue.labels)?;
        try_label(self.svc, &mut self.ticket, WORKING_LABEL).await;
        self.announce_issue().await?;
        Ok(State::Preparing)
    }

    /// WAITING, noted, when the ticket has a reason to wait.
    fn waits(&self) -> Option<State> {
        let reason = self.ticket.reason.as_ref()?;
        self.log(reason);
        self.note_event("WAITING", &serde_json::json!({ "reason": reason }));
        Some(State::Waiting)
    }

    async fn announce_issue(&self) -> Result<()> {
        let branch = self.ticket.branch.clone().unwrap_or_default();
        let note = if self.ticket.goal() == Goal::Analyze {
            "Amaru is analyzing this issue.".to_owned()
        } else {
            format!("Amaru is working on this issue on branch `{branch}`.")
        };
        super::comment_on(self.svc, self.ticket.forge_item().as_ref(), &note).await
    }

    /// An open pull request for the issue, found the way its kind is
    /// referenced. A failed lookup fails the turn: implementing from scratch
    /// could open a second pull request.
    async fn any_pr_for_issue(&self, number: u64) -> Result<Option<crate::forge::PullRequest>> {
        // What the ticket works on, as its kind names it (`Ticket::subject`).
        // A Jira ticket that somehow has no key yet falls back to the project,
        // which derives the key from the number.
        let issue = match self.ticket.subject() {
            Subject::Issue(IssueRef::GitHub(_)) if self.ticket.kind == Kind::Jira => {
                self.project.issue_ref(number)
            }
            Subject::Issue(reference) => reference,
            // An adopted pull-request ticket never reaches `prepare_issue`.
            Subject::PullRequest(_) => self.project.issue_ref(number),
        };
        let in_repo = issue.pr_repo(&self.ticket.repo);
        let prs = self.svc.forge.prs_for_issue(in_repo, &issue).await?;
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
        if let Kind::Fork(fork) = &self.ticket.kind {
            // A fork issue's ticket always works on the fork first: adopting
            // would turn it into upstream work it cannot promote.
            return Err(blocked(format!(
                "{fork}#{n} already addresses this fork issue, and a fork issue's ticket cannot adopt a pull request: the ticket continues once that pull request is closed and the ticket unblocked, or the issue's upstream pull request can be claimed instead",
                n = pr.number,
            )));
        }
        let Some(mode) = self.ticket.impl_data().and_then(|d| d.adopt_mode) else {
            return Err(self.ask_for_mode(
                &pr,
                format!(
                    "PR #{n} addresses this issue, and Amaru needs a mode for it: babysit \
                     pushes to its branch, takeover continues it in a new pull request. The \
                     choice is made on the web page, or with `amaru claim {reference} \
                     --babysit` / `--takeover`",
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
            "cannot babysit PR #{n}: babysit pushes to the branch of that pull request, and \
             the daemon has no write access to {repo}. Takeover does not need it, and is \
             chosen with `amaru claim {reference} --takeover`",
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
        // The adopted pull request is upstream: a fork-first ticket would look
        // for it inside the fork (`Ticket::pr_repo`).
        d.fork_first = false;
        self.ticket.set_pr(pr.number);
        let branch = format!("{}adopt-{}", self.project.branch_prefix, pr.number);
        self.ticket.branch = Some(branch);
        self.ticket.base = Some(self.project.base_branch.clone());
        match mode {
            crate::ticket::AdoptMode::Babysit => {
                self.ticket.head_ref = Some(pr.head_ref.clone()).filter(|r| !r.is_empty());
                self.ticket.push_to = push_to;
            }
            crate::ticket::AdoptMode::Takeover => {
                self.ticket.impl_data_mut_or_err()?.supersedes = Some(pr.number);
                // `prs_for_issue` keeps only pull requests that address the
                // issue the way its kind is referenced (a closing keyword, a
                // Jira key in the title, `Tests for`), so the work taken over
                // claims to complete it, until an agent turn reports otherwise.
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
        let adopted = self
            .ticket
            .pr()
            .context("adopted ticket has no pull request")?;
        let pr = self.svc.forge.pr(&adopted.repo, adopted.number).await?;
        if !pr.open {
            return Ok(State::Cancelled);
        }
        self.require_adopt_mode()?;
        let babysit = self.ticket.impl_data().and_then(|d| d.adopt_mode)
            == Some(crate::ticket::AdoptMode::Babysit);
        if babysit && self.ticket.head_ref.is_none() && !pr.head_ref.is_empty() {
            self.ticket.head_ref = Some(pr.head_ref.clone());
            self.save()?;
        }
        self.start_adopt_workflow()?;
        Ok(State::Preparing)
    }

    /// An adopted ticket from before babysit and takeover existed has no
    /// mode, and guessing one could push to someone else's branch or open a
    /// second pull request: a person decides. Remember the pull request it
    /// adopts in `awaiting_mode`, so claiming the ticket again with a mode
    /// settles this same ticket (`actions::claimed_again`) instead of making a
    /// new one, and the blocked comment asks for a mode instead of advice that
    /// would only loop (`block_comment`). A ticket that opened its own pull
    /// request names the original it took over in `supersedes`; otherwise
    /// `pr_number` is the original, so the daemon never mistakes its own pull
    /// request for the contributor's.
    fn require_adopt_mode(&mut self) -> Result<()> {
        if self.ticket.origin != crate::ticket::Origin::Adopted
            || self
                .ticket
                .impl_data()
                .is_some_and(|d| d.adopt_mode.is_some())
        {
            return Ok(());
        }
        let pr_number = self.ticket.pr().map(|p| p.number);
        let d = self.ticket.impl_data_mut_or_err()?;
        d.awaiting_mode = d.supersedes.or(pr_number);
        let reference = self.ticket.reference();
        Err(blocked(format!(
            "{reference} was adopted before Amaru asked how to adopt a pull request, so it has \
             no mode. Claiming it again picks one: in the web Claim dialog, or with \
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
        if self.ticket.goal() != Goal::Implement || store.runs(&query)?.1 > 0 {
            return Ok(());
        }
        let mapped = store.workflow_for(&self.ticket.repo, labels)?;
        if self.ticket.fork_first() {
            return self.start_fork_first(mapped.as_deref());
        }
        if let Some(workflow) = mapped {
            self.start_run(&workflow)?;
        }
        Ok(())
    }

    /// A fork-first ticket runs a workflow that can promote it: the one its
    /// labels map to when that has a Promote step, else the built-in
    /// Contributor workflow. Never the classic lifecycle, which cannot.
    fn start_fork_first(&self, mapped: Option<&str>) -> Result<()> {
        if self.ticket.fork().is_none() {
            return Err(blocked(
                "this ticket works on the fork first, but it was claimed without a fork",
            ));
        }
        let Some(id) = mapped else {
            return self
                .start_run(crate::workflow::builtin::CONTRIBUTOR_ID)
                .map(drop);
        };
        let store = &self.svc.store;
        let workflow = store
            .workflow(id)?
            .with_context(|| format!("no workflow {id}"))?;
        let graph = match workflow.published {
            Some(version) => store.version(id, version)?.map(|v| v.graph),
            None => None,
        };
        if !graph
            .as_ref()
            .is_some_and(crate::workflow::model::Graph::promotes)
        {
            return Err(blocked(format!(
                "workflow {} has no Promote step, and this ticket works on the fork first",
                workflow.name
            )));
        }
        self.start_run(id).map(drop)
    }

    fn branch_name(&self) -> String {
        format!(
            "{}{}-{}",
            self.project.branch_prefix,
            self.ticket.label(),
            slug(&self.ticket.title)
        )
    }

    /// Start from the base branch, or stack on the tickets this one depends
    /// on: on the one parent's branch, or on an integration branch built from
    /// several (see `stack`). The reason to wait when the parents conflict.
    async fn choose_base(&mut self, blocked_by: &[u64]) -> Result<Option<String>> {
        self.ticket.base = Some(self.project.base_branch.clone());
        self.ticket.unstack();
        let parents =
            super::stack::stackable_parents(self.svc, self.project, &self.ticket.kind, blocked_by)?;
        if parents.is_empty() {
            return Ok(None);
        }
        Box::pin(self.stack_on(parents, blocked_by)).await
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
        Box::pin(self.settle_on_base()).await?;
        Ok(if self.ticket.goal() == Goal::Analyze {
            State::Analyzing
        } else if self.needs_plan_phase() {
            // A project that opts into effort or the plan phase triages and
            // plans first; one that does not goes straight to implementing.
            State::Planning
        } else {
            State::Implementing
        })
    }

    /// A stacked branch starts from its parent's, or its integration
    /// branch's, `origin/<branch>`, so fetch that tracking ref before the
    /// worktree is created from it. An integration branch deleted when the
    /// ticket ended, or gone for another reason, is built again first.
    async fn ensure_stacked_base(&mut self, target: &Target) -> Result<()> {
        let Some(base) = self
            .ticket
            .base
            .clone()
            .filter(|_| self.ticket.is_stacked())
        else {
            return Ok(());
        };
        if !self.ticket.on_integration() {
            self.svc.workspace.fetch_ref(target, &base).await?;
            return Ok(());
        }
        if self.ticket.integration.is_some() {
            match self.svc.workspace.fetch_ref(target, &base).await {
                Ok(_) => return Ok(()),
                // Building it again is safe: the branch is the daemon's
                // alone, always force-pushed from scratch.
                Err(e) => self.log(&format!("cannot fetch {base}, building it again: {e:#}")),
            }
        }
        Box::pin(self.restore_integration()).await
    }

    /// A worktree on the adopted pull request's head. The files it changes
    /// already belong to the change: the agent is not asked whether to keep
    /// its author's work.
    async fn adopt_worktree(
        &mut self,
        target: &Target,
        branch: &str,
    ) -> Result<std::path::PathBuf> {
        let adopted = self
            .ticket
            .pr()
            .context("adopted ticket has no pull request")?;
        let worktree = self
            .svc
            .workspace
            .adopt(target, branch, adopted.number)
            .await?;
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
        let tests = self.tested_repo().is_some();
        let name = match (resumed, tests) {
            (true, _) => "continue",
            (false, true) => "test",
            (false, false) => "implement",
        };
        vars.push((
            "reason".into(),
            self.ticket.summary.clone().unwrap_or_default(),
        ));
        vars.push(("plan".into(), self.plan_section().await?));
        vars.push(("handover".into(), self.handover_section().await?));
        let prompt = self.svc.prompts.render(name, &as_refs(&vars));
        let prompt = self.with_guidance(prompt)?;
        self.assess_default_effort()?;
        let agent = self.phase_agent(Phase::Implement)?;
        let report = self.turn(&agent, &prompt, Session::Ticket).await?;
        if let Some(next) = Box::pin(self.after_implement_turn(&report)).await? {
            return Ok(next);
        }
        // `accept` returns the escalated state when a struggling level was
        // challenged to exhaustion; otherwise the checks run next.
        let next = self.accept(report).await?.unwrap_or(State::Checking);
        self.commit_leftovers("Complete the agent's changes")
            .await?;
        self.require_commits().await?;
        Ok(next)
    }

    /// Go back to plan, or escalate a struggling level, after an implement
    /// turn (#31); `None` to accept the report and run the checks.
    async fn after_implement_turn(&mut self, report: &Report) -> Result<Option<State>> {
        match self.handover_to_plan(report).await? {
            Replan::Yes => Ok(Some(State::Planning)),
            // A second handover after the re-plan means this level is out of
            // its depth: redo the implementation at a stronger one.
            Replan::Exhausted => Box::pin(self.escalate("a second handover to plan")).await,
            Replan::No => Ok(None),
        }
    }

    /// Stop the ticket when its branch has nothing on top of the base. A
    /// ticket on an integration branch goes on: merging its parents may be
    /// all the issue asks for, and its pull request then opens on the
    /// project's base (`PrTarget::Base`).
    pub(super) async fn require_commits(&self) -> Result<()> {
        if self.own_commits().await? > 0 {
            return Ok(());
        }
        if self.ticket.on_integration() {
            self.log("nothing of its own on top of its parents: it only integrates them");
            return Ok(());
        }
        Err(blocked("the agent finished without committing any change"))
    }

    /// The commits on the branch that its base does not have.
    async fn own_commits(&self) -> Result<u64> {
        let worktree = self.worktree()?;
        self.svc.workspace.ahead(&worktree, &self.base_ref()?).await
    }

    /// Refuse to push the branch of a ticket that only integrated its
    /// parents once none is left (they merged, or left its dependencies):
    /// it is then the project's base, and GitHub closes a pull request whose
    /// head has no commit ahead of its base. The ticket blocks instead, with
    /// its pull request and branch as they were, for a person to close the
    /// issue or give it work of its own; it never ends by itself.
    async fn nothing_left_to_integrate(&self) -> Result<()> {
        let t = &self.ticket;
        let Some(pr) = t.pr().filter(|_| t.pr_on_base()) else {
            return Ok(());
        };
        if t.is_stacked() || self.own_commits().await? > 0 {
            return Ok(());
        }
        Err(blocked(format!(
            "nothing is left to integrate: every pull request this issue depended on merged \
             or left its dependencies, and the branch has no commit of its own. Pushing it \
             would leave PR #{} with no commits, which GitHub closes. Close the issue to end \
             the ticket, or guide it to a change of its own",
            pr.number
        )))
    }

    /// Before the pull request is first opened: a ticket on an integration
    /// branch with no commit of its own opens it on the project's base, for
    /// good, since GitHub refuses one with no commits against the
    /// integration branch.
    async fn choose_pr_target(&mut self) -> Result<()> {
        if !self.ticket.has_pr() && self.ticket.on_integration() && self.own_commits().await? == 0 {
            self.ticket.open_pr_on_base();
        }
        Ok(())
    }

    /// The classic lifecycle's next state after a shared step ended.
    pub(super) const fn next_state(&self, end: StepEnd) -> State {
        match end {
            StepEnd::ChecksPassed => self.after_checks(),
            StepEnd::ReviewPassed => State::Publishing,
            StepEnd::Changed | StepEnd::NeedsFix => State::Checking,
            StepEnd::Published(_) | StepEnd::NoFeedback => State::AwaitingReview,
        }
    }

    /// On the ticket's first implement turn with no effort set yet, record
    /// the project's default as the ticket's effort and announce it. A
    /// person's level, or one the daemon raised, is left alone.
    fn assess_default_effort(&mut self) -> Result<()> {
        if self.ticket.effort.is_some() {
            return Ok(());
        }
        let level = self.ticket.effort_level(self.project);
        let effort = crate::ticket::Effort {
            level,
            source: crate::ticket::EffortSource::Default,
            ..crate::ticket::Effort::default()
        };
        self.event(
            "EFFORT_ASSESSED",
            &super::effort_assessed("implement", &effort, false),
        )?;
        self.ticket.effort = Some(Box::new(effort));
        self.save()
    }

    /// The state after the checks pass.
    const fn after_checks(&self) -> State {
        let review = self.project.review.self_review.is_on();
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
        let end = Box::pin(self.check_commit()).await?;
        if end == StepEnd::ChecksPassed {
            self.ticket.recheck = Owed::NotNeeded;
        }
        Ok(end)
    }

    async fn check_commit(&mut self) -> Result<StepEnd> {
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
            return Box::pin(self.fix_checks(&failure)).await;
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
            if let Some(failure) = checks::run_one(self.site(), check, worktree, cancel).await? {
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
            // Checks that all run elsewhere hold no slot, and the agent needs
            // one: the scheduler goes on with the ticket on a slot.
            self.log("the agent fixes it once it has a worker slot");
            return Ok(StepEnd::NeedsFix);
        }
        Box::pin(self.fix_checks(&failure)).await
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
        let cancel = self.cancel.clone();
        let again = checks::run(self.site(), &checks[at..], &worktree, cancel).await?;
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
            // Redo the implementation at a stronger level first; the second
            // opinion stays as the last resort at the ceiling (#31). Escalation
            // resumes the fix loop (State::Checking) with the stronger agent.
            if Box::pin(self.escalate("the fix rounds ran out"))
                .await?
                .is_some()
            {
                return Ok(StepEnd::NeedsFix);
            }
            return Box::pin(self.second_opinion(failure)).await;
        }
        let what = format!("the output of `{}`", failure.name);
        Box::pin(self.screen_or_block(GuardInput::Checks, &what, &failure.output)).await?;
        let handover = self.handover_section().await?;
        let vars = [
            ("check", failure.command.as_str()),
            ("output", failure.output.as_str()),
            ("handover", handover.as_str()),
        ];
        let prompt = self.svc.prompts.render("fix_checks", &vars);
        let agent = self.phase_agent(Phase::Implement)?;
        let report = self.turn(&agent, &prompt, Session::Ticket).await?;
        self.forget_check_failure();
        self.accept(report).await?;
        self.commit_leftovers("Fix the project checks").await?;
        Ok(StepEnd::Changed)
    }

    /// An independent reviewer session looks at the change before it is
    /// published. An adaptive project (#30) first weighs the actual diff: it
    /// may skip a trivial change, or raise the review to a stronger profile.
    pub(super) async fn self_review(&mut self) -> Result<StepEnd> {
        match Box::pin(self.assess_review()).await? {
            None => self.skip_review(),
            Some(level) => Box::pin(self.run_review(level)).await,
        }
    }

    /// A trivial change counts as reviewed, with no review turn.
    fn skip_review(&mut self) -> Result<StepEnd> {
        self.ticket.self_reviewed = true;
        self.save()?;
        self.event(
            "SELF_REVIEW",
            &serde_json::json!({ "status": "Skipped", "summary": "trivial change" }),
        )?;
        self.log("skipped the review of a trivial change");
        Ok(StepEnd::ReviewPassed)
    }

    /// Run the review turn at `level`, then address what it found.
    async fn run_review(&mut self, level: Level) -> Result<StepEnd> {
        let reviewer = self.phase_agent(Phase::Review)?;
        let mut vars = self.issue_vars();
        vars.push(("level".into(), review_framing(level).to_owned()));
        let prompt = self.svc.prompts.render("self_review", &as_refs(&vars));
        let review = self.turn(&reviewer, &prompt, Session::Separate).await?;
        self.event("SELF_REVIEW", &serde_json::json!({ "status": format!("{:?}", review.status), "summary": review.summary }))?;
        if review.status == Status::Done {
            self.ticket.self_reviewed = true;
            return Ok(StepEnd::ReviewPassed);
        }
        self.ticket.recheck = Owed::Due;
        self.save()?;
        let prompt = self
            .svc
            .prompts
            .render("address_self_review", &[("findings", &review.summary)]);
        let agent = self.phase_agent(Phase::Implement)?;
        let report = self.turn(&agent, &prompt, Session::Ticket).await?;
        self.accept(report).await?;
        self.commit_leftovers("Address the review findings").await?;
        // Only now: a restart before this reviews the change again, as the
        // findings are not kept.
        self.ticket.self_reviewed = true;
        Ok(StepEnd::Changed)
    }

    /// Weigh the change and decide the review: `None` skips it as trivial,
    /// `Some(level)` reviews at `level`. A non-adaptive project reviews at the
    /// ticket's level; an adaptive one runs the rules and, in the middle band,
    /// a triage turn, raising the effort and recording why.
    async fn assess_review(&mut self) -> Result<Option<Level>> {
        if self.project.review.self_review != SelfReview::Adaptive {
            let level = self.ticket.effort_level(self.project);
            self.record_review(level, Vec::new(), false);
            self.save()?;
            return Ok(Some(level));
        }
        let diff = self.diff_facts().await?;
        let report = self.report_facts()?;
        let effort = self.ticket.effort.as_deref().cloned().unwrap_or_default();
        let assessment = risk::assess(&diff, &report, &effort, &self.project.effort);
        let forced = risk::forces_max(&diff.files, &self.project.effort).is_some();
        if !forced
            && risk::band(assessment.score) == risk::Band::Low
            && assessment.floor == Level::Lite
        {
            self.record_review(Level::Lite, vec!["trivial change".into()], true);
            self.save()?;
            return Ok(None);
        }
        let pick = Box::pin(self.review_target(forced, &assessment)).await?;
        Box::pin(self.apply_review(&assessment, pick))
            .await
            .map(Some)
    }

    /// Raise the effort to the reviewed level, record it and announce it.
    async fn apply_review(
        &mut self,
        assessment: &RiskAssessment,
        pick: ReviewPick,
    ) -> Result<Level> {
        let mut reasons = assessment.reasons.clone();
        reasons.extend(pick.reasons);
        let (level, ceiling) = risk::review_level(
            assessment.floor,
            pick.target,
            pick.forced,
            self.project.effort.max,
        );
        self.ticket
            .raise_effort(level, pick.source, reasons.clone());
        let actual = self.ticket.effort_level(self.project);
        self.record_review(actual, reasons, false);
        self.save()?;
        let effort = self.ticket.effort.clone().unwrap_or_default();
        self.event(
            "EFFORT_ASSESSED",
            &effort_assessed("review", &effort, ceiling),
        )?;
        self.log(&format!("reviewing at {actual} effort"));
        Ok(actual)
    }

    /// The level the review aims for, with its source and the reasons triage
    /// added: `max` for a forced or clearly risky change, the rules' floor for
    /// a quiet one, and a triage turn's verdict in between.
    async fn review_target(
        &mut self,
        forced: bool,
        assessment: &RiskAssessment,
    ) -> Result<ReviewPick> {
        if forced {
            return Ok(ReviewPick::new(
                Level::Max,
                EffortSource::Rules,
                Vec::new(),
                true,
            ));
        }
        match risk::band(assessment.score) {
            risk::Band::High => Ok(ReviewPick::new(
                self.project.effort.max,
                EffortSource::Rules,
                vec!["a clearly risky change".into()],
                false,
            )),
            risk::Band::Low => Ok(ReviewPick::new(
                assessment.floor,
                EffortSource::Rules,
                Vec::new(),
                false,
            )),
            risk::Band::Middle => {
                let (level, reasons) = self.review_triage(assessment).await?;
                Ok(ReviewPick::new(level, EffortSource::Triage, reasons, false))
            }
        }
    }

    /// Ask a triage turn how much review a middle-band change needs, falling
    /// back to the default effort when it cannot judge, so it never blocks.
    async fn review_triage(&mut self, assessment: &RiskAssessment) -> Result<(Level, Vec<String>)> {
        let Some(agent) = self.project.effort.triage.clone() else {
            return Ok((
                self.project.effort.default,
                vec!["no triage agent: the default effort".into()],
            ));
        };
        let vars = self.review_triage_vars(assessment).await?;
        let prompt = self.svc.prompts.text("triage_review", &as_refs(&vars));
        match self.review_triage_turn(&agent, &prompt).await {
            Ok(report) => {
                let level = report.level.unwrap_or(self.project.effort.default);
                let mut reasons = report.reasons.clone();
                if reasons.is_empty() && !report.summary.trim().is_empty() {
                    reasons.push(report.summary.trim().to_owned());
                }
                Ok((level, reasons))
            }
            Err(e) if e.is::<Cancelled>() => Err(e),
            Err(e) => {
                self.log(&format!(
                    "review triage failed ({e:#}); using the default effort"
                ));
                Ok((
                    self.project.effort.default,
                    vec![format!("review triage failed: {e:#}")],
                ))
            }
        }
    }

    /// Placeholders for the review-triage prompt: the diff stat, the rules'
    /// reasons, the agent's decisions and the ticket's current level.
    async fn review_triage_vars(
        &self,
        assessment: &RiskAssessment,
    ) -> Result<Vec<(String, String)>> {
        let (_, stat) = self
            .svc
            .workspace
            .summary(&self.worktree()?, &self.base_ref()?)
            .await?;
        let level = self.ticket.effort_level(self.project);
        let mut vars = self.issue_vars();
        vars.push(("stat".into(), stat));
        vars.push(("reasons".into(), bullets(&assessment.reasons)));
        vars.push(("decisions".into(), bullets(&self.ticket.assumptions)));
        vars.push(("level".into(), level.to_string()));
        vars.push(("levels".into(), LEVELS.to_owned()));
        Ok(vars)
    }

    /// The change's diff, measured for the rules.
    async fn diff_facts(&self) -> Result<risk::DiffFacts> {
        let rows = self
            .svc
            .workspace
            .numstat(&self.worktree()?, &self.base_ref()?)
            .await?;
        let (mut lines, mut added) = (0u32, 0u32);
        let mut files = Vec::with_capacity(rows.len());
        for (path, a, d) in rows {
            added = added.saturating_add(a);
            lines = lines.saturating_add(a).saturating_add(d);
            files.push(path);
        }
        let deleted_only = added == 0 && lines > 0;
        Ok(risk::DiffFacts {
            lines,
            files,
            deleted_only,
        })
    }

    /// What the agent said about its work, for the rules.
    fn report_facts(&self) -> Result<risk::ReportFacts> {
        let challenges = self
            .svc
            .store
            .events(self.ticket.id, 0)?
            .iter()
            .filter(|e| e.kind == "REPORT_CHALLENGED")
            .count();
        Ok(risk::ReportFacts {
            decisions: self.ticket.assumptions.len(),
            fix_rounds: self.ticket.fix_rounds,
            challenges: u32::try_from(challenges).unwrap_or(u32::MAX),
        })
    }

    /// Record what the review decided, for the pull-request body.
    fn record_review(&mut self, level: Level, reasons: Vec<String>, skipped: bool) {
        let effort = self.ticket.effort.get_or_insert_with(|| {
            Box::new(Effort {
                level,
                source: EffortSource::Default,
                ..Effort::default()
            })
        });
        effort.review = Some(ReviewEffort {
            level,
            reasons,
            skipped,
        });
    }

    /// Push the branch and open (or find) the pull request. On a branch
    /// that has a pull request already, this ends a review round or a
    /// guidance turn: a rebased branch replaces the one on `origin`, and the
    /// feedback the round addressed is answered. `Changed` instead, without
    /// a push, when the agent changed the branch on the way.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn publish(&mut self) -> Result<StepEnd> {
        if self.ticket.fork_first() && self.step.is_none() {
            // Only a workflow with a Promote step takes the work upstream,
            // as for a ticket started before workflows existed.
            return Err(blocked(
                "this ticket works on the fork first, which only a workflow with a Promote \
                 step can do; the classic lifecycle cannot promote it",
            ));
        }
        if Box::pin(self.ready_to_push()).await? {
            return Ok(StepEnd::Changed);
        }
        // Merged or closed while the agent worked: `halt` ends the ticket.
        if ended_pull(self.svc, &self.ticket).await?.is_some() {
            return Err(Cancelled.into());
        }
        self.nothing_left_to_integrate().await?;
        self.require_adopt_mode()?;
        let target = self.target();
        let branch = self.ticket.branch.clone().context("ticket has no branch")?;
        self.ensure_remotes().await?;
        let remote_ref = self.remote_branch()?;
        if let Err(e) = self.push_branch(&target, &remote_ref).await {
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
        let is_babysit = self.ticket.impl_data().and_then(|d| d.adopt_mode)
            == Some(crate::ticket::AdoptMode::Babysit);
        let (pr, known) = if is_babysit && let Some(adopted) = self.ticket.pr() {
            let pr = self.svc.forge.pr(&adopted.repo, adopted.number).await?;
            (pr, true)
        } else {
            self.choose_pr_target().await?;
            let pr = self.own_pr(&branch).await?;
            let known = self.ticket.pr().is_some_and(|p| p.number == pr.number);
            self.ticket.set_pr(pr.number);
            (pr, known)
        };
        let own = self
            .ticket
            .pr()
            .context("the published ticket has no pull request")?;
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
            self.answer_review((&own, &pr)).await?;
        }
        self.ticket.checks_skipped_by = None;
        self.ticket.flaky_checks.clear();
        if !known {
            let note = if self.pr_in_fork() {
                format!(
                    "Amaru opened {} for this issue on the fork, to be promoted upstream once approved.",
                    pr.url
                )
            } else {
                format!("Amaru opened {} for this issue.", pr.url)
            };
            let item = self.ticket.forge_item();
            super::comment_on(self.svc, item.as_ref(), &note).await?;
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
        let Some(adopted) = self.ticket.pr().filter(|_| babysit) else {
            return Ok(None);
        };
        let pr_number = adopted.number;
        let pr = self.svc.forge.pr(&adopted.repo, pr_number).await?;
        if crate::actions::push_target(self.svc, self.project, &pr)
            .await?
            .is_some()
        {
            return Ok(None);
        }
        Ok(Some(blocked(format!(
            "Amaru can no longer push to {repo}, the branch of PR #{pr_number}. It continues \
             once it has write access there again and the ticket is unblocked; otherwise the \
             ticket can be cancelled and the pull request claimed with `--takeover`",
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
            .dependents(&self.ticket.repo, &self.ticket.kind, self.ticket.number)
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

    /// Put the branch in order for the push: history repaired, leftovers
    /// committed, work on it, and on the latest base. True when the agent
    /// changed the branch on the way, so it goes through the checks first.
    pub(super) async fn ready_to_push(&mut self) -> Result<bool> {
        Box::pin(self.repair_history()).await?;
        self.commit_leftovers("Complete the agent's changes")
            .await?;
        if !self.ticket.has_pr() {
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

    /// Find or open the ticket's pull request where [`Job::pr_target`] says.
    /// A pull request inside the fork targets the fork's base branch, so
    /// that branch is brought up to upstream's first: against a stale base
    /// the pull request would show upstream's newer commits as its own. One
    /// more GitHub call on each publish of a fork-first ticket.
    async fn own_pr(&self, branch: &str) -> Result<PullRequest> {
        let target = self.pr_target();
        if self.pr_in_fork() {
            let base = &self.project.base_branch;
            self.svc.forge.sync_fork(&target.upstream, base).await?;
        }
        self.ensure_pr(&target, branch).await
    }

    pub(super) async fn ensure_pr(&self, target: &Target, branch: &str) -> Result<PullRequest> {
        let existing = self.svc.forge.find_pr(target, branch).await?;
        let own = self.ticket.pr().map(|pr| pr.number);
        // One merged inside the fork took nothing upstream (`ended_pull`).
        let ended_own = existing.as_ref().is_some_and(|pr| {
            !pr.open
                && Some(pr.number) == own
                && !(pr.merged && self.ticket.fork_first_unpromoted())
        });
        match existing.filter(|pr| pr.open) {
            Some(pr) => Ok(pr),
            // It ended since the push: another one would propose the same work.
            None if ended_own => Err(Cancelled.into()),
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
        // stacked fork ticket targets the base branch and says so, as does a
        // ticket that only integrates its parents. Otherwise, also for a pull
        // request inside the fork, it targets its parent's branch, or its
        // integration branch, so that its diff shows only its own commits.
        let stacked_base =
            t.is_stacked() && !t.pr_on_base() && (self.project.fork.is_none() || self.pr_in_fork());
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
            body: self.pr_body(&log).await?,
        })
    }

    /// The issue title; a Jira ticket's starts with its key, as projects such
    /// as Apache Camel require, and tests name the item they test.
    pub(super) fn pr_title(&self) -> String {
        let t = &self.ticket;
        let subject = t.subject();
        if self.tested_repo().is_some() {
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
    /// Inside the fork, `#42` would name the fork's own issue: the link
    /// names the upstream repository. A fork issue's parent is another fork
    /// issue: `#42` inside the fork, `owner/fork#42` upstream.
    fn issue_link(&self, number: u64) -> String {
        if let Kind::Fork(fork) = &self.ticket.kind {
            return if self.pr_in_fork() {
                format!("#{number}")
            } else {
                format!("{fork}#{number}")
            };
        }
        match (&self.project.jira, &self.project.tickets_from) {
            (Some(jira), _) => format!("[{}]({})", jira.key(number), jira.browse_url(number)),
            (None, Some(from)) => format!("{from}#{number}"),
            (None, None) if self.pr_in_fork() => format!("{}#{number}", self.project.repo),
            (None, None) => format!("#{number}"),
        }
    }

    /// How the pull request's body opens: the word and the issue it is for.
    /// A pull request inside the fork only refers to the upstream issue:
    /// merging it inside the fork must close nothing.
    fn pr_link(&self) -> String {
        let t = &self.ticket;
        let subject = t.subject();
        if self.pr_in_fork() {
            return format!("Refs {}", subject.display(&t.repo));
        }
        // A takeover of a pull request supersedes it; one that came from an
        // issue closes the issue as usual, and names the pull request too.
        let word = if t.number_is_pr() {
            "Supersedes"
        } else {
            subject.closing_word(t.complete, self.tested_repo().is_some())
        };
        format!("{word} {}", subject.markdown(self.project.jira.as_ref()))
    }

    async fn pr_body(&self, log: &str) -> Result<String> {
        let t = &self.ticket;
        let link = self.pr_link();
        let supersedes = t
            .impl_data()
            .and_then(|d| d.supersedes)
            .filter(|_| !t.number_is_pr())
            .map(|n| format!("\n\nSupersedes #{n}."))
            .unwrap_or_default();
        let stacked = self.stacked_note();
        let summary = t.summary.clone().unwrap_or_default();
        let decisions = decisions(&t.assumptions);
        Ok(format!(
            "{link}{supersedes}{stacked}\n\n## Summary\n{summary}{decisions}{}\n\n## Commits\n{log}\n## Verification\n{}\n\n_Opened by Amaru Light._",
            self.effort_section().await?,
            self.verification(),
        ))
    }

    /// The effort the ticket ran at and whether it was planned, for the pull
    /// request. Shown only when a project opted into the effort or plan phase,
    /// so a project that did not keeps today's pull request body.
    async fn effort_section(&self) -> Result<String> {
        let opted_in = self.project.plan != crate::settings::Adaptive::Off
            || self.project.effort != crate::settings::EffortSettings::default();
        if !opted_in {
            return Ok(String::new());
        }
        let planned = !self.read_plan().await?.trim().is_empty();
        let Some(effort) = self.ticket.effort.as_deref() else {
            return Ok(String::new());
        };
        let source = match effort.source {
            crate::ticket::EffortSource::Default => "default",
            crate::ticket::EffortSource::User => "you",
            crate::ticket::EffortSource::Triage => "triage",
            crate::ticket::EffortSource::Rules => "a rule",
            crate::ticket::EffortSource::Escalated => "escalation",
        };
        let reason = effort
            .reasons
            .first()
            .map(|r| format!(": {}", r.trim()))
            .unwrap_or_default();
        let level = self.ticket.effort_level(self.project);
        Ok(format!(
            "\n\n## Effort\n- Effort: {level} ({source}){reason}\n- Planned: {}{}",
            if planned { "yes" } else { "no" },
            reviewed_line(effort.review.as_ref()),
        ))
    }

    /// What the pull request says about the parents it builds on, if any.
    fn stacked_note(&self) -> String {
        let links: Vec<String> = self
            .ticket
            .stacked_on
            .iter()
            .map(|&n| self.issue_link(n))
            .collect();
        match links.as_slice() {
            [] => String::new(),
            [one] => format!("\n\nThis builds on the work for {one}, which is not merged yet."),
            [rest @ .., last] if self.ticket.pr_on_base() => format!(
                "\n\nThis pull request merges the pull requests for {} and {last}, which are \
                 not merged yet, so that they can be tried together. It is not meant to be merged.",
                rest.join(", ")
            ),
            [rest @ .., last] => {
                let fork = if self.project.fork.is_some() && !self.pr_in_fork() {
                    format!(
                        " A pull request from a fork cannot target their integration branch, so \
                         this one targets `{}` and its diff also shows their changes.",
                        self.project.base_branch
                    )
                } else {
                    String::new()
                };
                format!(
                    "\n\nThis builds on the work for {} and {last}, which are not merged yet.{fork}",
                    rest.join(", ")
                )
            }
        }
    }

    /// What the pull request says about the checks.
    pub(super) fn verification(&self) -> String {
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

/// What the review assessment picked: the level it aims for, who chose it, the
/// reasons it added, and whether a risk path forced the maximum.
struct ReviewPick {
    target: Level,
    source: EffortSource,
    reasons: Vec<String>,
    forced: bool,
}

impl ReviewPick {
    const fn new(target: Level, source: EffortSource, reasons: Vec<String>, forced: bool) -> Self {
        Self {
            target,
            source,
            reasons,
            forced,
        }
    }
}

/// The pull-request line that says how the change was reviewed (#30): the
/// level and the reasons, or that a trivial change skipped the review. Empty
/// when the review has not run.
fn reviewed_line(review: Option<&ReviewEffort>) -> String {
    let Some(review) = review else {
        return String::new();
    };
    if review.skipped {
        return "\n- Reviewed: skipped (trivial change)".to_owned();
    }
    let reasons = if review.reasons.is_empty() {
        String::new()
    } else {
        format!(": {}", review.reasons.join("; "))
    };
    format!("\n- Reviewed at {}{reasons}", review.level)
}

/// How the self-review prompt is framed for the chosen level: a light pass at
/// `lite`, a thorough one at `max`, today's review at `balanced`.
const fn review_framing(level: Level) -> &'static str {
    match level {
        Level::Lite => {
            "Keep this to a single pass: look only for obvious bugs and plainly unmet requirements."
        }
        Level::Balanced => "",
        Level::Max => {
            "Be thorough: check the tests, the edge cases and the error paths, not only the happy path."
        }
    }
}

/// Markdown bullets for a list of lines, or `(none)` when it is empty.
fn bullets(items: &[String]) -> String {
    if items.is_empty() {
        return "(none)".to_owned();
    }
    items
        .iter()
        .map(|i| format!("- {}", i.trim()))
        .collect::<Vec<_>>()
        .join("\n")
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
/// pull requests that address it the way its kind is referenced (see
/// `pr_addresses`).
///
/// `kind` is the kind of the dependencies (`Kind::siblings`): a fork issue
/// depends on other fork issues, whose pull requests are inside the fork.
pub async fn waiting_for(
    svc: &super::Services,
    project: &crate::settings::ProjectSettings,
    kind: &Kind,
    blocked_by: &[u64],
) -> Result<Option<String>> {
    for &dependency in blocked_by {
        let parent = svc.store.open_ticket(&project.repo, kind, dependency)?;
        if parent
            .as_ref()
            .is_some_and(|p| p.branch.is_some() && p.has_pr())
        {
            continue;
        }
        let dep_issue = kind.issue_ref(project, dependency);
        let in_repo = dep_issue.pr_repo(&project.repo);
        let external = svc.forge.prs_for_issue(in_repo, &dep_issue).await?;
        if external.iter().any(|pr| pr.open) {
            continue;
        }
        let dep_name = kind.issue_name(project, dependency);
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
