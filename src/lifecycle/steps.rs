//! The steps from a laimed issue to an open pull request.

use super::{
    Blocked, Brief, Cancelled, Job, Phase, StepEnd, WORKING_LABEL, blocked, description,
    ended_pull, escalate::Struggle, plan::LEVELS, risk, try_label, turn::Session, turn::as_refs,
};
use crate::ticket::KindIn;
use crate::workflow::{
    builtin,
    model::{Graph, SystemAction},
    plan::RunStatus,
    records::{Run, item_of},
};
use crate::{
    checks::{self, Progress},
    contract::Status,
    forge::{NewPullRequest, PullRequest, RefKind, Target, notice},
    lifecycle::risk::RiskAssessment,
    settings::{CheckSettings, GuardInput, Level, SelfReview, span_text},
    ticket::{
        Effort, EffortSource, Goal, IssueRef, Kind, Origin, Owed, PrRef, PrTarget, ReviewEffort,
        State, Subject, slug,
    },
    worktree::Refresh,
};
use anyhow::{Context, Result};
use std::path::Path;

impl Job<'_> {
    /// Read the issue, pick the branch and its base, and announce the work.
    pub(super) async fn prepare(&mut self) -> Result<State> {
        if self.ticket.origin == Origin::Adopted {
            return self.prepare_adopted().await;
        }
        if self.ticket.kind == Kind::Build {
            return self.prepare_build().await;
        }
        match self.ticket.goal() {
            Goal::Review => self.prepare_review().await,
            Goal::Backport => self.prepare_backport().await,
            Goal::Implement | Goal::Analyze => self.prepare_issue().await,
        }
    }

    /// A failed build depends on nothing, and there is nobody to tell yet: its
    /// workflow decides whether an issue reports it.
    async fn prepare_build(&mut self) -> Result<State> {
        self.ticket.branch = Some(self.branch_name().await?);
        self.ticket.base = Some(self.project.base_branch.clone());
        self.start_mapped(&self.ticket.facets())?;
        Ok(State::Preparing)
    }

    async fn prepare_issue(&mut self) -> Result<State> {
        let issue = self.svc.issue_of(&self.ticket).await?;
        if !issue.open {
            return Ok(State::Cancelled);
        }
        let analyzes = self.choose_goal(&issue.labels)?;
        // An analysis changes no code, so a pull request does not stand in
        // its way; any other claim, manual or autonomous, adopts it.
        if !analyzes && let Some(state) = self.try_adopt_existing(self.ticket.number).await? {
            return Ok(state);
        }
        self.ticket.title = issue.title;
        self.ticket.body = issue.body;
        self.ticket.key = issue.key;
        self.ticket.branch = Some(self.branch_name().await?);
        self.ticket.reason = self.dependencies_without_pr(&issue.blocked_by).await?;
        if let Some(state) = self.waits() {
            return Ok(state);
        }
        // Before the issue hears of the work: parents that conflict leave
        // the ticket waiting, with nothing posted.
        self.ticket.reason = self.choose_base(&issue.blocked_by).await?;
        if let Some(state) = self.waits() {
            return Ok(state);
        }
        // Not before: the mapping may change while the ticket waits.
        if analyzes {
            self.ticket.set_analyze();
        }
        self.start_mapped(&issue.labels)?;
        try_label(self.svc, &mut self.ticket, WORKING_LABEL).await;
        self.announce_issue().await?;
        Ok(State::Preparing)
    }

    /// Why the ticket waits for its dependencies, issues of its own kind's
    /// siblings (`Kind::siblings`): none when each has a pull request.
    async fn dependencies_without_pr(&self, blocked_by: &[u64]) -> Result<Option<String>> {
        let siblings = self.ticket.kind.siblings(self.project);
        waiting_for(self.svc, self.project, &siblings, blocked_by).await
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
            format!("{}.", notice::ANALYZING)
        } else {
            format!("{} on branch `{branch}`.", notice::WORKING)
        };
        super::comment_on(self.svc, &self.ticket, &note).await
    }

    /// The open pull requests for the issue, found the way its kind is
    /// referenced. A failed lookup fails the turn: implementing from scratch
    /// could open a second pull request.
    async fn prs_for_issue(&self, number: u64) -> Result<Vec<PullRequest>> {
        // What the ticket works on, as its kind names it. A Jira ticket that
        // somehow has no key yet falls back to the project, which derives the
        // key from the number. (An adopted pull-request ticket never reaches
        // `prepare_issue`.) A fork issue's pull requests are in the fork.
        let issue = self
            .ticket
            .issue()
            .unwrap_or_else(|| self.project.issue_ref(number));
        let in_repo = issue.pr_repo(&self.ticket.repo);
        let mut prs = self.svc.forge.prs_for_issue(in_repo, &issue).await?;
        // Not the one a retried ticket opened itself.
        let own = self.ticket.pr().map(|p| p.number);
        prs.retain(|pr| pr.open && Some(pr.number) != own);
        Ok(prs)
    }

    /// The open pull request that addresses the issue, with the mode a person
    /// chose for it, if any. A fork issue's ticket refuses one.
    async fn existing_pr(
        &mut self,
        number: u64,
    ) -> Result<Option<(PullRequest, Option<crate::ticket::AdoptMode>)>> {
        let found = match self.chosen_pr().await? {
            Some((pr, mode)) => Some((pr, Some(mode))),
            None => {
                let first = self.prs_for_issue(number).await?.into_iter().next();
                first.map(|pr| (pr, self.mode_for_any()))
            }
        };
        if let Some((pr, _)) = &found {
            self.refuse_fork_adoption(pr)?;
        }
        Ok(found)
    }

    /// A fork issue's ticket always works on the fork first: adopting `pr`
    /// would turn it into upstream work it cannot promote.
    fn refuse_fork_adoption(&self, pr: &PullRequest) -> Result<()> {
        let Kind::Fork(fork) = &self.ticket.kind else {
            return Ok(());
        };
        Err(blocked(format!(
            "{fork}#{n} already addresses this fork issue, and a fork issue's ticket cannot adopt a pull request: close it and unblock the ticket, or claim the issue's upstream pull request instead",
            n = pr.number,
        )))
    }

    /// Adopt an open pull request that already addresses the issue, the way
    /// a person chose. The daemon never picks the mode itself: without one,
    /// or when babysitting needs a push access the daemon lacks, the ticket
    /// stops and asks.
    async fn try_adopt_existing(&mut self, number: u64) -> Result<Option<State>> {
        let Some((pr, mode)) = self.existing_pr(number).await? else {
            return Ok(None);
        };
        let reference = self.ticket.reference();
        let Some(mode) = mode else {
            return Err(self.ask_for_mode(
                &pr,
                // Says what happens, not what to do: see `block_comment`.
                format!(
                    "PR #{n} addresses this issue, and Amaru waits for the choice of babysit or \
                     takeover: on the web page, or with `amaru claim {reference} --babysit` / \
                     `--takeover`. \
                     Babysit pushes to its branch; takeover continues it in a new pull request",
                    n = pr.number,
                ),
            ));
        };
        let push_to = match mode {
            crate::ticket::AdoptMode::Takeover => {
                self.ticket.complete = self.completes(number, &pr).await?;
                None
            }
            crate::ticket::AdoptMode::Babysit => self.babysit_target(&pr).await?,
        };
        self.adopt_existing_pr(pr, mode, push_to).await.map(Some)
    }

    /// Whether the work of `pr`, taken over, claims to complete the issue, until
    /// an agent turn reports otherwise: it addresses the issue the way its kind
    /// is referenced (a closing keyword, a Jira key in the title, `Tests for`).
    /// One that a person chose may not any more: its author can edit it.
    async fn completes(&self, number: u64, pr: &PullRequest) -> Result<bool> {
        if self.mode_for_any().is_some() {
            return Ok(true); // Found by just that.
        }
        let prs = self.prs_for_issue(number).await?;
        Ok(prs.iter().any(|p| p.number == pr.number))
    }

    /// The pull request a person chose a mode for, and that mode, while it is
    /// open. Another one may address the issue by now, and come first.
    async fn chosen_pr(&self) -> Result<Option<(PullRequest, crate::ticket::AdoptMode)>> {
        let chosen = self
            .ticket
            .impl_data()
            .and_then(|d| Some((d.mode_for?, d.adopt_mode?)));
        let Some((number, mode)) = chosen else {
            return Ok(None);
        };
        match self.svc.forge.pr(&self.ticket.repo, number).await {
            Ok(pr) => Ok(pr.open.then_some((pr, mode))),
            // Gone is as good as closed.
            Err(e) if crate::forge::is_not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The mode for whichever pull request addresses the issue: one that a
    /// person gave with the claim, not one chosen for a certain pull request.
    fn mode_for_any(&self) -> Option<crate::ticket::AdoptMode> {
        let d = self.ticket.impl_data()?;
        d.adopt_mode.filter(|_| d.mode_for.is_none())
    }

    /// Where babysitting `pr` pushes, or a stop that asks a person again
    /// when the daemon cannot push to its branch.
    async fn babysit_target(&mut self, pr: &PullRequest) -> Result<Option<String>> {
        if let Some(push_to) = crate::actions::push_target(self.svc, self.project, pr).await? {
            return Ok(push_to);
        }
        // Says what happens, not what to do: see `block_comment`.
        let reason = format!(
            "cannot babysit PR #{n}: the daemon cannot push to {repo}. Takeover, with \
             `amaru claim {reference} --takeover`, needs no access to it. Babysit works once \
             the daemon has write access there and babysit is chosen again",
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
                d.mode_for = None;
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
        let before = Box::new(self.ticket.clone());
        self.adopted(&pr, mode, push_to)?;
        // In the transaction that takes it: a claim of its review checks the
        // same in its own.
        let store = &self.svc.store;
        let saved = store.save_with(&mut self.ticket, None, |t| {
            let owners = store.pull_owners(&t.repo, pr.number, t.id)?;
            match owners.into_iter().find(|o| o.goal() == Goal::Review) {
                Some(other) => Err(blocked(format!(
                    // Says what happens, not what to do: see `block_comment`.
                    "ticket {} reviews PR #{}: this ticket can go on, once unblocked, after \
                     that review is over or cancelled",
                    other.id, pr.number
                ))),
                None => Ok(()),
            }
        });
        if let Err(e) = saved {
            self.ticket = *before;
            return Err(e);
        }
        self.start_adopt_workflow()?;
        Ok(State::Preparing)
    }

    /// Make the ticket one that works on `pr`.
    fn adopted(
        &mut self,
        pr: &PullRequest,
        mode: crate::ticket::AdoptMode,
        push_to: Option<String>,
    ) -> Result<()> {
        self.ticket.origin = Origin::Adopted;
        let d = self.ticket.impl_data_mut_or_err()?;
        d.adopt_mode = Some(mode);
        d.mode_for = None;
        d.awaiting_mode = None;
        // The adopted pull request is upstream: a fork-first ticket would look
        // for it inside the fork (`Ticket::pr_repo`).
        d.fork_first = false;
        self.ticket.work_on_pull(pr.number);
        let branch = format!("{}adopt-{}", self.project.branch_prefix, pr.number);
        self.ticket.branch = Some(branch);
        self.ticket.unstack();
        self.ticket.base = Some(self.project.base_branch.clone());
        super::pr_base::take_base(self.svc, self.project, &mut self.ticket, pr)?;
        match mode {
            crate::ticket::AdoptMode::Babysit => {
                self.ticket.head_ref = Some(pr.head_ref.clone()).filter(|r| !r.is_empty());
                self.ticket.push_to = push_to;
            }
            crate::ticket::AdoptMode::Takeover => {
                self.ticket.impl_data_mut_or_err()?.supersedes = Some(pr.number);
            }
        }
        Ok(())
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
        super::pr_base::take_base(self.svc, self.project, &mut self.ticket, &pr)?;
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
        if self.ticket.origin != Origin::Adopted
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
        // Says what happens, not what to do: see `block_comment`.
        Err(blocked(format!(
            "{reference} was adopted before Amaru asked how to adopt a pull request, so it has \
             no mode. Claiming it again sets one: on the ticket's web page, or with \
             `amaru claim {reference} --babysit` or `amaru claim {reference} --takeover`."
        )))
    }

    /// Whether the ticket took over a review whose findings it has to fix
    /// first (`Store::hand_over`).
    fn has_findings(&self) -> Result<bool> {
        if self.ticket.adopted_review().is_none() {
            return Ok(false);
        }
        let follow_ups = self.svc.store.follow_ups(self.ticket.id)?;
        Ok(follow_ups
            .iter()
            .any(|f| f.status == crate::db::FollowUpStatus::Fix))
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
        if self.has_findings()? {
            // It starts by fixing what the review it took over found: the
            // checks and a takeover's pull request come after.
            let fix = |graph: &Graph| {
                let mut nodes = graph.nodes.iter();
                let node = nodes.find(|n| n.kind.action() == Some(SystemAction::AddressReview));
                node.map(|n| n.id.clone())
            };
            self.start_run_at(builtin::ADOPT_ID, &fix)?;
            return Ok(());
        }
        if let Some(workflow) = store.workflow(builtin::ADOPT_ID)?
            && let Some(version) = workflow.published
        {
            crate::lifecycle::start_run(self.svc, self.ticket.id, &workflow.id, version)?;
        }
        Ok(())
    }

    /// Whether to analyze the issue instead of implementing it: it was claimed
    /// for that, or its workflow does nothing else. The label that asks for an
    /// analysis counts again on a ticket that ran before, as long as the project
    /// assigns it to such a workflow.
    fn choose_goal(&mut self, labels: &[String]) -> Result<bool> {
        let assigned = self.mapped(labels)?.map(|(_, graph)| graph);
        let label = self.project.intake.analyze_label.as_deref();
        let asked = label.is_some_and(|a| labels.iter().any(|l| l.eq_ignore_ascii_case(a)));
        if asked && assigned.as_ref().is_some_and(Graph::only_analyzes) {
            self.ticket.set_analyze();
        }
        let graph = match self.last_run()? {
            Some(run) => Some(super::run_graph(self.svc, &run)?),
            None => assigned,
        };
        Ok(self.ticket.goal() == Goal::Analyze || graph.is_some_and(|g| g.only_analyzes()))
    }

    fn last_run(&self) -> Result<Option<Run>> {
        let query = crate::db::RunQuery {
            ticket: Some(self.ticket.id),
            limit: 1,
            ..crate::db::RunQuery::default()
        };
        Ok(self.svc.store.runs(&query)?.0.pop())
    }

    /// The workflow the project assigns to these labels, if one fits the ticket.
    fn mapped(&self, labels: &[String]) -> Result<Option<(String, Graph)>> {
        let store = &self.svc.store;
        let item = item_of(&self.ticket);
        store.workflow_for(self.project, (item, labels), self.ticket.goal())
    }

    /// Start the workflow the project assigns to the issue's labels, once, or the
    /// Default one. A ticket claimed for analysis takes only one that does
    /// nothing else, or the built-in Analysis. A ticket that was done and is
    /// opened again starts its workflow anew. One whose issue was labelled for
    /// analysis after its run ended does not go on with a workflow that changes
    /// code.
    pub(super) fn start_mapped(&self, labels: &[String]) -> Result<()> {
        if let Some(last) = self.last_run()? {
            if last.status == RunStatus::Succeeded {
                self.start_run(&last.workflow_id)?;
                return Ok(());
            }
            let goes_on = last.status.is_active()
                || self.ticket.goal().writes_code()
                || super::run_graph(self.svc, &last)?.only_analyzes();
            if goes_on {
                return Ok(());
            }
        }
        self.start_new(labels)
    }

    /// Start the workflow the project assigns to these labels, or the built-in one
    /// for what the ticket is there to do.
    pub(super) fn start_new(&self, labels: &[String]) -> Result<()> {
        let mapped = self.mapped(labels)?;
        if self.ticket.fork_first() && self.ticket.goal() == Goal::Implement {
            return self.start_fork_first(mapped);
        }
        let built_in = match self.ticket.goal() {
            _ if self.ticket.kind == Kind::Build => builtin::FIX_BUILD_ID,
            Goal::Implement => builtin::DEFAULT_ID,
            Goal::Analyze => builtin::ANALYSIS_ID,
            Goal::Review => builtin::REVIEW_ID,
            Goal::Backport => builtin::BACKPORT_ID,
        };
        self.start_run(mapped.as_ref().map_or(built_in, |(id, _)| id))?;
        Ok(())
    }

    /// A fork-first ticket runs a workflow that can promote it: the one its
    /// labels map to when that has a Promote step, else the built-in
    /// Contributor workflow. Never the built-in Default, which cannot.
    fn start_fork_first(&self, mapped: Option<(String, Graph)>) -> Result<()> {
        if self.ticket.fork().is_none() {
            return Err(blocked(
                "this ticket works on the fork first, but it was claimed without a fork",
            ));
        }
        let Some((id, graph)) = mapped else {
            return self
                .start_run(crate::workflow::builtin::CONTRIBUTOR_ID)
                .map(drop);
        };
        if !graph.promotes() {
            let name = self.svc.store.workflow(&id)?.map_or(id, |w| w.name);
            return Err(blocked(format!(
                "workflow {name} has no Promote step, and this ticket works on the fork first"
            )));
        }
        self.start_run(&id).map(drop)
    }

    /// The branch the ticket works on, named after its issue. A ticket whose own
    /// pull request is still open goes on on that one's, whatever the issue is
    /// called by now.
    async fn branch_name(&self) -> Result<String> {
        if let (Some(pr), Some(own)) = (self.ticket.pr(), &self.ticket.branch)
            && self.svc.forge.pr(&pr.repo, pr.number).await?.open
        {
            return Ok(own.clone());
        }
        Ok(format!(
            "{}{}-{}",
            self.project.branch_prefix,
            self.ticket.label(),
            slug(&self.ticket.title)
        ))
    }

    /// Start from the base branch, or stack on the tickets this one depends
    /// on: on the one parent's branch, or on an integration branch built from
    /// several (see `stack`). The reason to wait when the parents conflict.
    async fn choose_base(&mut self, blocked_by: &[u64]) -> Result<Option<String>> {
        self.ticket.base = Some(self.project.base_branch.clone());
        self.ticket.unstack();
        let siblings = self.ticket.kind.siblings(self.project);
        let parents =
            super::stack::stackable_parents(self.svc, self.project, &siblings, blocked_by)?;
        if parents.is_empty() {
            return Ok(None);
        }
        Box::pin(self.stack_on(parents, blocked_by)).await
    }

    pub(super) async fn create_worktree(&mut self) -> Result<State> {
        if self.ticket.goal() == Goal::Review {
            Box::pin(self.read_pull_head()).await?;
            return Ok(State::Analyzing);
        }
        let target = self.target();
        self.sync_clone(&target).await?;
        let branch = self.ticket.branch.clone().context("ticket has no branch")?;
        self.fetch_foreign_base().await?;
        self.ensure_stacked_base(&target).await?;
        if self.ticket.is_discussion() {
            self.restart_discussion_branch(&target, &branch).await?;
        }
        let path = if self.ticket.origin == Origin::Adopted {
            self.adopt_worktree(&target, &branch).await?
        } else {
            self.svc
                .workspace
                .create(&target, &branch, &self.base_ref()?)
                .await?
        };
        self.ticket.worktree = Some(path);
        Box::pin(self.settle_on_base()).await?;
        self.remember_parent_tip().await?;
        Ok(if self.ticket.goal() == Goal::Analyze {
            State::Analyzing
        } else {
            // Every ticket runs on a workflow; its first step (the plan step on
            // the Default workflow, #29) sets the state it really starts in.
            State::Implementing
        })
    }

    /// Bring the project's clone up to date with the upstream, after making
    /// sure of the fork when the ticket pushes to one.
    async fn sync_clone(&self, target: &Target) -> Result<()> {
        if self.pushes() {
            self.ensure_fork().await?;
        }
        self.log(&format!("syncing {}", target.upstream));
        let mirror = self.svc.workspace.sync(target).await?;
        self.require_target_branch(&mirror).await
    }

    /// A discussion publishes nothing from its branch: made again, as after
    /// Resolve and a new message, it reads the base as it is now.
    async fn restart_discussion_branch(&self, target: &Target, branch: &str) -> Result<()> {
        let base = self.base_ref()?;
        let workspace = &self.svc.workspace;
        if let Some(tip) = workspace.restart_branch(target, branch, &base).await? {
            self.log(&format!(
                "{branch} starts again from {base}; its own commits were at {tip}"
            ));
        }
        Ok(())
    }

    /// Before a discussion's turn, bring its worktree to the base as it is
    /// now: a discussion publishes nothing from its branch, and a message sent
    /// weeks after the last one is answered from the code of today. Only the
    /// discussion's own branch moves. A worktree with changes to tracked files,
    /// or a new file the base has too, stays as it is. One `git fetch`, no
    /// forge call.
    pub(super) async fn refresh_discussion(&self, worktree: &Path) -> Result<()> {
        let target = self.target();
        self.sync_clone(&target).await?;
        let base = self.base_ref()?;
        let branch = self
            .ticket
            .branch
            .as_deref()
            .context("ticket has no branch")?;
        match self.svc.workspace.move_to_base(worktree, branch, &base).await? {
            Refresh::Moved => {}
            Refresh::Dropped(tip) => self.log(&format!(
                "reads {base} as it is now; its own commits were at {tip}"
            )),
            Refresh::Dirty => self.log(&format!(
                "keeps the code it has: its worktree has uncommitted changes, or a new file {base} has too, so it does not move to {base}"
            )),
            Refresh::Refused(why) => self.log(&format!(
                "keeps the code it has: git refused to move it to {base}: {why}"
            )),
        }
        Ok(())
    }

    /// A stacked branch starts from its parent's, or its integration
    /// branch's, `origin/<branch>`, so fetch that tracking ref before the
    /// worktree is created from it. An integration branch deleted when the
    /// ticket ended, or gone for another reason, is built again first. The base
    /// of an adopted pull request is fetched by `fetch_foreign_base`.
    async fn ensure_stacked_base(&mut self, target: &Target) -> Result<()> {
        let Some(base) = self
            .ticket
            .base
            .clone()
            .filter(|_| self.ticket.is_stacked() && self.ticket.origin != Origin::Adopted)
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

    /// The implement, continue or test prompt, with the plan and, after an
    /// escalation, the note the stronger agent reads (#31); the workflow's
    /// step-to-step notes ride in `brief.notes`.
    async fn implement_prompt(&mut self, brief: &Brief, resumed: bool) -> Result<String> {
        let mut vars = self.issue_vars();
        let name = match (resumed, self.tested_repo().is_some()) {
            (true, _) => "continue",
            (false, true) => "test",
            (false, false) => "implement",
        };
        vars.push((
            "reason".into(),
            self.ticket.summary.clone().unwrap_or_default(),
        ));
        vars.push(("plan".into(), self.plan_section().await?));
        let prompt = self.svc.prompts.render(name, &as_refs(&vars));
        // Appended, not a placeholder, so that an installation's own template
        // still carries the escalation's note (#31).
        let prompt = prompt + &self.escalation_handover().await? + &brief.notes;
        self.with_guidance(prompt)
    }

    /// Have the agent work on the issue, in its session when it already began.
    /// `true` when a struggling level was escalated (#31): the caller redoes the
    /// implementation step with the stronger agent in a fresh session.
    pub(super) async fn implement(&mut self, brief: &Brief) -> Result<bool> {
        let resumed =
            !brief.first && self.ticket.session_id.is_some() && self.ticket.summary.is_some();
        Box::pin(self.prepare_agent_input()).await?;
        let prompt = self.implement_prompt(brief, resumed).await?;
        self.assess_default_effort()?;
        let agent = self.phase_agent(Phase::Implement)?;
        let report = self.turn(&agent, &prompt, Session::Ticket).await?;
        // `accept` escalates a struggling level challenged to exhaustion; the
        // step then redoes the implementation with the stronger agent.
        let escalated = self.accept(report).await?.is_some();
        if !escalated {
            // An escalated turn did not finish the work: the stronger agent's
            // describes the change.
            self.describe_change(self.ticket.summary.clone())?;
        }
        self.commit_leftovers("Complete the agent's changes")
            .await?;
        if escalated {
            return Ok(true);
        }
        self.require_commits().await?;
        Ok(false)
    }

    /// Take `summary`, a turn's report, as the summary of the whole change,
    /// which the pull request's description shows. Only after a turn that
    /// describes the change: a turn that fixed a check or a finding of the
    /// self-review says what it fixed, which the commit list shows.
    pub(super) fn describe_change(&mut self, summary: Option<String>) -> Result<()> {
        // Only an implementation keeps it; another goal's pull request shows
        // its latest summary.
        if let Some(data) = self.ticket.impl_data_mut() {
            data.described = summary;
        }
        self.save()
    }

    /// The commit the ticket's worktree is on.
    pub(super) async fn head(&self) -> Result<String> {
        self.svc.workspace.head(&self.worktree()?).await
    }

    /// Take `summary` as the summary of the change when the turn moved the
    /// branch from `before`; true when it did. A turn that changed nothing
    /// (it answered a question, or skipped what it was asked) leaves the
    /// description of the change as it was. The caller passes the summary
    /// of the turn that did the work: a repair turn after it overwrites
    /// `Ticket::summary`.
    pub(super) async fn describe_if_moved(
        &mut self,
        before: &str,
        summary: Option<String>,
    ) -> Result<bool> {
        if self.head().await? == before {
            return Ok(false);
        }
        self.describe_change(summary)?;
        Ok(true)
    }

    /// Stop the ticket when its branch has nothing on top of the base, with
    /// what the agent said about it. A ticket on an integration branch goes
    /// on: merging its parents may be all the issue asks for, and its pull
    /// request then opens on the project's base (`PrTarget::Base`).
    pub(super) async fn require_commits(&self) -> Result<()> {
        if self.has_commits().await? {
            return Ok(());
        }
        if self.ticket.on_integration() {
            self.log("nothing of its own on top of its parents: it only integrates them");
            return Ok(());
        }
        Err(self.nothing_to_propose("the agent finished without committing any change"))
    }

    pub(super) async fn has_commits(&self) -> Result<bool> {
        Ok(self.own_commits().await? > 0)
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
        let Some(pr) = t.pr().filter(|_| t.pr_on_base()).map(|p| p.number) else {
            return Ok(());
        };
        if t.is_stacked() || self.own_commits().await? > 0 {
            return Ok(());
        }
        Err(blocked(format!(
            "nothing is left to integrate: every pull request this issue depended on merged \
             or left its dependencies, and the branch has no commit of its own. Pushing it \
             would leave PR #{pr} with no commits, which GitHub closes. Close the issue to end \
             the ticket, or guide it to a change of its own"
        )))
    }

    /// Before a pull request is opened, the first one or one after a person
    /// closed the last: a ticket on an integration branch with no commit of
    /// its own opens it on the project's base, for as long as it is open,
    /// since GitHub refuses one with no commits against the integration
    /// branch. Any other opens it on the branch it sits on, whatever an
    /// earlier pull request was opened on.
    async fn choose_pr_target(&mut self) -> Result<()> {
        if self.ticket.has_pr() {
            return Ok(());
        }
        let on_base = self.ticket.on_integration() && self.own_commits().await? == 0;
        let target = if on_base {
            PrTarget::Base
        } else {
            PrTarget::Stack
        };
        self.ticket.set_pr_target(target);
        Ok(())
    }

    fn nothing_to_propose(&self, why: &str) -> anyhow::Error {
        let summary = self.ticket.summary.as_deref().unwrap_or_default();
        // One line: the notice on the issue quotes the reason.
        let summary = summary.split_whitespace().collect::<Vec<_>>().join(" ");
        if summary.is_empty() {
            return blocked(why);
        }
        blocked(format!("{why}. The agent said: {summary}"))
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
    /// restarted in the middle, or a review round that ends without a commit,
    /// does not run again the checks that passed on the same commit. A restart
    /// also sends a failure the agent was fixing back to it.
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
        // Kept, so that a review round without a new commit does not run them
        // again.
        self.ticket.checks = Some(progress);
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
    /// A check that times out twice stops the ticket, with no fix round.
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
            // The ones before it had passed, and it passed now with the rest.
            for check in &self.project.checks {
                progress.pass(check);
            }
            self.ticket.checks = Some(progress);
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
    /// not broken, and the pull request says so. One that timed out first is
    /// only slow, as with a cold build cache. The failure that stands, if any.
    async fn rerun(&mut self, failure: checks::Failure) -> Result<Option<checks::Failure>> {
        let (name, slow) = (failure.name.clone(), failure.timed_out());
        let again = self.run_from(failure).await?;
        if again.is_some() {
            return Ok(again);
        }
        self.ticket.checks_skipped_by = None;
        if slow {
            self.log(&format!("`{name}` passed the second time"));
            return Ok(None);
        }
        self.log(&format!("`{name}` passed the second time: flaky"));
        self.event("CHECK_FLAKY", &serde_json::json!({ "check": name }))?;
        if !self.ticket.flaky_checks.contains(&name) {
            self.ticket.flaky_checks.push(name);
        }
        Ok(None)
    }

    /// Run the checks again from the one that failed; the failure that stands,
    /// if any. Checks that run remotely are not run twice, unless they timed
    /// out. A check that times out twice stops the ticket.
    async fn run_from(&self, mut failure: checks::Failure) -> Result<Option<checks::Failure>> {
        let checks = &self.project.checks;
        let worktree = self.worktree()?;
        loop {
            let Some(at) = checks.iter().position(|c| failure.is_of(c)) else {
                return Ok(Some(failure));
            };
            if checks[at].remote && !failure.timed_out() {
                return Ok(Some(failure));
            }
            self.log(&format!("running `{}` again", failure.name));
            let again =
                checks::run(self.site(), &checks[at..], &worktree, self.cancel.clone()).await?;
            let Some(next) = again.as_ref().filter(|f| f.timed_out()) else {
                return Ok(again);
            };
            if failure.timed_out() && next.is_of(&checks[at]) {
                return Err(out_of_time(&checks[at]));
            }
            // Its first timeout, after another failure: it gets its second run.
            self.event("CHECK_FAILED", &serde_json::to_value(next)?)?;
            failure = next.clone();
        }
    }

    /// Resume the session to fix a failing check, whose fix round is
    /// counted already.
    async fn fix_checks(&mut self, failure: &checks::Failure) -> Result<StepEnd> {
        // Screened first: the escalation's handover note and the second
        // opinion's prompt carry this output too.
        let what = format!("the output of `{}`", failure.name);
        Box::pin(self.screen_or_block(GuardInput::Checks, &what, &failure.output)).await?;
        if self.out_of_fix_rounds() {
            // Redo the implementation at a stronger level first; the second
            // opinion stays as the last resort at the ceiling (#31). Escalation
            // resumes the fix loop (State::Checking) with the stronger agent.
            if Box::pin(self.escalate(Struggle {
                failure: Some(failure),
                ..Struggle::new("the fix rounds ran out")
            }))
            .await?
            .is_some()
            {
                return Ok(StepEnd::NeedsFix);
            }
            return Box::pin(self.second_opinion(failure)).await;
        }
        let prompt = self.fix_prompt(failure).await?;
        let agent = self.phase_agent(Phase::Implement)?;
        let report = self.turn(&agent, &prompt, Session::Ticket).await?;
        // Accepted before the failure is forgotten: an escalation there hands
        // the failing check over to the stronger agent.
        let accepted = self.accept(report).await;
        self.forget_check_failure();
        let escalated = accepted?.is_some();
        self.commit_leftovers("Fix the project checks").await?;
        Ok(if escalated {
            StepEnd::NeedsFix
        } else {
            StepEnd::Changed
        })
    }

    /// The prompt that asks to fix `failure`. A fresh session, as after an
    /// escalation, also gets the issue and the branch so far, and the handover.
    async fn fix_prompt(&mut self, failure: &checks::Failure) -> Result<String> {
        let vars = [
            ("check", failure.command.as_str()),
            ("output", failure.output.as_str()),
        ];
        let prompt = self.svc.prompts.render("fix_checks", &vars);
        self.fresh_prompt(prompt).await
    }

    /// An independent reviewer session looks at the change before it is
    /// published. An adaptive project (#30) first weighs the actual diff: it
    /// may skip a trivial change, or raise the review to a stronger profile.
    pub(super) async fn self_review(&mut self) -> Result<StepEnd> {
        // The review reads the diff with the base.
        Box::pin(self.leave_merged_parents()).await?;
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
        self.know_the_source().await?;
        let mut vars = self.issue_vars();
        vars.push(("level".into(), review_framing(level).to_owned()));
        vars.push(("compared_with".into(), self.compared_with()));
        vars.push(("checks".into(), self.checks_passed().await?));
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
        let prompt = self.fresh_prompt(prompt).await?;
        let agent = self.phase_agent(Phase::Implement)?;
        let report = self.turn(&agent, &prompt, Session::Ticket).await?;
        self.accept(report).await?;
        self.commit_leftovers("Address the review findings").await?;
        // Only now: a restart before this reviews the change again, as the
        // findings are not kept.
        self.ticket.self_reviewed = true;
        Ok(StepEnd::Changed)
    }

    /// What the review prompt says about the project's checks: that they all
    /// passed on the commit under review, when they did, so that the reviewer
    /// does not run them again (#812).
    async fn checks_passed(&self) -> Result<String> {
        let Some(progress) = self.ticket.checks.as_deref() else {
            return Ok(String::new());
        };
        let head = self.svc.workspace.head(&self.worktree()?).await?;
        Ok(checks_passed_note(progress, &self.project.checks, &head))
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
            // Skipped, but still recorded and announced with the rules' own
            // reasons, so the decision is as traceable as a review that ran.
            let mut reasons = assessment.reasons.clone();
            reasons.push("trivial change: the review is skipped".into());
            self.record_review(assessment.floor, reasons.clone(), true);
            self.save()?;
            self.announce_review(assessment.floor, &reasons, true, false)?;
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
            .raise_effort(level, pick.source, pick.forced, reasons.clone());
        let actual = self.ticket.effort_level(self.project);
        self.record_review(actual, reasons.clone(), false);
        self.save()?;
        self.announce_review(actual, &reasons, false, ceiling)?;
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

    /// Ask a triage turn how much review a middle-band change needs. The
    /// agent's own "could not judge" (a `Blocked`) falls back to the default
    /// effort with a fixed public reason, never the raw error, which can carry
    /// local diagnostics. An infrastructure failure propagates instead, as the
    /// plan triage does, so the scheduler retries rather than bank a guess.
    async fn review_triage(&mut self, assessment: &RiskAssessment) -> Result<(Level, Vec<String>)> {
        let default = self.project.effort.default;
        let Some(agent) = self.project.effort.triage.clone() else {
            return Ok((default, vec!["no triage agent: the default effort".into()]));
        };
        let vars = self.review_triage_vars(assessment).await?;
        self.screen_triage_inputs(&vars).await?;
        let prompt = self.svc.prompts.text("triage_review", &as_refs(&vars));
        match self.review_triage_turn(&agent, &prompt).await {
            Ok(report) => {
                let level = report.level.unwrap_or(default);
                let mut reasons = report.reasons.clone();
                if reasons.is_empty() && !report.summary.trim().is_empty() {
                    reasons.push(report.summary.trim().to_owned());
                }
                Ok((level, reasons))
            }
            Err(e) => match e.downcast::<Blocked>() {
                Ok(_) => {
                    self.log("review triage could not judge the change; using the default effort");
                    Ok((
                        default,
                        vec!["review triage could not judge the change".into()],
                    ))
                }
                Err(other) => Err(other),
            },
        }
    }

    /// Screen the untrusted parts of the review-triage prompt before the agent
    /// reads them: the diff stat, the rule reasons and the agent's decisions
    /// carry file names and text from the change, which an adopted branch may
    /// have taken from other people's commits (AGENTS.md).
    async fn screen_triage_inputs(&mut self, vars: &[(String, String)]) -> Result<()> {
        let untrusted: String = vars
            .iter()
            .filter(|(k, _)| matches!(k.as_str(), "stat" | "reasons" | "decisions"))
            .map(|(_, v)| v.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        self.screen_or_block(GuardInput::Review, "the change under review", &untrusted)
            .await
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

    /// Announce the review decision as an `EFFORT_ASSESSED` event for the
    /// review phase. It carries the review's own level and reasons — not the
    /// planning reasons the ticket's effort may still hold — and fires for a
    /// skipped review too, so every adaptive decision leaves a trace.
    fn announce_review(
        &mut self,
        level: Level,
        reasons: &[String],
        skipped: bool,
        ceiling: bool,
    ) -> Result<()> {
        let source = self
            .ticket
            .effort
            .as_ref()
            .map_or(EffortSource::Rules, |e| e.source);
        self.event(
            "EFFORT_ASSESSED",
            &serde_json::json!({
                "phase": "review",
                "level": level,
                "source": source,
                "reasons": reasons,
                "skipped": skipped,
                "ceiling_applied": ceiling,
            }),
        )
    }

    /// Push the branch and open (or find) the pull request. On a branch
    /// that has a pull request already, this ends a review round or a
    /// guidance turn: a rebased branch replaces the one on `origin`, and the
    /// feedback the round addressed is answered. `Changed` instead, without
    /// a push, when the agent changed the branch on the way.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn publish(&mut self) -> Result<StepEnd> {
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
        let (pr, known) = if self.babysits()
            && let Some(adopted) = self.ticket.pr()
        {
            let pr = self.svc.forge.pr(&adopted.repo, adopted.number).await?;
            (pr, true)
        } else {
            self.choose_pr_target().await?;
            let pr = self.own_pr(&branch).await?;
            let known = self.ticket.pr().is_some_and(|p| p.number == pr.number);
            if !known && self.ticket.fork_first_unpromoted() {
                // The one before was merged inside the fork (`ensure_pr`): a
                // review round on it has nothing to answer on the new one.
                self.ticket.leave_pull();
            }
            self.ticket.work_on_pull(pr.number);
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
            let described = self.update_description((&own, &pr)).await?;
            self.answer_review((&own, &pr), described).await?;
        } else if self.ticket.review.is_some() {
            // A takeover that started with the findings of the review it ended:
            // they are answered on the pull request they were posted on.
            self.answer_review((&own, &pr), false).await?;
        }
        self.ticket.checks_skipped_by = None;
        self.ticket.flaky_checks.clear();
        if !known {
            let why = match self.ticket.backport_to() {
                Some(onto) => format!("to backport this to `{onto}`"),
                None if self.pr_in_fork() => {
                    "for this issue on the fork, to be promoted upstream once approved".into()
                }
                None => "for this issue".into(),
            };
            let note = format!("Amaru opened {} {why}.", pr.url);
            super::comment_on(self.svc, &self.ticket, &note).await?;
        }
        self.wake_dependents();
        Ok(StepEnd::Published(pr.number))
    }

    /// After a failed push, the reason to stop when babysitting a pull
    /// request the daemon can no longer push to: retrying would fail the
    /// same way, and only a person can give the access back or choose a
    /// takeover. None for any other failure.
    async fn lost_push_access(&self) -> Result<Option<anyhow::Error>> {
        let Some(adopted) = self.ticket.pr().filter(|_| self.babysits()) else {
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
        // Says what happens, not what to do: see `block_comment`.
        Ok(Some(blocked(format!(
            "Amaru can no longer push to {repo}, the branch of PR #{pr_number}. This ticket can \
             go on, once unblocked, when Amaru has write access there again. The other way is a \
             takeover, which needs no such access: it starts when this ticket is cancelled and \
             the pull request is claimed with `--takeover`",
            repo = pr.head_repo,
        ))))
    }

    /// Whether the ticket looks after a pull request someone else opened,
    /// whose description is its author's.
    pub(super) fn babysits(&self) -> bool {
        self.ticket.impl_data().and_then(|d| d.adopt_mode)
            == Some(crate::ticket::AdoptMode::Babysit)
    }

    /// The description of the ticket's pull request as it reads now, for
    /// `description_note`; `None` before the pull request is open, for a
    /// babysat one (its note does not depend on it), and when the forge
    /// cannot say: that is logged, and the agent hears what it hears on a
    /// pull request with Amaru's markers, which is what Amaru opens. One call.
    pub(super) async fn pr_body_now(&self) -> Result<Option<String>> {
        let Some(own) = self.ticket.pr().filter(|_| !self.babysits()) else {
            return Ok(None);
        };
        match self.svc.forge.pr(&own.repo, own.number).await {
            Ok(pr) => Ok(Some(pr.body)),
            Err(e) => {
                self.log(&format!(
                    "cannot read the pull request's description: {e:#}"
                ));
                Ok(None)
            }
        }
    }

    /// What the agent of a review round or of guidance is told about the pull
    /// request's description, `body` (`None` before the pull request is
    /// open, when Amaru writes it in full), so that a reply does not claim an
    /// edit that did not happen: `update_description` leaves the description
    /// of a babysat pull request, and one without Amaru's markers, as it is.
    pub(super) fn description_note(&self, body: Option<&str>) -> &'static str {
        if self.babysits() {
            KEPT_DESCRIPTION
        } else if body.is_some_and(|b| !description::has_block(b)) {
            UNMARKED_DESCRIPTION
        } else {
            DESCRIBED
        }
    }

    /// Bring Amaru's part of the pull request's description up to date with
    /// the branch that was just pushed: summary, decisions and commits. True
    /// when the description shows the change as it is now. One call, and
    /// none when nothing changed. The description of a pull request Amaru
    /// looks after for its author, or one a person took Amaru's markers out
    /// of, stays as it is. A failed edit is logged and recorded: the round is
    /// pushed and its replies are due, and the next round tries again.
    pub(super) async fn update_description(
        &self,
        (own, pr): (&PrRef, &PullRequest),
    ) -> Result<bool> {
        if self.babysits() {
            return Ok(false);
        }
        let (log, _) = self
            .svc
            .workspace
            .summary(&self.worktree()?, &self.base_ref()?)
            .await?;
        let plan = self.read_plan().await?;
        let text =
            self.svc
                .redact_outgoing(&self.ticket, "pull request", &self.pr_body(&log, &plan))?;
        let Some(body) = description::replace(&pr.body, &text) else {
            self.log("the pull request's description has no block of Amaru's; leaving it as it is");
            return Ok(false);
        };
        if description::same(&body, &pr.body) {
            return Ok(true);
        }
        Ok(self.edit_description(own, &body).await)
    }

    /// Write `body` over the description of the ticket's pull request `own`;
    /// true when the forge took it. A failure is logged and recorded, not
    /// returned.
    async fn edit_description(&self, own: &PrRef, body: &str) -> bool {
        let number = own.number;
        let Err(e) = self.svc.forge.edit_pr_body(&own.repo, number, body).await else {
            self.note_event(
                "PR_DESCRIPTION_UPDATED",
                &serde_json::json!({ "pr": number }),
            );
            return true;
        };
        let error = format!("{e:#}");
        self.log(&format!(
            "cannot update the pull request's description: {error}"
        ));
        self.note_event(
            "PR_DESCRIPTION_SKIPPED",
            &serde_json::json!({ "pr": number, "error": error }),
        );
        false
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
        // First: the rebase onto a new base would abort what the agent left.
        Box::pin(self.finish_unfinished()).await?;
        Box::pin(self.follow_pr_base()).await?;
        Box::pin(self.leave_merged_parents()).await?;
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
        if Box::pin(self.freshen()).await? {
            return Ok(true);
        }
        // The rebase drops commits the base already has. Without any left,
        // GitHub would refuse the pull request, at every retry. A ticket on
        // an integration branch may have none of its own: its pull request
        // opens on the project's base, which lacks its parents' commits
        // (`choose_pr_target`).
        if !self.ticket.has_pr() && !self.ticket.on_integration() && !self.has_commits().await? {
            return Err(self.nothing_to_propose(
                "nothing is left to propose: the base branch already has every change of the agent",
            ));
        }
        Ok(false)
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
            // Only a person can reset a diverged fork's branch: block at once
            // instead of retrying.
            if let Err(e) = self.svc.forge.sync_fork(&target.upstream, base).await {
                return Err(if e.is::<crate::forge::ForkDiverged>() {
                    blocked(format!("{e:#}"))
                } else {
                    e
                });
            }
        }
        self.ensure_pr(&target, branch).await
    }

    pub(super) async fn ensure_pr(&self, target: &Target, branch: &str) -> Result<PullRequest> {
        let existing = self.svc.forge.find_pr(target, branch).await?;
        let own = self.ticket.pr().map(|p| p.number);
        // A merge inside the fork takes nothing upstream: it does not end the
        // ticket (as in `ended_pull`), which opens another pull request there.
        let in_fork = self.ticket.fork_first_unpromoted();
        let ended_own = existing
            .as_ref()
            .is_some_and(|pr| !pr.open && Some(pr.number) == own && !(pr.merged && in_fork));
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
        // ticket that only integrates its parents. Otherwise it targets its
        // parent's branch, or its integration branch, so that its diff shows
        // only its own commits. One that takes over a pull request targets the
        // same branch as that one, which is upstream, and a backport the branch
        // it is for. A pull request inside the fork is within one repository,
        // where those branches are, so it targets them as without a fork.
        let stacked_base =
            t.is_stacked() && (self.project.fork.is_none() || self.pr_in_fork()) && !t.pr_on_base();
        let keeps_base = t.origin == Origin::Adopted || t.goal() == Goal::Backport || stacked_base;
        let base = if keeps_base { t.base.clone() } else { None };
        let worktree = self.worktree()?;
        let (log, _) = self
            .svc
            .workspace
            .summary(&worktree, &self.base_ref()?)
            .await?;
        let plan = self.read_plan().await?;
        let body =
            self.svc
                .redact_outgoing(&self.ticket, "pull request", &self.pr_body(&log, &plan))?;
        Ok(NewPullRequest {
            branch: branch.to_owned(),
            base: base.unwrap_or_else(|| self.project.base_branch.clone()),
            title: self.pr_title(),
            body: description::block(&body),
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
        subject.pr_title(&t.title)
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
        let provider = self.project.provider();
        let subject = Subject::Issue(provider.issue(number));
        match subject {
            Subject::Issue(IssueRef::GitHub(_)) if self.pr_in_fork() => {
                subject.display(&self.project.repo)
            }
            _ => subject.markdown(Some(&*provider)),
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
        format!(
            "{word} {}",
            subject.markdown(Some(&*self.project.provider()))
        )
    }

    fn pr_body(&self, log: &str, plan: &str) -> String {
        let t = &self.ticket;
        let link = self.pr_link();
        let supersedes = t
            .impl_data()
            .and_then(|d| d.supersedes)
            .filter(|_| !t.number_is_pr())
            .map(|n| format!("\n\nSupersedes #{n}."))
            .unwrap_or_default();
        let stacked = self.stacked_note();
        let described = t.impl_data().and_then(|d| d.described.as_ref());
        let summary = described.or(t.summary.as_ref());
        let summary = summary.cloned().unwrap_or_default();
        let decisions = decisions(&t.assumptions);
        format!(
            "{link}{supersedes}{stacked}\n\n## Summary\n{summary}{decisions}{}\n\n## Commits\n{log}\n## Verification\n{}\n\n_Opened by Amaru Light._",
            self.effort_section(plan),
            self.verification(),
        )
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
                let fork = if self.project.fork.is_some() {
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

    /// The effort the ticket ran at and whether it was planned, for the pull
    /// request. Shown only when a project opted into the effort or plan phase,
    /// so a project that did not keeps today's pull request body.
    fn effort_section(&self, plan: &str) -> String {
        let opted_in = self.project.plan != crate::settings::Adaptive::Off
            || self.project.effort != crate::settings::EffortSettings::default();
        if !opted_in {
            return String::new();
        }
        let planned = !plan.trim().is_empty();
        let Some(effort) = self.ticket.effort.as_deref() else {
            return String::new();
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
        format!(
            "\n\n## Effort\n- Effort: {level} ({source}){reason}\n- Planned: {}{}",
            if planned { "yes" } else { "no" },
            reviewed_line(effort.review.as_ref()),
        )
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

/// The stop for a check that timed out twice. Without its output, which nobody
/// screened: the reason can reach the agent's next prompt.
fn out_of_time(check: &CheckSettings) -> anyhow::Error {
    blocked(format!(
        "the check `{}` (`{}`) timed out twice: it did not finish within its limit of {}. Raise its timeout or make it faster, then unblock the ticket",
        check.name,
        check.run,
        span_text(check.timeout.0)
    ))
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

/// The paragraph of the self-review prompt that says the project's `checks`
/// all passed on `head`; empty when there are none, when they ran on another
/// commit, or when one of them did not pass there.
pub(super) fn checks_passed_note(
    progress: &Progress,
    checks: &[CheckSettings],
    head: &str,
) -> String {
    let passed = progress.commit == head
        && progress.failure.is_none()
        && !checks.is_empty()
        && checks.iter().all(|c| progress.has_passed(c));
    if !passed {
        return String::new();
    }
    let names = checks
        .iter()
        .map(|c| match c.run.trim() {
            // A command of several lines does not fit between backticks.
            run if run.is_empty() || run.contains('\n') => format!("- {}", c.name),
            run => format!("- {} (`{run}`)", c.name),
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "\n\nThe project's checks passed on the commit under review, `{head}`:\n\n{names}\n\nDo not run them again: their result stands. Running one test, or a few, to confirm a finding is fine."
    )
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

/// For the agent of a turn after which Amaru updates the pull request's
/// description, and takes its summary when it changed the branch.
const DESCRIBED: &str = "\nAmaru updates the pull request's description after the push with its decisions and commit list. When this turn changes the branch, your summary replaces the summary there, so write it for the whole change on the branch as it is now, not only for this turn, and correct whatever the description says that is no longer true; what this turn changed goes in your replies. Do not edit the description yourself.\n";

/// For the agent of a pull request whose description has no block of
/// Amaru's: a person took the markers out, or Amaru opened it before it wrote
/// them.
const UNMARKED_DESCRIPTION: &str = "\nAmaru does not change the pull request's description, which has no part of Amaru's, and posts your summary as a comment. Never say in a reply that the description was changed.\n";

/// For the agent of a pull request that Amaru looks after for its author.
const KEPT_DESCRIPTION: &str = "\nThe pull request's description belongs to its author: Amaru does not change it, and posts your summary as a comment. Never say in a reply that the description was changed.\n";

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

/// Whether `dependency` of an issue is a pull request, which the issue then
/// waits for to be merged. Jira numbers issues only.
pub async fn is_pull(
    svc: &super::Services,
    project: &crate::settings::ProjectSettings,
    kind: &Kind,
    dependency: u64,
) -> Result<bool> {
    // A Jira key names no pull request, and a fork issue's dependency is a
    // fork issue, never an upstream pull request.
    if matches!(kind, Kind::Jira | Kind::Fork(_)) {
        return Ok(false);
    }
    match svc.source.resolve(&project.repo, dependency).await {
        Ok(found) => Ok(found.kind == RefKind::PullRequest),
        // GitHub's own links can name an issue of another repository.
        Err(e) if crate::forge::is_not_found(&e) => Ok(false),
        Err(e) => Err(e),
    }
}

/// What an issue that depends on `blocked_by` waits for, if anything: a
/// dependency whose ticket has no pull request yet to stack on, a pull request
/// to be merged that it cannot stack on, or an issue to be closed whose pull
/// request merged into another branch than the project's base. When the store
/// has no unfinished ticket for an issue, the forge is queried for open pull
/// requests that address it the way its kind is referenced (see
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
        let reason = Box::pin(waiting_for_one(svc, project, kind, dependency)).await?;
        if reason.is_some() {
            return Ok(reason);
        }
    }
    Ok(None)
}

/// The pull request of `parent`, the ticket of `dependency`, that has to be
/// merged before work on what depends on it starts, as its branch cannot be
/// stacked on. None while `parent` still opens its own.
fn pull_to_merge(kind: &Kind, dependency: u64, parent: &crate::ticket::Ticket) -> Option<String> {
    // Named by its own item, and not as the pull request it takes over. Only
    // numbers of the same tracker compare.
    let own = parent.kind == *kind && parent.number == dependency;
    let opens = own && super::stack::is_taking_over(parent);
    let pull = parent.pr().filter(|_| !opens)?;
    Some(format!("{}#{}", pull.repo, pull.number))
}

/// Where the work on an issue that is still open went.
enum Landed {
    /// Into the project's base: nothing to wait for.
    OnBase,
    /// Into another branch, and the reason to wait that follows.
    Elsewhere(String),
}

/// Where the pull request of `dependency`'s finished ticket merged, if it did:
/// nothing closes a Jira issue, one of another repository, or one that the pull
/// request only refers to. One forge call when there is such a ticket.
async fn landed(
    svc: &super::Services,
    project: &crate::settings::ProjectSettings,
    kind: &Kind,
    dependency: u64,
) -> Result<Option<Landed>> {
    let done = svc.store.done_with_pr(&project.repo, kind, dependency)?;
    let Some((ticket, own)) = done.and_then(|t| Some((t.id, t.pr()?))) else {
        return Ok(None);
    };
    let pr = svc.forge.pr(&own.repo, own.number).await?;
    if !pr.merged {
        return Ok(None);
    }
    if pr.base_ref == project.base_branch {
        return Ok(Some(Landed::OnBase));
    }
    let name = kind.issue_name(project, dependency);
    Ok(Some(Landed::Elsewhere(format!(
        "waiting for [{name}](#/tickets/{ticket}), which this issue depends on, to be closed: \
         its pull request {}#{} merged into {}, not into {}",
        own.repo, own.number, pr.base_ref, project.base_branch
    ))))
}

fn until_merged(pull: &str) -> String {
    format!("waiting for the pull request {pull}, which this issue depends on, to be merged")
}

fn until_pull(name: &str) -> String {
    format!("waiting for {name}, which this issue depends on, to have a pull request")
}

/// Whether a pull request that is no ticket's addresses `dependency`, an
/// issue of `kind`: inside the fork for a fork issue.
async fn has_open_pr(
    svc: &super::Services,
    project: &crate::settings::ProjectSettings,
    kind: &Kind,
    dependency: u64,
) -> Result<bool> {
    let issue = kind.issue_ref(project, dependency);
    let in_repo = issue.pr_repo(&project.repo);
    let external = svc.forge.prs_for_issue(in_repo, &issue).await?;
    Ok(external.iter().any(|pr| pr.open))
}

async fn waiting_for_one(
    svc: &super::Services,
    project: &crate::settings::ProjectSettings,
    kind: &Kind,
    dependency: u64,
) -> Result<Option<String>> {
    match super::stack::parent_ticket(svc, project, kind, dependency)? {
        Some(parent) => waiting_for_ticket(svc, project, kind, dependency, &parent).await,
        None => waiting_for_item(svc, project, kind, dependency).await,
    }
}

/// What a ticket waits for that depends on `dependency`, an issue of `kind`
/// which has the unfinished ticket `parent`.
async fn waiting_for_ticket(
    svc: &super::Services,
    project: &crate::settings::ProjectSettings,
    kind: &Kind,
    dependency: u64,
    parent: &crate::ticket::Ticket,
) -> Result<Option<String>> {
    if super::stack::stack_branch(svc, project, parent)?.is_some() {
        return Ok(None);
    }
    let link = |name: &str| format!("[{name}](#/tickets/{})", parent.id);
    if let Some(pull) = pull_to_merge(kind, dependency, parent) {
        return Ok(Some(until_merged(&link(&pull))));
    }
    // One that is taken over is open, and is not the one to wait for.
    if !super::stack::is_taking_over(parent) && has_open_pr(svc, project, kind, dependency).await? {
        return Ok(None);
    }
    Ok(Some(until_pull(&link(
        &kind.issue_name(project, dependency),
    ))))
}

/// What a ticket waits for that depends on `dependency`, an issue of `kind`
/// which has no unfinished ticket.
async fn waiting_for_item(
    svc: &super::Services,
    project: &crate::settings::ProjectSettings,
    kind: &Kind,
    dependency: u64,
) -> Result<Option<String>> {
    let landed = landed(svc, project, kind, dependency).await?;
    if matches!(landed, Some(Landed::OnBase)) {
        return Ok(None);
    }
    let name = kind.issue_name(project, dependency);
    if is_pull(svc, project, kind, dependency).await? {
        return Ok(Some(until_merged(&name)));
    }
    if has_open_pr(svc, project, kind, dependency).await? {
        return Ok(None);
    }
    Ok(Some(match landed {
        Some(Landed::Elsewhere(reason)) => reason,
        _ => until_pull(&format!("{name} (not claimed yet)")),
    }))
}
