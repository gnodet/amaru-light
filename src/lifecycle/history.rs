//! Keeping the ticket's branch publishable: linear, on top of the latest
//! base and the pull request's head, and with no git operation left half
//! done. The daemon does what it can itself and gives the agent a turn for
//! the rest; a person is the last resort.

use super::{Job, Services, blocked, stack::fetch_parent, turn::Session};
use crate::{
    settings::GuardInput,
    ticket::{Owed, Ticket},
    worktree::kept_base,
};
use anyhow::{Context, Result};
use serde_json::json;
use std::path::Path;

/// A stacked ticket's parents: those that merged, and the numbers and the
/// branches of those left.
pub(super) struct Split {
    pub(super) merged: Vec<u64>,
    pub(super) numbers: Vec<u64>,
    pub(super) branches: Vec<String>,
}

/// `#1`, or `#1 and #2`, for the log and the events.
pub(super) fn names(numbers: &[u64]) -> String {
    let all: Vec<String> = numbers.iter().map(|n| format!("#{n}")).collect();
    all.join(" and ")
}

/// Turns the agent gets to rebase onto a base that moved, before the branch
/// is pushed as it is and the conflict is left to the pull request.
pub const MAX_REBASE_TURNS: u32 = 2;

/// Times in a row the agent may give up rebasing the branch, each time on a
/// base that moved since, before a round that only asks for a rebase stops
/// the ticket (`Job::rebase_spent`).
pub const MAX_REBASE_GIVE_UPS: usize = 3;

/// The event saved when a rebase is given up on. Its `in_a_row` says how
/// many times the agent gave up since the branch last sat on its base.
const GIVEN_UP: &str = "REBASE_GIVEN_UP";

