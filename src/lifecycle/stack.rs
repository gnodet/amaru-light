//! Stacking a ticket on the tickets it depends on. One parent: the ticket's
//! branch starts from the parent's and its pull request targets it. Several:
//! the daemon builds an integration branch, the ticket's branch with `-base`
//! appended, from the project's base and each parent's branch merged in, in
//! the order of the dependencies, and stacks the ticket on that. The
//! integration branch is the daemon's alone: always rebuilt from scratch and
//! force-pushed, never merged into, since parents are rebased and
//! squash-merged.

use super::{Job, Services, blocked};
use crate::{
    forge::Target,
    settings::ProjectSettings,
    ticket::{BranchName, Integration, Origin, StackConflict, Ticket},
    worktree::Merged,
};
use anyhow::Result;
use serde_json::json;

/// The dependencies of `blocked_by` that are tickets of the project with a
/// pull request to stack on, as their issue number and branch, in order.
/// Dependencies are looked up with the project's own kind of issue; one whose
/// pull request is not a ticket only lifts the wait (`waiting_for`).
pub(super) fn stackable_parents(
    svc: &Services,
    project: &ProjectSettings,
    blocked_by: &[u64],
) -> Result<Vec<(u64, String)>> {
    let mut parents: Vec<(u64, String)> = Vec::new();
    for &dependency in blocked_by {
        if parents.iter().any(|(n, _)| *n == dependency) {
            continue;
        }
        let parent =
            svc.store
                .open_ticket(&project.repo, &project.provider().kind(), dependency)?;
        if let Some(branch) = parent.filter(Ticket::has_pr).and_then(|p| p.branch) {
            parents.push((dependency, branch));
        }
    }
    Ok(parents)
}

/// The repository the ticket's branches, and so its parents' and its
/// integration branch, are pushed to: the project's push repository. Not for
/// an adopted pull request (`fetch_parent`), which never has an integration
/// branch.
fn project_target(project: &ProjectSettings) -> Target {
    Target {
        upstream: project.repo.clone(),
        fork: project.fork.clone(),
    }
}

/// Fetch the branch of a parent of the stacked `ticket` and give back the ref
/// to read it by. The base of an adopted pull request is a branch of the
/// upstream itself; that of the others is one the daemon pushed. Not from the
/// shared clone's `origin`, which a babysit may point at a contributor's
/// repository.
pub(super) async fn fetch_parent(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    branch: &str,
) -> Result<String> {
    if ticket.origin == Origin::Adopted {
        svc.workspace.fetch_base(&project.repo, branch).await
    } else {
        let target = project_target(project);
        svc.workspace.fetch_ref(&target, branch).await
    }
}

/// Fetch each of `branches` from the push repository and return their tips
/// as commit ids, in order.
async fn fetch_tips(svc: &Services, target: &Target, branches: &[String]) -> Result<Vec<String>> {
    let mirror = svc.workspace.mirror(&target.upstream);
    let mut tips = Vec::with_capacity(branches.len());
    for branch in branches {
        let tracking = svc.workspace.fetch_ref(target, branch).await?;
        tips.push(svc.workspace.resolve(&mirror, &tracking).await?);
    }
    Ok(tips)
}

/// Whether a ticket that waits because its parents conflict should go on
/// waiting: its parents are the same, and none of their branches moved since
/// the merge failed. Git only, no forge call. A failed fetch reads as moved,
/// so that the ticket tries again and says what went wrong.
pub async fn stack_conflict_holds(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    blocked_by: &[u64],
) -> Result<bool> {
    let Some(conflict) = &ticket.stack_conflict else {
        return Ok(false);
    };
    let parents = stackable_parents(svc, project, blocked_by)?;
    let same = parents
        .iter()
        .map(|(n, _)| *n)
        .eq(ticket.stacked_on.iter().copied())
        && parents
            .iter()
            .map(|(_, b)| b)
            .eq(ticket.stacked_branches.iter());
    if !same {
        return Ok(false);
    }
    let target = project_target(project);
    match fetch_tips(svc, &target, &ticket.stacked_branches).await {
        Ok(tips) => Ok(tips == conflict.tips),
        Err(e) => {
            crate::scheduler::log(&format!(
                "{}: cannot fetch the parents' branches: {e:#}",
                ticket.reference()
            ));
            Ok(false)
        }
    }
}

/// How a person reads a conflict between parents, or with the base.
fn conflict_text(project: &ProjectSettings, conflict: &StackConflict) -> String {
    let name = |n: &u64| project.issue_name(*n);
    match conflict.parents.as_slice() {
        [a, b] => format!(
            "the pull requests for {} and {}, which this issue depends on, conflict with each other",
            name(a),
            name(b)
        ),
        [a] => format!(
            "the pull request for {}, which this issue depends on, conflicts with {}",
            name(a),
            project.base_branch
        ),
        _ => "the pull requests this issue depends on conflict with each other".to_owned(),
    }
}

