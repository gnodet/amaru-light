//! The base of an adopted pull request. The ticket keeps the base the pull
//! request has on the forge, not the project's, and follows it when it
//! changes. When that base is the branch of another ticket's pull request,
//! the ticket is stacked on it (see `stack`), so its branch follows its
//! parent's until that one merges.

use super::{Job, Services};
use crate::{
    forge::PullRequest,
    settings::ProjectSettings,
    ticket::{Origin, Ticket},
    worktree::kept_base,
};
use anyhow::{Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};

/// The base branch of a pull request, and the number of the ticket whose own
/// pull request has that branch, if any.
struct Base {
    branch: String,
    parent: Option<u64>,
}

/// The base `ticket` has to move to so that it matches `pr`; None when it is
/// there already. One that is not known, or that Amaru itself is changing
/// (`Ticket::retarget_pending`), is left alone. A takeover follows the pull
/// request it replaces until it has its own, but not back to the branch of a
/// merged parent, which it left already.
fn wanted(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    pr: &PullRequest,
) -> Result<Option<Base>> {
    if ticket.origin != Origin::Adopted
        || pr.base_ref.is_empty()
        || ticket.retarget_pending.is_some()
    {
        return Ok(None);
    }
    let branch = pr.base_ref.clone();
    let same = ticket.base.as_ref() == Some(&branch);
    let replaced = ticket.impl_data().and_then(|d| d.supersedes);
    if !same && replaced == Some(pr.number) && left_merged_parent(svc, ticket, &branch)? {
        return Ok(None);
    }
    let parent = if branch == project.base_branch {
        None
    } else {
        let push_repo = project.fork.as_deref().unwrap_or(&project.repo);
        svc.store
            .branch_owner(&project.repo, &branch, push_repo)?
            .filter(|t| t.id != ticket.id)
            .map(|t| t.number)
    };
    // A parent the ticket has is not taken from it here: one that merged is
    // dropped by the rebase, which needs to know it.
    let settled = same && (parent.is_none() || ticket.is_stacked());
    Ok((!settled).then_some(Base { branch, parent }))
}

/// Whether the ticket's last change of base took it off `branch` because the
/// parent there merged.
fn left_merged_parent(svc: &Services, ticket: &Ticket, branch: &str) -> Result<bool> {
    let last = svc.store.last_event(ticket.id, "RETARGETED")?;
    Ok(last.is_some_and(|e| e.payload["merged"].is_array() && e.payload["from"] == branch))
}

fn sit_on(ticket: &mut Ticket, base: Base) {
    ticket.unstack();
    if let Some(parent) = base.parent {
        ticket.stacked_on = vec![parent];
        ticket.stacked_branches = vec![base.branch.clone()];
    }
    ticket.base = Some(base.branch);
}

/// Give a ticket the base of `pr`, which it adopts. One that has a worktree
/// already, as on a retry, follows the base with a rebase (`follow_base`).
pub(super) fn take_base(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &mut Ticket,
    pr: &PullRequest,
) -> Result<()> {
    if live_worktree(ticket).is_none()
        && let Some(base) = wanted(svc, project, ticket, pr)?
    {
        sit_on(ticket, base);
    }
    Ok(())
}

fn live_worktree(ticket: &Ticket) -> Option<PathBuf> {
    ticket.worktree.clone().filter(|w| w.exists())
}

/// Follow the base of the adopted pull request `pr` when it changed since the
/// ticket last saw it: a person changed it, or GitHub did, as when the pull
/// request below merged and its branch was deleted. Also stacks the ticket on
/// one that was claimed after it. True when the branch has to be rebased,
/// also when a restart came between recording that and doing it. Runs
/// git, and no forge call.
pub(super) async fn follow_base(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &mut Ticket,
    pr: &PullRequest,
) -> Result<bool> {
    if ticket.origin != Origin::Adopted {
        return Ok(false);
    }
    // The last tip seen of the base tells where the pull request's own commits
    // begin when the branch is gone by the time the base changes.
    if let Some(base) = ticket.foreign_base(&project.base_branch) {
        svc.workspace.keep_base(&project.repo, base).await?;
    }
    if ticket.retarget_pending.is_some() && ticket.base.as_ref() == Some(&pr.base_ref) {
        // Someone else moved it where Amaru could not.
        ticket.retarget_pending = None;
        svc.store.save(ticket)?;
    }
    let Some(base) = wanted(svc, project, ticket, pr)? else {
        return Ok(ticket.fork_point.is_some() && ticket.rebase_given_up_at.is_none());
    };
    let mut moved = Box::new(ticket.clone());
    sit_on(&mut moved, base);
    let owed = match live_worktree(ticket) {
        Some(worktree) => settle_fork(svc, project, ticket, &mut moved, &worktree).await?,
        // Its base is fetched when the worktree is made.
        None => false,
    };
    record_move(svc, ticket, *moved, pr.number)?;
    Ok(owed)
}

/// Save `moved`, which is `ticket` on the new base of pull request `number`.
fn record_move(svc: &Services, ticket: &mut Ticket, mut moved: Ticket, number: u64) -> Result<()> {
    moved.rebase_turns = 0;
    moved.rebase_given_up_at = None;
    let event = json!({
        "from": ticket.base, "to": moved.base, "stacked_on": moved.stacked_on,
        "because": format!("the base of pull request #{} changed", number),
    });
    svc.store.save(&mut moved)?;
    svc.store.event(moved.id, "RETARGETED", &event)?;
    *ticket = moved;
    Ok(())
}