/// The `in_a_row` of a `REBASE_GIVEN_UP` payload: one when an older daemon
/// saved the event without it.
fn in_a_row(payload: &serde_json::Value) -> usize {
    payload["in_a_row"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(1)
}

/// The commit of its one parent that a stacked ticket's branch was put on.
const PARENT_TIP: &str = "PARENT_TIP";

fn last_parent_tip(svc: &Services, ticket: &Ticket) -> Result<Option<String>> {
    let last = svc.store.last_event(ticket.id, PARENT_TIP)?;
    Ok(last.and_then(|e| e.payload["tip"].as_str().map(str::to_owned)))
}

/// The parent's commit that the branch of `ticket` was last put on, when the
/// parent's branch was rewritten since: the branch has the commit, and `base`,
/// where the parent's is now, does not.
pub(super) async fn old_parent_tip(
    svc: &Services,
    ticket: &Ticket,
    worktree: &Path,
    base: &str,
) -> Result<Option<String>> {
    let Some(tip) = last_parent_tip(svc, ticket)? else {
        return Ok(None);
    };
    let ws = &svc.workspace;
    let old = ws.contains(worktree, &tip).await? && !ws.is_ancestor(worktree, &tip, base).await?;
    Ok(old.then_some(tip))
}

impl Job<'_> {
    /// Rebase the branch onto its base when the base moved, before it is
    /// pushed. A clean rebase is pushed at once; conflicts go to the agent,
    /// and then through the checks again. True when the agent changed the
    /// branch, so it goes through the checks instead of being pushed.
    pub(super) async fn freshen(&mut self) -> Result<bool> {
        let worktree = self.worktree()?;
        Box::pin(self.update_parents()).await?;
        let base = self.freshen_base().await?;
        let fork = self.fork_below(&worktree, &base).await?;
        // A fork point still in force means the base lacks it: the base does
        // not have the commits below it (a parent that has not merged, an old
        // integration commit), has them under other ids (a squash or rebase
        // merge), or no longer has them (a parent that was rewritten). The `--onto` must run to leave them out even when the base
        // is already an ancestor, so skip the "nothing to do" shortcut.
        if fork.is_none() && self.svc.workspace.contains(&worktree, &base).await? {
            self.clear_given_up()?;
            self.remember_parent_tip().await?;
            return Ok(false);
        }
        self.remember_lease().await?;
        if self
            .rebase_or_onto(&worktree, &base, fork.as_deref())
            .await?
        {
            self.after_clean_rebase(&base).await?;
            return Ok(false);
        }
        if self.ticket.rebase_turns >= MAX_REBASE_TURNS {
            self.push_as_it_is(&worktree, &base).await?;
            return Ok(false);
        }
        Box::pin(self.rebase_turn(&base, fork.as_deref())).await?;
        Ok(true)
    }

    /// Whether the agent spent its tries at rebasing the branch, which the
    /// last push gave up on: the base and why, when it did. It did when the
    /// base is still at the commit it gave up on (`rebase_given_up_at`), or
    /// when it gave up [`MAX_REBASE_GIVE_UPS`] times in a row on a base that
    /// kept moving. Not when the branch holds the base already, as when a
    /// person merged it in: there is nothing to rebase, and GitHub has not
    /// yet told that the new head merges. Fetches the base.
    pub(super) async fn rebase_spent(&self) -> Result<Option<(String, String)>> {
        let Some(at) = self.ticket.rebase_given_up_at.clone() else {
            return Ok(None);
        };
        let base = self.freshen_base().await?;
        let worktree = self.worktree()?;
        let ws = &self.svc.workspace;
        let now = ws.resolve(&worktree, &base).await?;
        if ws.contains(&worktree, &now).await? {
            return Ok(None);
        }
        // The branch holds the commit given up on, as when a person rebased
        // it since: that give-up is over, whatever the base did after.
        if ws.contains(&worktree, &at).await? {
            return Ok(None);
        }
        if *now == *at {
            let why = format!(
                "the agent gave up after {MAX_REBASE_TURNS} turns, and `{base}` has not moved since"
            );
            return Ok(Some((base, why)));
        }
        let give_ups = self.give_ups_in_a_row()?;
        if give_ups < MAX_REBASE_GIVE_UPS {
            return Ok(None);
        }
        let why = format!("the agent gave up {give_ups} times in a row while `{base}` moved");
        Ok(Some((base, why)))
    }

    /// How many times in a row the agent gave up rebasing the branch, as the
    /// last `REBASE_GIVEN_UP` says (`in_a_row`). One for an event of an older
    /// daemon, which did not count, and none without an event.
    fn give_ups_in_a_row(&self) -> Result<usize> {
        let last = self.svc.store.last_event(self.ticket.id, GIVEN_UP)?;
        Ok(last.map_or(0, |e| in_a_row(&e.payload)))
    }

    /// Stop rebasing the branch onto `base`, whose conflicts the agent did not
    /// solve, and remember the commit we gave up on so a stacked ticket is not
    /// republished for the same conflict. The fork point stays set for the next
    /// try, but only until the base contains it (`fork_point_for`), which also
    /// drops this give-up. The marker and the event are saved together.
    async fn push_as_it_is(&mut self, worktree: &Path, base: &str) -> Result<()> {
        self.log(&format!(
            "the branch still conflicts with {base}; pushing it as it is"
        ));
        let in_a_row = self.next_give_up(worktree).await?;
        let at = self.svc.workspace.resolve(worktree, base).await?;
        self.ticket.rebase_given_up_at = Some(at.into());
        let run = self.step.map(|(run, step)| (run, Some(step)));
        let payload = json!({ "onto": base, "in_a_row": in_a_row });
        self.svc
            .store
            .save_with_event(&mut self.ticket, run, GIVEN_UP, &payload)
    }

    /// How many times in a row the agent gave up, with the give-up that is
    /// being recorded. One more than the last time while the marker of that
    /// give-up is still there, else one. Every path that ends a streak clears
    /// the marker: the branch sitting on its base again, a retarget, an
    /// unblock (also through `amaru publish`); and a branch that holds the
    /// commit given up on, as after a person's rebase, ends it too. A publish
    /// tried again before its push went through gives up on the same push:
    /// the count stays where it was.
    async fn next_give_up(&self, worktree: &Path) -> Result<usize> {
        let Some(at) = self.ticket.rebase_given_up_at.as_deref() else {
            return Ok(1);
        };
        if self.svc.workspace.contains(worktree, at).await? {
            return Ok(1);
        }
        let store = &self.svc.store;
        let Some(last) = store.last_event(self.ticket.id, GIVEN_UP)? else {
            return Ok(1);
        };
        let pushed = store.last_event(self.ticket.id, "BRANCH_PUSHED")?;
        let n = in_a_row(&last.payload);
        Ok(if pushed.is_some_and(|p| p.id > last.id) {
            n + 1
        } else {
            n
        })
    }

    /// Before a stacked ticket is rebased: it drops its merged parents first,
    /// and on an integration branch follows its issue's dependencies. With
    /// none left it retargets itself onto the base, so the rest of `freshen`
    /// runs on the non-stacked path with a fork point; on an integration
    /// branch, the branch is rebuilt when a parent moved, merged, joined or
    /// left, with its old tip as the fork point.
    async fn update_parents(&mut self) -> Result<()> {
        Box::pin(self.drop_merged_parents()).await?;
        Box::pin(self.follow_dependencies()).await?;
        Box::pin(self.finish_retarget()).await?;
        Box::pin(self.refresh_integration()).await
    }

    /// A clean rebase: the branch now sits on the base, so the fork point and
    /// any give-up marker are done with.
    async fn after_clean_rebase(&mut self, base: &str) -> Result<()> {
        self.clear_fork_point()?;
        self.clear_given_up()?;
        self.remember_parent_tip().await?;
        self.log(&format!("rebased the branch onto {base}"));
        self.event("BRANCH_REBASED", &json!({ "onto": base, "by": "amaru" }))
    }

    /// Remember the parent's commit that the branch is on (`PARENT_TIP`), before the
    /// parent's branch can be rewritten: Git alone cannot tell the parent's old
    /// commits on this branch from the ticket's own then. An integration branch
    /// has its own record.
    pub(super) async fn remember_parent_tip(&mut self) -> Result<()> {
        if !self.ticket.is_stacked() || self.ticket.on_integration() {
            return Ok(());
        }
        // Still to be left out: the parent can have gone back to a commit that
        // the branch has as well.
        if self.old_parent_tip().await?.is_some() {
            return Ok(());
        }
        let (worktree, base) = (self.worktree()?, self.base_ref()?);
        let ws = &self.svc.workspace;
        let tip = ws.resolve(&worktree, &base).await?;
        if self.parent_tip()?.as_ref() == Some(&tip) || !ws.contains(&worktree, &tip).await? {
            return Ok(());
        }
        self.event(PARENT_TIP, &json!({ "base": base, "tip": tip }))
    }

    fn parent_tip(&self) -> Result<Option<String>> {
        last_parent_tip(self.svc, &self.ticket)
    }

    async fn old_parent_tip(&self) -> Result<Option<String>> {
        let (worktree, base) = (self.worktree()?, self.base_ref()?);
        old_parent_tip(self.svc, &self.ticket, &worktree, &base).await
    }

    /// The commit that a rebase onto `base` starts from: the fork point in force,
    /// or the old commit of a parent that was rewritten. None for a plain rebase.
    async fn fork_below(&mut self, worktree: &Path, base: &str) -> Result<Option<String>> {
        match self.fork_point_for(worktree, base).await? {
            Some(fork) => Ok(Some(fork)),
            None => self.old_parent_tip().await,
        }
    }

    /// What the branch's own work is compared with: its base, or the parent's
    /// commit below the work while the base was rewritten.
    pub(super) async fn own_base(&self) -> Result<String> {
        match self.old_parent_tip().await? {
            Some(tip) => Ok(tip),
            None => self.base_ref(),
        }
    }

    /// Rebase a worktree made again from a branch that kept its old base (an
    /// integration branch built again, or the project's base once every
    /// parent merged) onto the new one at once, from the fork point, so the
    /// turn that follows and its scope check see only the ticket's own
    /// commits. A conflict is left for `freshen` to hand to the agent.
    pub(super) async fn settle_on_base(&mut self) -> Result<()> {
        let worktree = self.worktree()?;
        if self.live_fork_point(&worktree).await?.is_none() {
            return Ok(());
        }
        let base = self.base_ref()?;
        // A fork point the base contains is spent: a plain rebase then.
        let fork = self.fork_point_for(&worktree, &base).await?;
        if self.svc.workspace.contains(&worktree, &base).await? {
            return Ok(());
        }
        self.remember_lease().await?;
        if self
            .rebase_or_onto(&worktree, &base, fork.as_deref())
            .await?
        {
            self.after_clean_rebase(&base).await?;
        }
        Ok(())
    }

    /// Bring the branch of a failed build onto the base when the ticket took the
    /// logs of a newer commit: the agent reads the code that they are about. A
    /// conflict with commits the branch has already is left for `freshen`.
    pub(super) async fn follow_build(&mut self) -> Result<()> {
        if !self.ticket.build().is_some_and(|b| b.moved) {
            return Ok(());
        }
        let worktree = self.worktree()?;
        let base = self.freshen_base().await?;
        if !self.svc.workspace.contains(&worktree, &base).await? {
            self.remember_lease().await?;
            if self.svc.workspace.rebase(&worktree, &base).await? {
                self.after_clean_rebase(&base).await?;
            }
        }
        if let Some(build) = self.ticket.build_mut() {
            build.moved = false;
        }
        self.save()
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

    /// The fork point to rebase onto `base` from, if one is still needed: the
    /// live one ([`Job::live_fork_point`]), unless `base` already contains it
    /// ([`Job::fork_off`]). The base can gain it after it was set, as when the
    /// parent merges with a merge commit after the fork point was kept: a plain
    /// rebase then replays only the branch's own commits, while `--onto` would
    /// replay the base's commits since the fork point and conflict with itself.
    /// Such a fork point is spent and dropped, with any give-up recorded
    /// against it: that one says nothing about a real conflict. This also
    /// heals a ticket stored with one by an older daemon.
    async fn fork_point_for(&mut self, worktree: &Path, base: &str) -> Result<Option<String>> {
        let Some(fork) = self.live_fork_point(worktree).await? else {
            return Ok(None);
        };
        let kept = self.fork_off(base, fork.clone()).await?;
        if kept.is_none() {
            self.log(&format!(
                "fork point {fork} is already in {base}; rebasing without it"
            ));
            self.clear_fork_point()?;
            self.clear_given_up()?;
        }
        Ok(kept)
    }

    /// Fetch the ref the branch should sit on and return it: a stacked ticket's
    /// parent branch, or its integration branch, from the push repository
    /// (read as `origin/<branch>`), or the project base from `upstream`; for an
    /// adopted pull request, its own base (`fetch_foreign_base`).
    async fn freshen_base(&self) -> Result<String> {
        if self
            .ticket
            .foreign_base(&self.project.base_branch)
            .is_some()
        {
            self.ensure_remotes().await?;
            self.fetch_foreign_base().await?;
            self.base_ref()
        } else if self.ticket.is_stacked() {
            let branch = self
                .ticket
                .base
                .clone()
                .context("stacked ticket has no base")?;
            fetch_parent(self.svc, self.project, &self.ticket, &branch).await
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
            Some(fork) => self.svc.workspace.rebase_own(worktree, base, fork).await,
            None => self.svc.workspace.rebase(worktree, base).await,
        }
    }

    /// Drop the parents this branch is stacked on that have merged, from the
    /// ticket's own job, so a parent job never writes to a dependent that may
    /// be running. With parents left on an integration branch, the shorter
    /// list makes `refresh_integration` rebuild it from the base, which now
    /// holds the merged parent's change, and the parents that remain. With
    /// none left, the ticket retargets onto the project's base branch.
    async fn drop_merged_parents(&mut self) -> Result<()> {
        let Split {
            merged,
            numbers,
            branches,
        } = self.merged_parents()?;
        if merged.is_empty() {
            return Ok(());
        }
        if numbers.is_empty() {
            return self
                .retarget_to_base(&merged, &format!("{} merged", names(&merged)))
                .await;
        }
        self.log(&format!(
            "{} merged; still stacked on {}",
            names(&merged),
            names(&numbers)
        ));
        self.event(
            "PARENT_MERGED",
            &json!({ "merged": merged, "left": numbers }),
        )?;
        (self.ticket.stacked_on, self.ticket.stacked_branches) = (numbers, branches);
        self.save()
    }

    /// The parents that merged, and the numbers and branches of those left.
    pub(super) fn merged_parents(&self) -> Result<Split> {
        let mut merged = Vec::new();
        let (mut numbers, mut branches) = (Vec::new(), Vec::new());
        let parents = self
            .ticket
            .stacked_on
            .iter()
            .zip(self.ticket.parent_branches());
        for (number, branch) in parents {
            // Check the ticket this branch actually stacks on (the one that
            // owns the parent branch), not any DONE ticket for the parent's
            // issue: a merged "Part of" PR leaves a DONE sibling while the
            // issue is claimed again, and that must not count as it merging.
            let (store, repo) = (&self.svc.store, &self.ticket.repo);
            if store.merged_parent(repo, *number, &branch)?.is_some() {
                merged.push(*number);
            } else {
                numbers.push(*number);
                branches.push(branch);
            }
        }
        Ok(Split {
            merged,
            numbers,
            branches,
        })
    }

    /// Leave the parents once all of them merged, and put the branch on its new
    /// base, before the agent works on it or it is compared with its base:
    /// when the branch is on the new base already, comparing it with the parent
    /// makes every file the base gained look like a change of the ticket's. A
    /// branch that conflicts stays on its parent, and is compared with it, until
    /// `freshen` has the agent rebase it. One with open parents left stays too,
    /// and so does one with commits of someone else's to take in first: they
    /// replay cleanly only on the branch they were pushed to.
    /// Nothing happens while a rebase or merge of the agent's is unfinished:
    /// another rebase would throw it away.
    pub(super) async fn leave_merged_parents(&mut self) -> Result<()> {
        if !self.ticket.is_stacked() {
            return Ok(());
        }
        let Split {
            merged, numbers, ..
        } = self.merged_parents()?;
        let worktree = self.worktree()?;
        if merged.is_empty()
            || !numbers.is_empty()
            || self.svc.workspace.unfinished(&worktree).await?.is_some()
            || Box::pin(self.pushed_by_others()).await?.is_some()
        {
            return Ok(());
        }
        // The rebase first: a restart after it finds a branch that left its
        // parents already, as when the agent rebased it.
        if Box::pin(self.rebase_off_parents(&worktree)).await? {
            let because = format!("{} merged", names(&merged));
            Box::pin(self.retarget_to_base(&merged, &because)).await?;
        }
        Ok(())
    }

    /// Rebase the branch from its merged parents onto the base they merged into.
    /// False when it conflicts, and the branch is as it was. A branch without
    /// anything of the parents is left alone.
    async fn rebase_off_parents(&mut self, worktree: &Path) -> Result<bool> {
        let old_base = self.ticket.base.clone();
        let old_base = old_base.context("stacked ticket has no base")?;
        let fork = self.retarget_fork(&old_base).await?;
        let base = self.fetch_landing(&self.landing_base()?).await?;
        let Some(fork) = self.fork_off(&base, fork).await? else {
            return Ok(true);
        };
        self.remember_lease().await?;
        if !self.rebase_or_onto(worktree, &base, Some(&fork)).await? {
            return Ok(false);
        }
        self.after_clean_rebase(&base).await?;
        Ok(true)
    }

    /// Every parent merged (`merged`), or left the issue's dependencies, as
    /// `because` says: retarget onto the base they merged into. The fork
    /// point, the parent's tip (or the integration commit) the branch's own
    /// commits sit on, is kept so the rebase uses `--onto` and does not replay
    /// the parents' commits, unless the branch left it already. An
    /// integration branch is deleted once the pull request no longer targets
    /// it: GitHub closes a pull request whose base branch is deleted.
    pub(super) async fn retarget_to_base(&mut self, merged: &[u64], because: &str) -> Result<()> {
        let old_base = self
            .ticket
            .base
            .clone()
            .context("stacked ticket has no base")?;
        let fork = self.retarget_fork(&old_base).await?;
        let base = self.landing_base()?;
        let landing = self.fetch_landing(&base).await?;
        let fork = self.fork_off(&landing, fork).await?;
        let integration = self.ticket.integration.clone();
        if self.record_retarget((merged, because), base, fork).await? {
            if integration.is_some() && !self.delete_integration(&old_base).await {
                // Left on the push repository: the ticket's end tries again.
                self.ticket.integration = integration;
                self.save()?;
            }
        } else if integration.is_some() {
            // The pull request still targets the integration branch, so it
            // stays (`retarget_pending` names it); `poll_review` and
            // `finish_retarget` try the retarget again.
            self.ticket.integration = integration;
            self.save()?;
        }
        Ok(())
    }

    /// Fetch `base`, the branch the parents merged into, and return its ref.
    async fn fetch_landing(&self, base: &str) -> Result<String> {
        if base == self.project.base_branch {
            let ws = &self.svc.workspace;
            ws.fetch_upstream(&self.project.repo).await?;
            return Ok(format!("upstream/{base}"));
        }
        self.fetch_or_kept(base).await?;
        Ok(kept_base(base))
    }

    /// `fork`, unless `base` has that commit: the branch then began on the base
    /// itself, as when the agent rebased it already, and a plain rebase is
    /// right. One from the fork point would replay what `base` gained since.
    async fn fork_off(&self, base: &str, fork: String) -> Result<Option<String>> {
        let worktree = self.worktree()?;
        let ws = &self.svc.workspace;
        let has = ws.is_ancestor(&worktree, &fork, base).await?;
        Ok((!has).then_some(fork))
    }

    /// The commit the branch's own work sits on, for the `--onto` rebase
    /// after a retarget: the fork point still in force (an earlier rebuild's
    /// whose rebase did not finish), else the integration commit, else where
    /// the branch leaves its old base (`own_base`).
    async fn retarget_fork(&mut self, old_base: &str) -> Result<String> {
        let worktree = self.worktree()?;
        if let Some(fork) = self.live_fork_point(&worktree).await? {
            return Ok(fork);
        }
        let kept = self.ticket.integration.as_ref().map(|i| i.tip.clone());
        if let Some(tip) = kept
            && self.svc.workspace.contains(&worktree, &tip).await?
        {
            return Ok(tip);
        }
        self.refresh_base(old_base).await?;
        let below = self.own_base().await?;
        let ws = &self.svc.workspace;
        ws.merge_base(&worktree, "HEAD", &below).await
    }

    /// Refresh the ref the parent's branch is read by before retargeting. It
    /// survives the branch's deletion on merge, so the fork point stays the
    /// parent tip our commits sit on. A failed fetch is fine (the branch may be
    /// gone), but log it so a stale fork point has a visible cause; a lost host
    /// is returned, so a connection loss is not hidden by an optional fetch.
    async fn refresh_base(&self, parent_branch: &str) -> Result<()> {
        match fetch_parent(self.svc, self.project, &self.ticket, parent_branch).await {
            Ok(_) => Ok(()),
            Err(e) if e.is::<crate::site::HostGone>() => Err(e),
            Err(e) => {
                self.log(&format!(
                    "could not refresh base {parent_branch} before retarget: {e:#}"
                ));
                Ok(())
            }
        }
    }

    /// Point the ticket at `base`, which its parents merged into (`merged`, or
    /// none when they left its dependencies, as `because` says), keeping
    /// `fork` as the point its own commits sit on for the `--onto` rebase, then
    /// move the pull request's base to match. True when the pull request no
    /// longer targets the old base.
    async fn record_retarget(
        &mut self,
        (merged, because): (&[u64], &str),
        base: String,
        fork: Option<String>,
    ) -> Result<bool> {
        let old = self.ticket.base.replace(base.clone());
        self.ticket.unstack();
        self.ticket.rebase_turns = 0;
        // A give-up on the old base says nothing about the new one, and the
        // next one on it starts a new streak.
        self.ticket.rebase_given_up_at = None;
        self.ticket.fork_point = fork;
        // Saved with the new base, so the parent's branch is never seen as
        // free while the pull request still targets it on the forge.
        self.ticket.retarget_pending = self.pending_retarget(old.clone());
        self.log(&format!(
            "{because}: retargeted from {} to {base}",
            old.as_deref().unwrap_or("(none)")
        ));
        self.event(
            "RETARGETED",
            &json!({ "from": old, "to": base, "merged": merged, "because": because }),
        )?;
        self.save()?;
        self.retarget_pr(&base).await?;
        Ok(self.ticket.retarget_pending.is_none())
    }

    /// Change the pull request's base on the forge to match the retarget.
    /// A forge that refuses must not stop the ticket: `retarget_pending`
    /// stays, which keeps the old base branch on the remote, and
    /// `poll_review` tries again. Skipped for fork projects, whose pull
    /// requests already target the base branch.
    pub(super) async fn retarget_pr(&mut self, base: &str) -> Result<()> {
        let Some(pr) = self
            .ticket
            .pr()
            .filter(|_| self.ticket.retarget_pending.is_some())
        else {
            return Ok(());
        };
        if let Err(e) = self.svc.forge.retarget_pr(&pr.repo, pr.number, base).await {
            self.log(&format!(
                "cannot retarget PR #{} to {base}: {e:#}",
                pr.number
            ));
            return Ok(());
        }
        self.ticket.retarget_pending = None;
        self.save()
    }

    fn clear_fork_point(&mut self) -> Result<()> {
        if self.ticket.fork_point.take().is_some() {
            self.save()?;
        }
        Ok(())
    }

    /// Forget the base commit a rebase was given up on, once the branch sits
    /// on its base again (the daemon or the agent rebased it, or a person did)
    /// or the give-up turns out to say nothing about a real conflict. The next
    /// give-up then starts a new streak (`push_as_it_is`).
    fn clear_given_up(&mut self) -> Result<()> {
        if self.ticket.rebase_given_up_at.take().is_some() {
            self.save()?;
        }
        Ok(())
    }

    /// Take commits someone else pushed to the branch into the worktree
    /// before the daemon's own are pushed, the way [`Job::freshen`] takes in a
    /// moved base. Anyone may push to a branch the daemon works on: the author
    /// of a babysat pull request, or the repository owner pushing to the
    /// branch instead of leaving it to the daemon. A clean rebase replays the
    /// daemon's commits on top of theirs; a conflict goes to the agent when
    /// `resolve`, and runs out of turns into a block rather than a force push
    /// over those commits. True when the branch changed, so it goes through
    /// the checks again.
    pub(super) async fn catch_up(&mut self, resolve: bool) -> Result<bool> {
        let Some((commits, tip, seen)) = self.pushed_by_others().await? else {
            return Ok(false);
        };
        let branch = self.remote_branch()?;
        self.log(&format!(
            "{commits} commit(s) the daemon has not seen were pushed to {branch}"
        ));
        self.event(
            "CONTRIBUTOR_PUSHED",
            &json!({ "commits": commits, "tip": tip }),
        )?;
        Box::pin(self.take_in(&branch, &tip, &seen, resolve)).await
    }

    /// Fetch the branch, and count the commits someone else pushed to it that
    /// the worktree lacks: how many, its tip, and the commit the daemon saw
    /// last. None without any.
    async fn pushed_by_others(&self) -> Result<Option<(u64, String, String)>> {
        // A stacked ticket keeps itself on its parents with its own `--onto`
        // rebase (`freshen`); its branch is the daemon's alone, so there is
        // nothing of someone else's to take in. Not so for a babysat one.
        if self.ticket.stacked_on_own_branch() {
            return Ok(None);
        }
        self.ensure_remotes().await?;
        let worktree = self.worktree()?;
        let branch = self.remote_branch()?;
        let ws = &self.svc.workspace;
        let Some(tip) = ws.fetch_pushed(&worktree, &branch).await? else {
            // The branch is gone on `origin`: the publish step reports it.
            return Ok(None);
        };
        let seen = self.seen_commit(&worktree, &tip).await?;
        let commits = ws.foreign(&worktree, &tip, Some(&seen)).await?;
        Ok((commits > 0).then_some((commits, tip, seen)))
    }

    /// Take the author's commits into the worktree: a clean rebase when the
    /// daemon's work replays on top of them, the agent's turn when it
    /// conflicts and `resolve`, else leaving the conflict for the catch-up
    /// before the push, or a block when no rebase turn is left.
    async fn take_in(
        &mut self,
        branch: &str,
        tip: &str,
        seen: &str,
        resolve: bool,
    ) -> Result<bool> {
        let worktree = self.worktree()?;
        // Take the commits now, before the rebase moves HEAD past them, so the
        // agent can be told what its work came to build on when the take-in is
        // clean.
        let pushed = self
            .svc
            .workspace
            .foreign_commits(&worktree, tip, Some(seen))
            .await?;
        let onto_foreign = self.svc.workspace.contains(&worktree, seen).await?;
        if self.replay_own(&worktree, tip, seen, onto_foreign).await? {
            self.took_in_cleanly(branch, tip, &pushed).await?;
            return Ok(true);
        }
        if !resolve {
            self.leave_conflict(seen).await?;
            return Ok(false);
        }
        if self.ticket.rebase_turns >= MAX_REBASE_TURNS {
            return Err(blocked(format!(
                "commits pushed to `{branch}` conflict with the daemon's work, and the rebase \
                 did not resolve within {MAX_REBASE_TURNS} turns"
            )));
        }
        Box::pin(self.catch_up_turn(branch, tip, seen, onto_foreign)).await?;
        Ok(true)
    }

    /// Replay the daemon's own commits onto the foreign `tip`, true when it was
    /// clean. When HEAD still sits on `seen`, replay the daemon's own commits
    /// onto the tip, keeping the foreign commits exactly as pushed. When the
    /// daemon rewrote its commits since its last push (a base rebase, say), HEAD
    /// no longer contains `seen`, and replaying `seen..HEAD` would copy the
    /// base's commits into the diff; bring the foreign commits onto HEAD instead.
    async fn replay_own(
        &self,
        worktree: &Path,
        tip: &str,
        seen: &str,
        onto_foreign: bool,
    ) -> Result<bool> {
        if onto_foreign {
            self.svc.workspace.rebase_onto(worktree, tip, seen).await
        } else {
            self.svc
                .workspace
                .cherry_pick_range(worktree, seen, tip)
                .await
        }
    }

    /// Record a clean take-in: the branch keeps the foreign commits with the
    /// daemon's work on top, the agent is told of them, and the tip is kept.
    async fn took_in_cleanly(
        &mut self,
        branch: &str,
        tip: &str,
        pushed: &[(String, String)],
    ) -> Result<()> {
        self.log(&format!("took the commits pushed to {branch} in"));
        self.event("BRANCH_REBASED", &json!({ "onto": tip, "by": "amaru" }))?;
        self.remember_taken_in(pushed).await?;
        self.finish_take_in(tip).await
    }

    /// Leave a catch-up conflict for the catch-up before the push, which gives
    /// the agent a turn; the review round goes on, on the daemon's work.
    /// Remember where the pushed commits start: `refresh` records the lease
    /// next, from a tip that already holds them, and a ticket with no
    /// remembered commit would otherwise take that lease as the seen commit at
    /// the publish catch-up and force-push over the author.
    async fn leave_conflict(&mut self, seen: &str) -> Result<()> {
        self.ticket.remote_seen = Some(seen.to_owned());
        self.save()?;
        self.log("the pushed commits conflict; leaving the rebase for the publish step");
        Ok(())
    }

    /// Remember the commits taken in cleanly, so the next agent prompt names
    /// them and the agent knows its work now builds on them (`contributor_note`
    /// in the review path). The short SHA is always kept — the agent can read
    /// the commit in its worktree — but the subject is the contributor's
    /// untrusted text, so it is shown only when the prompt guard passes it; a
    /// rejected subject is left out, not a reason to stop.
    async fn remember_taken_in(&mut self, pushed: &[(String, String)]) -> Result<()> {
        for (sha, subject) in pushed {
            let shown = Box::pin(self.passes_optional(
                GuardInput::Review,
                "a commit taken into the branch",
                subject,
            ))
            .await?;
            let line = if shown {
                format!("{sha} {subject}")
            } else {
                format!("{sha} (message withheld by the prompt guard)")
            };
            self.ticket.taken_in.push(line);
        }
        Ok(())
    }

    /// Record the foreign commits as part of the change and remember the tip,
    /// after a clean take-in or a resolved catch-up turn.
    async fn finish_take_in(&mut self, tip: &str) -> Result<()> {
        self.record_branch_files().await?;
        self.ticket.remote_seen = Some(tip.to_owned());
        self.ticket.lease = Some(tip.to_owned());
        // Saved with the tip: from here on a restart no longer finds these
        // commits to take in, and must not push them unchecked.
        self.ticket.recheck = Owed::Due;
        self.save()
    }

    /// The commit on `origin` the daemon last saw on the branch: the one it
    /// remembered, then the lease, then the merge base with `tip` for a ticket
    /// from before this was kept. The remembered commit is used even when the
    /// daemon has since rebased past it: excluding it is what keeps the
    /// daemon's own rewritten commits from counting as someone else's push, and
    /// the lease is a better guess than the merge base for a ticket in flight
    /// at the upgrade, whose own commits the merge base would count.
    async fn seen_commit(&self, worktree: &Path, tip: &str) -> Result<String> {
        if let Some(seen) = self
            .ticket
            .remote_seen
            .clone()
            .or_else(|| self.ticket.lease.clone())
        {
            return Ok(seen);
        }
        let base = self.svc.workspace.merge_base(worktree, "HEAD", tip).await?;
        self.log(&format!(
            "no remembered commit on the branch; catching up from the merge base {base}"
        ));
        Ok(base)
    }

    /// The agent takes the commits someone else pushed in — replaying the
    /// daemon's own onto them, or bringing them onto HEAD when the daemon has
    /// rewritten its own since the last push (`onto_foreign`) — and the change
    /// goes through the checks again. Those commits must survive: the daemon
    /// blocks rather than push a branch that dropped or rewrote them.
    async fn catch_up_turn(
        &mut self,
        branch: &str,
        tip: &str,
        seen: &str,
        onto_foreign: bool,
    ) -> Result<()> {
        self.log(&format!(
            "the commits pushed to {branch} conflict with the daemon's: the agent takes them in"
        ));
        self.event(
            "REBASE_CONFLICT",
            &json!({ "onto": tip, "why": "contributor" }),
        )?;
        let tip_ref = format!("{}/{branch}", crate::worktree::PUSH_REMOTE);
        // Replay the daemon's commits onto the foreign tip when HEAD still sits
        // on `seen`; otherwise bring the foreign commits onto HEAD, so the
        // base's commits are not copied into the diff.
        let command = if onto_foreign {
            format!("git rebase --onto {tip_ref} {seen}")
        } else {
            format!("git cherry-pick {seen}..{tip_ref}")
        };
        let vars = [
            ("command", command.as_str()),
            ("tip_ref", tip_ref.as_str()),
            ("seen", seen),
            ("branch", branch),
        ];
        let prompt = self.svc.prompts.render("catch_up", &vars);
        let prompt = self.fresh_prompt(prompt).await?;
        let report = self.turn(&self.worker()?, &prompt, Session::Ticket).await?;
        // Only a turn that ran counts, as in `rebase_turn`.
        self.ticket.rebase_turns += 1;
        self.accept(report).await?;
        Box::pin(self.repair_history()).await?;
        self.commit_leftovers("Complete the catch-up rebase")
            .await?;
        self.finish_catch_up(branch, tip, seen).await
    }

    /// After a catch-up turn, make sure the pushed commits survived and
    /// record the branch's new tip; block rather than push a branch that
    /// dropped or rewrote them.
    async fn finish_catch_up(&mut self, branch: &str, tip: &str, seen: &str) -> Result<()> {
        if !self
            .svc
            .workspace
            .contains_patches(&self.worktree()?, tip, seen)
            .await?
        {
            return Err(blocked(format!(
                "the catch-up rebase did not keep the commits pushed to `{branch}`: the agent \
                 dropped or rewrote some of them"
            )));
        }
        self.finish_take_in(tip).await
    }

    /// Count the files the branch now changes as part of the change, so the
    /// scope check does not take the pushed files back out: commits someone
    /// else pushed belong to the branch, as the pull request's own files did
    /// when the worktree was first taken in.
    async fn record_branch_files(&mut self) -> Result<()> {
        let changed = self
            .svc
            .workspace
            .changed(&self.worktree()?, &self.base_ref()?)
            .await?;
        self.remember_files(&changed);
        Ok(())
    }

    /// What the agent runs to rebase the branch onto `base`, as the daemon tried.
    async fn rebase_command(&self, base: &str, fork: Option<&str>) -> Result<String> {
        let Some(fork) = fork else {
            return Ok(format!("git rebase {base}"));
        };
        let ws = &self.svc.workspace;
        let below = ws.join(&self.worktree()?, fork, base).await?;
        Ok(format!("git rebase --onto {base} {below}"))
    }

    /// The agent rebases the branch onto a base it conflicts with; the
    /// change then goes through the checks again. With a fork point, the
    /// agent rebases `--onto` it, as the daemon's clean rebase would have.
    async fn rebase_turn(&mut self, base: &str, fork: Option<&str>) -> Result<()> {
        self.log(&format!(
            "the branch conflicts with {base}: the agent rebases it"
        ));
        self.event("REBASE_CONFLICT", &json!({ "onto": base, "fork": fork }))?;
        let branch = self.ticket.branch.clone().unwrap_or_default();
        let command = self.rebase_command(base, fork).await?;
        let vars = [
            ("base", base),
            ("branch", branch.as_str()),
            ("command", command.as_str()),
        ];
        let prompt = self.svc.prompts.render("rebase", &vars);
        let prompt = self.fresh_prompt(prompt).await?;
        // Owed from before the turn: one that stops, or a daemon that does,
        // after the rebase would leave a branch that looks up to date.
        self.ticket.recheck = Owed::Due;
        self.save()?;
        let report = self.turn(&self.worker()?, &prompt, Session::Ticket).await?;
        // Only a turn that ran counts: one that failed, as at a usage limit, did
        // not try the rebase.
        self.ticket.rebase_turns += 1;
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
        let branch = self.remote_branch()?;
        self.ticket.lease = self
            .svc
            .workspace
            .pushed(&self.worktree()?, &branch)
            .await?;
        self.save()
    }

    /// Put the branch's history in order before it is pushed: a rebase or
    /// merge left half done goes back to the agent, and is aborted when the
    /// agent does not finish it; merge commits are rebased away, by the
    /// daemon when that applies cleanly and by the agent otherwise. Blocks
    /// only when the agent leaves merge commits after its turn.
    pub(super) async fn repair_history(&mut self) -> Result<()> {
        Box::pin(self.finish_unfinished()).await?;
        // The agent can have rebased the branch in its turn.
        self.remember_parent_tip().await?;
        let worktree = self.worktree()?;
        let base = self.base_ref()?;
        // Count from the fork point when one is in force: the branch then
        // still sits on an old integration commit, whose merges are the
        // parents', not the ticket's.
        let fork = self.fork_below(&worktree, &base).await?;
        if self.merges(fork.as_deref()).await? == 0 {
            return Ok(());
        }
        self.remember_lease().await?;
        if self
            .rebase_or_onto(&worktree, &base, fork.as_deref())
            .await?
        {
            self.remember_parent_tip().await?;
            self.log(&format!("rebased the merge commits away onto {base}"));
            self.event("BRANCH_REBASED", &json!({ "onto": base, "by": "amaru" }))?;
            return Ok(());
        }
        Box::pin(self.merges_turn(&base, fork.as_deref())).await
    }

    /// The merge commits did not rebase cleanly: the agent gets a turn to
    /// rebase them away, and the ticket blocks when some are left.
    async fn merges_turn(&mut self, base: &str, fork: Option<&str>) -> Result<()> {
        let problem = "it has merge commits, and they do not rebase cleanly".to_owned();
        let command = self.rebase_command(base, fork).await?;
        let fix = format!(
            "rebase it onto `{base}` with `{command}`, resolving the conflicts, so that only your own commits sit on top of `{base}`"
        );
        Box::pin(self.repair_turn(&problem, &fix)).await?;
        let worktree = self.worktree()?;
        let fork = self.fork_point_for(&worktree, base).await?;
        let merges = self.merges(fork.as_deref()).await?;
        if merges > 0 {
            // Says what is the case, not what to do: see `block_comment`.
            return Err(blocked(format!(
                "the branch still has {merges} merge commit(s): it needs a rebase onto {base}, not a merge"
            )));
        }
        Ok(())
    }

    /// A rebase or merge the agent left half done: the agent gets a turn to
    /// finish it, and the daemon aborts what is still unfinished after it.
    pub(super) async fn finish_unfinished(&mut self) -> Result<()> {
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

    /// Merge commits of the branch's own: since the fork point, when one is
    /// in force, else since the base.
    async fn merges(&self, fork: Option<&str>) -> Result<u64> {
        let since = match fork {
            Some(fork) => fork.to_owned(),
            None => self.base_ref()?,
        };
        self.svc.workspace.merges(&self.worktree()?, &since).await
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
        let prompt = self.fresh_prompt(prompt).await?;
        let report = self.turn(&self.worker()?, &prompt, Session::Ticket).await?;
        self.accept(report).await.map(|_| ())
    }
}