impl Job<'_> {
    /// Stack the ticket on `parents`: on the one parent's branch, or on an
    /// integration branch built from several. When the parents conflict, the
    /// reason the ticket waits; it is tried again once one of them moves.
    pub(super) async fn stack_on(&mut self, parents: Vec<(u64, String)>) -> Result<Option<String>> {
        let several = parents.len() > 1;
        (self.ticket.stacked_on, self.ticket.stacked_branches) = parents.into_iter().unzip();
        if !several {
            self.ticket.base = self.ticket.stacked_branches.first().cloned();
            return Ok(None);
        }
        self.ticket.base = self.ticket.integration_branch();
        self.ensure_fork().await?;
        self.svc.workspace.sync(&self.target()).await?;
        let tips = fetch_tips(self.svc, &self.target(), &self.ticket.stacked_branches).await?;
        let Some(conflict) = self.build_integration(tips).await? else {
            return Ok(None);
        };
        let reason = format!(
            "waiting: {}; it starts again once one of them changes",
            conflict_text(self.project, &conflict)
        );
        self.record_conflict(conflict);
        Ok(Some(reason))
    }

    /// Merge the parents' `tips` onto the project's base and force-push the
    /// result to the integration branch. None when it was built; the
    /// conflicting parents otherwise, with nothing pushed.
    async fn build_integration(&mut self, tips: Vec<String>) -> Result<Option<StackConflict>> {
        let target = self.target();
        let base = format!("upstream/{}", self.project.base_branch);
        let branches = self.ticket.stacked_branches.iter().cloned();
        let pairs: Vec<(String, String)> = branches.zip(tips.iter().cloned()).collect();
        let merged = self.svc.workspace.merge_parents(&target, &base, &pairs);
        match merged.await? {
            Merged::Built(tip) => {
                let branch = self.integration_branch()?;
                self.svc
                    .workspace
                    .push_integration(&target, &tip, &branch)
                    .await?;
                let parents = self.ticket.stacked_on.clone();
                self.ticket.integration = Some(Box::new(Integration {
                    tip,
                    parents,
                    failures: 0,
                }));
                self.ticket.stack_conflict = None;
                Ok(None)
            }
            Merged::Conflict(indexes) => {
                let on = &self.ticket.stacked_on;
                let parents = indexes.iter().filter_map(|&i| on.get(i).copied()).collect();
                Ok(Some(StackConflict { parents, tips }))
            }
        }
    }

    fn integration_branch(&self) -> Result<String> {
        self.ticket
            .integration_branch()
            .ok_or_else(|| anyhow::anyhow!("ticket has no branch"))
    }

    /// Remember the conflict, with an event naming the parents and their tips.
    fn record_conflict(&mut self, conflict: StackConflict) {
        let text = conflict_text(self.project, &conflict);
        self.log(&text);
        self.note_event(
            "STACK_CONFLICT",
            &json!({ "parents": conflict.parents, "tips": conflict.tips, "reason": text }),
        );
        self.ticket.stack_conflict = Some(Box::new(conflict));
    }

    /// Before a ticket on an integration branch is freshened: rebuild the
    /// branch when a parent moved or merged since it was built, and keep its
    /// old tip as the fork point, so the `--onto` rebase replays only the
    /// ticket's own commits. When the parents now conflict, the branch stays
    /// where it is and the conflict is recorded; the rebuild is not tried
    /// again until one of them moves, and no agent turn is spent on it.
    pub(super) async fn refresh_integration(&mut self) -> Result<()> {
        if !self.ticket.on_integration() || !self.ticket.is_stacked() {
            return Ok(());
        }
        let target = self.target();
        self.svc.workspace.sync(&target).await?;
        let tips = fetch_tips(self.svc, &target, &self.ticket.stacked_branches).await?;
        if !self.integration_stale(&tips).await? || self.same_conflict(&tips) {
            return Ok(());
        }
        let worktree = self.worktree()?;
        let old = self.ticket.integration.as_ref().map(|i| i.tip.clone());
        let fork = match old {
            Some(old) if self.svc.workspace.contains(&worktree, &old).await? => Some(old),
            _ => None,
        };
        match self.build_integration(tips).await? {
            None => self.rebuilt(fork)?,
            Some(conflict) => self.record_conflict(conflict),
        }
        self.save()
    }

    /// The integration branch was rebuilt: the branch is to be rebased
    /// `--onto` its new tip from `fork`, the old one.
    fn rebuilt(&mut self, fork: Option<String>) -> Result<()> {
        if fork.is_some() {
            self.ticket.fork_point = fork;
        }
        let integration = self.ticket.integration.clone().unwrap_or_default();
        self.log(&format!(
            "rebuilt the integration branch at {}",
            integration.tip
        ));
        self.event(
            "INTEGRATION_REBUILT",
            &json!({ "tip": integration.tip, "parents": integration.parents }),
        )
    }

    /// Whether the conflict recorded last is for these very parent tips.
    fn same_conflict(&self, tips: &[String]) -> bool {
        self.ticket
            .stack_conflict
            .as_ref()
            .is_some_and(|c| c.tips == tips)
    }

    /// Whether the integration branch must be rebuilt: it was built from
    /// other parents (one merged since), a parent's tip is not in it, or it
    /// is gone from the push repository or from the clone.
    async fn integration_stale(&self, tips: &[String]) -> Result<bool> {
        let Some(integration) = &self.ticket.integration else {
            return Ok(true);
        };
        if integration.parents != self.ticket.stacked_on {
            return Ok(true);
        }
        let ws = &self.svc.workspace;
        let mirror = ws.mirror(&self.project.repo);
        // A clone made again since the last build does not have the old
        // integration commit: rebuild rather than compare with nothing.
        if !ws.has_commit(&mirror, &integration.tip).await? {
            return Ok(true);
        }
        for tip in tips {
            if !ws.is_ancestor(&mirror, tip, &integration.tip).await? {
                return Ok(true);
            }
        }
        let branch = self.integration_branch()?;
        match ws.fetch_ref(&self.target(), &branch).await {
            Ok(_) => Ok(false),
            Err(e) => {
                // Rebuilding is safe whatever the cause: the branch is the
                // daemon's alone and is always force-pushed from scratch.
                self.log(&format!("cannot fetch {branch}, rebuilding it: {e:#}"));
                Ok(true)
            }
        }
    }

    /// Build the integration branch again before the worktree is made from
    /// it, for a ticket that comes back from a terminal state (guidance, a
    /// retry): the branch was deleted when the ticket ended, or is gone for
    /// another reason. Parents that merged meanwhile leave the list; with
    /// none left the ticket goes on from the project's base. Parents that now conflict block the ticket,
    /// since a worktree cannot be made without its base.
    pub(super) async fn restore_integration(&mut self) -> Result<()> {
        // The branch the ticket's commits sit on, still in its local branch:
        // the fork point for the `--onto` rebase onto the new base, when no
        // other is in force.
        if self.ticket.fork_point.is_none() {
            self.ticket.fork_point = self.ticket.integration.as_ref().map(|i| i.tip.clone());
        }
        let split = self.merged_parents()?;
        (self.ticket.stacked_on, self.ticket.stacked_branches) = (split.numbers, split.branches);
        if !self.ticket.is_stacked() {
            return self.unstack_onto_base(&split.merged).await;
        }
        self.ensure_fork().await?;
        let target = self.target();
        self.svc.workspace.sync(&target).await?;
        let tips = fetch_tips(self.svc, &target, &self.ticket.stacked_branches).await?;
        if let Some(conflict) = self.build_integration(tips).await? {
            let text = conflict_text(self.project, &conflict);
            self.record_conflict(conflict);
            self.save()?;
            return Err(blocked(format!(
                "cannot build the integration branch again: {text}"
            )));
        }
        self.rebuilt(None)?;
        self.save()
    }

    /// Every parent of a ticket without a worktree merged: it goes on from
    /// the project's base, from the fork point it kept, and its pull request
    /// moves there too.
    async fn unstack_onto_base(&mut self, merged: &[u64]) -> Result<()> {
        let base = self.project.base_branch.clone();
        let old = self.ticket.base.replace(base.clone());
        self.ticket.unstack();
        self.ticket.rebase_turns = 0;
        self.ticket.retarget_pending = self.pending_retarget(old.clone());
        let because = format!("{} merged", super::history::names(merged));
        self.log(&format!("{because}: retargeted to {base}"));
        self.event(
            "RETARGETED",
            &json!({ "from": old, "to": base, "because": because }),
        )?;
        self.save()?;
        self.retarget_pr(&base).await
    }

    /// The pull request still has `old` as its base on the forge until the
    /// retarget goes through (`Ticket::retarget_pending`), so that branch
    /// stays on the remote. None when there is no pull request to move: none
    /// yet, only the one a takeover replaces, or in a fork project one that
    /// targets the base already, as all but an adopted one do.
    pub(super) fn pending_retarget(&self, old: Option<String>) -> Option<Box<BranchName>> {
        let t = &self.ticket;
        let own = t.has_pr() && t.pr() != t.superseded_pr();
        let on_parent = self.project.fork.is_none() || t.origin == Origin::Adopted;
        old.filter(|_| own && on_parent).map(BranchName::boxed)
    }

    /// The forge refused to retarget the pull request when the last parent
    /// merged, so the integration branch had to stay: try again while the
    /// retarget is pending (`poll_review` does too), and delete the branch
    /// once the pull request no longer targets it. One forge call per
    /// publish, and only while it is pending.
    pub(super) async fn finish_retarget(&mut self) -> Result<()> {
        if self.ticket.is_stacked() || self.ticket.integration.is_none() {
            return Ok(());
        }
        let base = self.project.base_branch.clone();
        self.retarget_pr(&base).await?;
        if self.ticket.retarget_pending.is_some() {
            return Ok(());
        }
        let branch = self.integration_branch()?;
        if self.delete_integration(&branch).await {
            self.ticket.integration = None;
            self.save()?;
        }
        Ok(())
    }

    /// Delete the integration branch on the push repository; false, logged,
    /// when it could not be, so that the caller keeps `integration` and the
    /// ticket's end tries again.
    pub(super) async fn delete_integration(&self, branch: &str) -> bool {
        match self
            .svc
            .workspace
            .delete_remote_branch(&self.target(), branch)
            .await
        {
            Ok(()) => true,
            Err(e) => {
                self.log(&format!(
                    "cannot delete the integration branch {branch}: {e:#}"
                ));
                false
            }
        }
    }
}

