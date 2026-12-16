//! Keeping the ticket's branch publishable: linear, on top of the latest
//! base, and with no git operation left half done. The daemon does what it
//! can itself and gives the agent a turn for the rest; a person is the last
//! resort.

use super::{Job, blocked, turn::Session};
use anyhow::{Context, Result};
use serde_json::json;
use std::path::Path;

/// Turns the agent gets to rebase onto a base that moved, before the branch
/// is pushed as it is and the conflict is left to the pull request.
pub const MAX_REBASE_TURNS: u32 = 2;

impl Job<'_> {
    /// Rebase the branch onto its base when the base moved, before it is
    /// pushed. A clean rebase is pushed at once; conflicts go to the agent,
    /// and then through the checks again. True when the agent changed the
    /// branch, so it goes through the checks instead of being pushed.
    pub(super) async fn freshen(&mut self) -> Result<bool> {
        let worktree = self.worktree()?;
        // A stacked ticket whose parent merged retargets itself onto the base
        // first, so the rest runs on the non-stacked path with a fork point.
        self.retarget_if_parent_merged().await?;
        let fork = self.live_fork_point(&worktree).await?;
        let base = self.freshen_base().await?;
        // With a fork point there is always a `--onto` to run, even when the
        // base is already an ancestor, so skip the "nothing to do" shortcut.
        if fork.is_none() && self.svc.workspace.contains(&worktree, &base).await? {
            self.clear_given_up()?;
            return Ok(false);
        }
        self.remember_lease().await?;
        self.remember_babysit_commits().await?;
        if self
            .rebase_or_onto(&worktree, &base, fork.as_deref())
            .await?
        {
            self.after_clean_rebase(&base).await?;
            return Ok(false);
        }
        if self.ticket.rebase_turns >= MAX_REBASE_TURNS {
            self.log(&format!(
                "the branch still conflicts with {base}; pushing it as it is"
            ));
            // Remember the commit we gave up on so a stacked ticket is not
            // republished for the same conflict; the fork point stays set.
            self.record_given_up(&worktree, &base).await?;
            self.event("REBASE_GIVEN_UP", &json!({ "onto": base }))?;
            return Ok(false);
        }
        Box::pin(self.rebase_turn(&base, fork.as_deref())).await?;
        Ok(true)
    }

    /// A clean rebase: the fork point and any give-up marker are done with.
    async fn after_clean_rebase(&mut self, base: &str) -> Result<()> {
        self.clear_fork_point()?;
        self.clear_given_up()?;
        self.log(&format!("rebased the branch onto {base}"));
        self.event("BRANCH_REBASED", &json!({ "onto": base, "by": "amaru" }))
    }

    /// Drop a fork point the branch no longer descends from, and return the one
    /// still in force. A fork point is for one `--onto` rebase; once the branch
    /// has been rebased (by the agent) or replaced (by a push), reusing it would
    /// replay the base's own history.
    async fn live_fork_point(&mut self, worktree: &Path) -> Result<Option<String>> {
        let fork = self.ticket.fork_point.clone();
        if let Some(f) = &fork
            && !self.svc.workspace.contains(worktree, f).await?
        {
            self.clear_fork_point()?;
            return Ok(None);
        }
        Ok(fork)
    }

    /// Fetch the ref the branch should sit on and return it: a stacked ticket's
    /// parent branch from `origin` (read as `origin/<branch>`), or the project
    /// base from `upstream`.
    async fn freshen_base(&self) -> Result<String> {
        if self.ticket.stacked_on.is_some() {
            let branch = self
                .ticket
                .base
                .clone()
                .context("stacked ticket has no base")?;
            let mirror = self.svc.workspace.mirror(&self.target().upstream);
            self.svc.workspace.fetch_ref(&mirror, &branch).await
        } else {
            let base = self.base_ref()?;
            self.svc.workspace.sync(&self.target()).await?;
            Ok(base)
        }
    }

    /// Rebase onto `base`, replaying only the commits since `fork` when one is
    /// set, so a merged parent's commits are not replayed. True when clean.
    async fn rebase_or_onto(
        &self,
        worktree: &Path,
        base: &str,
        fork: Option<&str>,
    ) -> Result<bool> {
        match fork {
            Some(fork) => self.svc.workspace.rebase_onto(worktree, base, fork).await,
            None => self.svc.workspace.rebase(worktree, base).await,
        }
    }

    /// When the ticket this branch is stacked on has merged, retarget it onto
    /// the project's base branch from its own job, so a parent job never
    /// writes to a dependent that may be running. The fork point, the parent
    /// branch's tip the branch's own commits sit on, is kept so the rebase
    /// uses `--onto` and does not replay the parent's now-merged commits.
    async fn retarget_if_parent_merged(&mut self) -> Result<()> {
        let Some(parent) = self.ticket.stacked_on else {
            return Ok(());
        };
        // Check the ticket this branch actually stacks on (the one that owns
        // its base branch), not any DONE ticket for the parent's issue: a
        // merged "Part of" PR leaves a DONE sibling while the issue is claimed
        // again, and that must not count as this parent merging.
        let parent_branch = self
            .ticket
            .base
            .clone()
            .context("stacked ticket has no base")?;
        if !self
            .svc
            .store
            .branch_done(&self.ticket.repo, &parent_branch)?
        {
            return Ok(());
        }
        let worktree = self.worktree()?;
        self.refresh_base(&parent_branch).await;
        let parent_ref = self.base_ref()?;
        let fork = self
            .svc
            .workspace
            .merge_base(&worktree, "HEAD", &parent_ref)
            .await?;
        self.record_retarget(parent, fork).await
    }

    /// Refresh the parent's `origin/<branch>` tracking ref before retargeting.
    /// It survives the branch's deletion on merge, so the fork point stays the
    /// parent tip our commits sit on. A failed fetch is fine (the branch may be
    /// gone), but log it so a stale fork point has a visible cause.
    async fn refresh_base(&self, parent_branch: &str) {
        let mirror = self.svc.workspace.mirror(&self.target().upstream);
        if let Err(e) = self.svc.workspace.fetch_ref(&mirror, parent_branch).await {
            self.log(&format!(
                "could not refresh base {parent_branch} before retarget: {e:#}"
            ));
        }
    }

    /// Point the ticket at the project's base branch, keeping `fork` as the
    /// point its own commits sit on for the `--onto` rebase, then move the
    /// pull request's base to match.
    async fn record_retarget(&mut self, parent: u64, fork: String) -> Result<()> {
        let base = self.project.base_branch.clone();
        let old = self.ticket.base.replace(base.clone());
        self.ticket.stacked_on = None;
        self.ticket.rebase_turns = 0;
        self.ticket.fork_point = Some(fork);
        self.log(&format!(
            "#{parent} merged: retargeted from {} to {base}",
            old.as_deref().unwrap_or("(none)")
        ));
        self.event(
            "RETARGETED",
            &json!({ "from": old, "to": base, "because": format!("#{parent} merged") }),
        )?;
        self.save()?;
        self.retarget_pr(&base).await;
        Ok(())
    }

    /// Change the pull request's base on the forge to match the retarget.
    /// Best-effort: a forge that refuses only leaves the base as it was, which
    /// a person can fix; it must not stop the ticket. Skipped for fork
    /// projects, whose pull requests already target the base branch.
    async fn retarget_pr(&self, base: &str) {
        let Some(pr) = self
            .ticket
            .pr_number
            .filter(|_| self.project.fork.is_none())
        else {
            return;
        };
        if let Err(e) = self
            .svc
            .forge
            .retarget_pr(&self.ticket.repo, pr, base)
            .await
        {
            self.log(&format!("cannot retarget PR #{pr} to {base}: {e:#}"));
        }
    }

    fn clear_fork_point(&mut self) -> Result<()> {
        if self.ticket.fork_point.take().is_some() {
            self.save()?;
        }
        Ok(())
    }

    /// Remember the base commit a rebase was just given up on, so a stacked
    /// ticket is not republished for the same conflict until the base moves.
    async fn record_given_up(&mut self, worktree: &Path, base: &str) -> Result<()> {
        let at = self.svc.workspace.resolve(worktree, base).await?;
        if self.ticket.rebase_given_up_at.as_deref() != Some(at.as_str()) {
            self.ticket.rebase_given_up_at = Some(at);
            self.save()?;
        }
        Ok(())
    }

    fn clear_given_up(&mut self) -> Result<()> {
        if self.ticket.rebase_given_up_at.take().is_some() {
            self.save()?;
        }
        Ok(())
    }

    /// The agent rebases the branch onto a base it conflicts with; the
    /// change then goes through the checks again. With a fork point, the
    /// agent rebases `--onto` it, as the daemon's clean rebase would have.
    async fn rebase_turn(&mut self, base: &str, fork: Option<&str>) -> Result<()> {
        self.ticket.rebase_turns += 1;
        self.log(&format!(
            "the branch conflicts with {base}: the agent rebases it"
        ));
        self.event("REBASE_CONFLICT", &json!({ "onto": base, "fork": fork }))?;
        let branch = self.ticket.branch.clone().unwrap_or_default();
        let command = match fork {
            Some(fork) => format!("git rebase --onto {base} {fork}"),
            None => format!("git rebase {base}"),
        };
        let vars = [
            ("base", base),
            ("branch", branch.as_str()),
            ("command", command.as_str()),
        ];
        let prompt = self.svc.prompts.render("rebase", &vars);
        let report = self.turn(&self.agent()?, &prompt, Session::Ticket).await?;
        self.accept(report).await?;
        Box::pin(self.repair_history()).await?;
        self.commit_leftovers("Complete the rebase").await
    }

    /// Keep the commit the branch has on `origin` before it is rewritten:
    /// the lease it is pushed over with. Read from the right `origin`,
    /// whatever the agent's last turn did to the remotes.
    pub(super) async fn remember_lease(&mut self) -> Result<()> {
        if self.ticket.lease.is_some() {
            return Ok(());
        }
        self.ensure_remotes().await?;
        let branch = self.ticket.branch.clone().unwrap_or_default();
        self.ticket.lease = self
            .svc
            .workspace
            .pushed(&self.worktree()?, &branch)
            .await?;
        self.save()
    }

    /// Before a babysat branch is rewritten (by `freshen` or `repair_history`),
    /// count how many of Amaru's own commits sit on top of the tip it last saw.
    /// The catch-up uses this to replay only those commits when the rewrite
    /// leaves `babysit_head_sha` no longer an ancestor of `HEAD`.
    ///
    /// Recorded once per round (while none is kept) and only while the tip is
    /// still an ancestor of `HEAD`, so the count is Amaru's own commits and not
    /// the whole rewritten history. Not folded into `remember_lease`: the lease
    /// is taken earlier (by `refresh` before a review turn), so that guard would
    /// skip this.
    pub(super) async fn remember_babysit_commits(&mut self) -> Result<()> {
        if self.ticket.adopt_mode != Some(crate::ticket::AdoptMode::Babysit)
            || self.ticket.babysit_commits.is_some()
        {
            return Ok(());
        }
        let Some(seen) = self.ticket.babysit_head_sha.clone() else {
            return Ok(());
        };
        let worktree = self.worktree()?;
        if !self.svc.workspace.contains(&worktree, &seen).await? {
            return Ok(());
        }
        let count = self
            .svc
            .workspace
            .count(&worktree, &format!("{seen}..HEAD"))
            .await?;
        self.ticket.babysit_commits = u32::try_from(count).ok();
        self.save()
    }

    /// Put the branch's history in order before it is pushed: a rebase or
    /// merge left half done goes back to the agent, and is aborted when the
    /// agent does not finish it; merge commits are rebased away, by the
    /// daemon when that applies cleanly and by the agent otherwise. Blocks
    /// only when the agent leaves merge commits after its turn.
    pub(super) async fn repair_history(&mut self) -> Result<()> {
        Box::pin(self.finish_unfinished()).await?;
        let worktree = self.worktree()?;
        let base = self.base_ref()?;
        if self.merges().await? == 0 {
            return Ok(());
        }
        self.remember_lease().await?;
        self.remember_babysit_commits().await?;
        if self.svc.workspace.rebase(&worktree, &base).await? {
            self.log(&format!("rebased the merge commits away onto {base}"));
            self.event("BRANCH_REBASED", &json!({ "onto": base, "by": "amaru" }))?;
            return Ok(());
        }
        let problem = "it has merge commits, and they do not rebase cleanly".to_owned();
        let fix = format!(
            "rebase it onto `{base}` with `git rebase {base}`, resolving the conflicts, so that only your own commits sit on top of `{base}`"
        );
        Box::pin(self.repair_turn(&problem, &fix)).await?;
        let merges = self.merges().await?;
        if merges > 0 {
            return Err(blocked(format!(
                "the branch has {merges} merge commit(s): rebase it onto {base} instead of merging"
            )));
        }
        Ok(())
    }

    /// A rebase or merge the agent left half done: the agent gets a turn to
    /// finish it, and the daemon aborts what is still unfinished after it.
    async fn finish_unfinished(&mut self) -> Result<()> {
        let worktree = self.worktree()?;
        let Some(what) = self.svc.workspace.unfinished(&worktree).await? else {
            return Ok(());
        };
        let problem = format!("you left {what} unfinished in the worktree");
        let fix = format!(
            "finish {what} (resolve what conflicts and continue it), or abort it and redo the change cleanly"
        );
        Box::pin(self.repair_turn(&problem, &fix)).await?;
        if let Some(what) = self.svc.workspace.unfinished(&worktree).await? {
            self.log(&format!("aborting {what} the agent left unfinished"));
            self.event("ABORTED", &json!({ "what": what }))?;
            self.svc.workspace.abort(&worktree).await?;
        }
        Ok(())
    }

    async fn merges(&self) -> Result<u64> {
        self.svc
            .workspace
            .merges(&self.worktree()?, &self.base_ref()?)
            .await
    }

    /// One agent turn to put the branch in order.
    async fn repair_turn(&mut self, problem: &str, fix: &str) -> Result<()> {
        self.log(&format!("the agent puts the branch in order: {problem}"));
        self.event("REPAIR", &json!({ "problem": problem }))?;
        let base = self.base_ref()?;
        let branch = self.ticket.branch.clone().unwrap_or_default();
        let vars = [
            ("problem", problem),
            ("fix", fix),
            ("base", base.as_str()),
            ("branch", branch.as_str()),
        ];
        let prompt = self.svc.prompts.render("repair", &vars);
        let report = self.turn(&self.agent()?, &prompt, Session::Ticket).await?;
        self.accept(report).await
    }
}