/// Record the branch that the merged `pr` of an adopted ticket went into, which
/// a person can have changed since the last poll: the tickets stacked on this
/// one go there too. The merge saves it.
pub(super) fn take_landing(ticket: &mut Ticket, pr: &PullRequest) {
    if ticket.origin != Origin::Adopted
        || pr.base_ref.is_empty()
        || ticket.base.as_ref() == Some(&pr.base_ref)
    {
        return;
    }
    ticket.unstack();
    ticket.base = Some(pr.base_ref.clone());
}

/// Fetch the base `moved` has, and keep where the branch left the base of
/// `before` as its fork point when the new one lacks that commit, so that the
/// rebase replays only the pull request's own commits. True when there is
/// something to rebase.
async fn settle_fork(
    svc: &Services,
    project: &ProjectSettings,
    before: &Ticket,
    moved: &mut Ticket,
    worktree: &Path,
) -> Result<bool> {
    let ws = &svc.workspace;
    let base_ref = |t: &Ticket| {
        t.base_ref(&project.base_branch)
            .context("ticket has no base")
    };
    // Before the fetch, which can move the same ref.
    let old = ws.merge_base(worktree, "HEAD", &base_ref(before)?).await;
    let old = old
        .inspect_err(|e| {
            let name = before.reference();
            crate::scheduler::log(&format!(
                "{name}: cannot tell where the branch began: {e:#}"
            ));
        })
        .ok();
    match moved.foreign_base(&project.base_branch) {
        Some(branch) => drop(ws.fetch_base(&project.repo, branch).await?),
        None => ws.fetch_upstream(&project.repo).await?,
    }
    let new_ref = base_ref(moved)?;
    let new = ws.merge_base(worktree, "HEAD", &new_ref).await?;
    if let Some(old) = old
        && moved.fork_point.is_none()
        && !ws.is_ancestor(worktree, &old, &new).await?
    {
        moved.fork_point = Some(old);
    }
    Ok(moved.fork_point.is_some() || !ws.contains(worktree, &new_ref).await?)
}

impl Job<'_> {
    /// Follow the base of the adopted pull request before the branch is
    /// compared with it and rebased. One forge call per publish of an
    /// adopted ticket.
    pub(super) async fn follow_pr_base(&mut self) -> Result<()> {
        let adopted = self.ticket.origin == Origin::Adopted;
        let Some(own) = self.ticket.pr().filter(|_| adopted) else {
            return Ok(());
        };
        let pr = self.svc.forge.pr(&own.repo, own.number).await?;
        if pr.open {
            follow_base(self.svc, self.project, &mut self.ticket, &pr).await?;
        }
        self.settle_on_followed_base().await
    }

    /// Rebase onto a base that changed before the branch is compared with it:
    /// the commits of the old base would count as the ticket's own. When they
    /// conflict, `freshen` has the agent rebase later; until then their files
    /// are not the agent's to explain or to take out.
    async fn settle_on_followed_base(&mut self) -> Result<()> {
        if self.ticket.fork_point.is_none() {
            return Ok(());
        }
        self.settle_on_base().await?;
        if self.ticket.fork_point.is_some() {
            let (worktree, base) = (self.worktree()?, self.base_ref()?);
            let files = self.svc.workspace.changed(&worktree, &base).await?;
            self.remember_files(&files);
        }
        Ok(())
    }

    /// Fetch the base of an adopted pull request that is not the project's.
    pub(super) async fn fetch_foreign_base(&self) -> Result<()> {
        match self.ticket.foreign_base(&self.project.base_branch) {
            Some(base) => self.fetch_or_kept(base).await,
            None => Ok(()),
        }
    }

    /// Fetch `base`, which is not the project's, into its `kept_base`. When
    /// that fails, the last tip seen of it has to do: the branch may have been
    /// merged and deleted, and the next publish follows the pull request to its
    /// new base.
    pub(super) async fn fetch_or_kept(&self, base: &str) -> Result<()> {
        let ws = &self.svc.workspace;
        let Err(e) = ws.fetch_base(&self.project.repo, base).await else {
            return Ok(());
        };
        let mirror = ws.mirror(&self.project.repo);
        if ws.resolve(&mirror, &kept_base(base)).await.is_err() {
            return Err(e);
        }
        self.log(&format!(
            "cannot fetch {base}, using what was seen last: {e:#}"
        ));
        Ok(())
    }

    /// The branch the ticket's work goes to once its parents merged: the
    /// project's base, or for an adopted pull request the branch its parent
    /// merged into, which can be another one, such as a release branch.
    pub(super) fn landing_base(&self) -> Result<String> {
        let project = self.project.base_branch.clone();
        if self.ticket.origin != Origin::Adopted {
            return Ok(project);
        }
        let (store, repo) = (&self.svc.store, &self.ticket.repo);
        let mut landing = None;
        let mut below = self.ticket.clone();
        // The parent can have merged into its own parent, which merged since.
        // Only a recorded parent counts: any other branch, such as a release
        // branch, can outlive a merge.
        for _ in 0..MAX_DEPTH {
            let (Some(&number), Some(branch)) = (below.stacked_on.first(), &below.base) else {
                break;
            };
            let Some(parent) = store.merged_parent(repo, number, branch)? else {
                break;
            };
            // The branch the daemon built for several parents is not one to
            // stay on.
            if parent.on_integration() {
                return Ok(project);
            }
            landing.clone_from(&parent.base);
            below = parent;
        }
        Ok(landing.unwrap_or(project))
    }
}

/// How many merged pull requests below an adopted one are followed.
const MAX_DEPTH: usize = 20;