/// Delete the integration branch of a ticket cancelled with its pull request
/// left open, unless that pull request targets it: deleting a pull request's
/// base makes GitHub close it, and cancelling leaves it open on purpose, as
/// `Store::branch_in_use` keeps a cancelled ticket's parent branch. A fork
/// project's pull request targets the base branch, so its integration
/// branch, in the fork, always goes. True when the ticket changed.
pub async fn drop_unused_integration(svc: &Services, ticket: &mut Ticket) -> bool {
    let in_fork = svc
        .settings
        .project(&ticket.repo)
        .is_some_and(|p| p.fork.is_some());
    if ticket.has_pr() && !in_fork && ticket.on_integration() {
        return false;
    }
    drop_integration(svc, ticket).await
}

/// How many times deleting an ended ticket's integration branch is tried in
/// all, the first at the ticket's end and the rest one per poll, before the
/// branch is left.
pub const MAX_DELETE_ATTEMPTS: u8 = 3;

/// Delete the integration branch of a ticket whose work is over, if the
/// daemon pushed one (`Ticket::integration`). True when the ticket changed,
/// for the caller to save. Once deleted, `integration` is cleared and its tip
/// kept as the fork point, so that a ticket reopened later builds the branch
/// again and rebases only its own commits onto it. A failure is logged and
/// counted (`Integration::failures`), for [`delete_owed_integrations`] to try
/// again. A plain git push, no forge call. Never rebuilds or pushes the
/// ticket's own branch.
pub async fn drop_integration(svc: &Services, ticket: &mut Ticket) -> bool {
    let Some(integration) = ticket.integration.clone() else {
        return false;
    };
    let (Some(project), Some(branch)) = (
        svc.settings.project(&ticket.repo),
        ticket.integration_branch(),
    ) else {
        return false;
    };
    let target = project_target(project);
    if let Err(e) = svc.workspace.delete_remote_branch(&target, &branch).await {
        count_failure(ticket, &branch, &e);
        return true;
    }
    ticket.integration = None;
    if ticket.on_integration() && ticket.fork_point.is_none() {
        ticket.fork_point = Some(integration.tip);
    }
    true
}

/// Log a failed delete of `branch` and count it on the ticket's integration.
fn count_failure(ticket: &mut Ticket, branch: &str, e: &anyhow::Error) {
    let reference = ticket.reference();
    let Some(integration) = ticket.integration.as_mut() else {
        return;
    };
    integration.failures = integration.failures.saturating_add(1);
    let then = if integration.failures < MAX_DELETE_ATTEMPTS {
        "will retry"
    } else {
        "giving up"
    };
    crate::scheduler::log(&format!(
        "{reference}: cannot delete the integration branch {branch} ({then}): {e:#}"
    ));
}

/// Try again to delete the integration branches that ended tickets could not
/// delete, up to [`MAX_DELETE_ATTEMPTS`] in all. Run on every poll: it reads
/// the store, and runs one git push per such branch, no forge call. Tickets
/// with a job running are left to it.
pub async fn delete_owed_integrations(svc: &Services, running: &[i64]) -> Result<()> {
    for mut ticket in svc.store.integrations_to_delete()? {
        let given_up = ticket
            .integration
            .as_ref()
            .is_some_and(|i| i.failures >= MAX_DELETE_ATTEMPTS);
        if given_up || running.contains(&ticket.id) {
            continue;
        }
        if drop_integration(svc, &mut ticket).await {
            // One ticket that cannot be saved (it changed since it was read)
            // must not stop the others: it is tried on the next poll.
            crate::scheduler::log_err(
                svc.store.save(&mut ticket),
                &format!("{}: cannot save the ticket", ticket.reference()),
            );
        }
    }
    Ok(())
}
