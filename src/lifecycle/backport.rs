//! Backports: the change of a merged pull request on a maintenance branch, in a
//! pull request of its own. Amaru picks the commits itself, and only a conflict
//! needs an agent.

use super::{
    Job, blocked,
    context::{MAX_DIFF_BYTES, fresh_dir, write_diff},
};
use crate::{
    forge::MAX_PULL_COMMITS,
    settings::GuardInput,
    ticket::{ForgeItem, State},
    worktree::{Change, Picked, Workspace},
};
use anyhow::{Context, Result};
use serde_json::json;
use std::path::Path;

/// The most of the backported change that the agent's context gets.
const MAX_SOURCE_DIFF_BYTES: usize = 200_000;

/// What the cherry-pick step did.
#[derive(Debug)]
pub(super) enum Backported {
    /// The change is on the branch.
    Clean,
    /// The branch had the whole change already.
    Nothing,
    /// The change is not on the branch: `command` picks it, and stops on
    /// conflicts in `files`.
    Conflicts { command: String, files: Vec<String> },
}

impl Job<'_> {
    /// Read the merged pull request and pick the branches.
    pub(super) async fn prepare_backport(&mut self) -> Result<State> {
        let onto = self.onto()?.to_owned();
        let ForgeItem { repo, number, .. } = self.merged_pull()?;
        let pull = self.svc.forge.pull(&repo, number).await?;
        if pull.merged.is_none() {
            return Err(blocked(format!("#{number} is not merged")));
        }
        if pull.base_ref == onto {
            return Err(blocked(format!("#{number} merged into `{onto}` itself")));
        }
        self.ticket.title = pull.title;
        self.ticket.body = pull.body;
        let prefix = &self.project.branch_prefix;
        self.ticket.branch = Some(format!("{prefix}backport-{number}-to-{onto}"));
        let labels = self.project.backport.labels_for(&pull.labels, &onto);
        self.ticket.base = Some(onto);
        self.start_mapped(&labels)?;
        Ok(State::Preparing)
    }

    /// The merged pull request the ticket backports: its own forge item.
    fn merged_pull(&self) -> Result<ForgeItem> {
        self.ticket
            .forge_item()
            .context("the ticket has no pull request to backport")
    }

    fn onto(&self) -> Result<&str> {
        self.ticket
            .backport_to()
            .context("the ticket has no branch to backport to")
    }

    /// Stop a backport to a branch that the synced clone at `mirror` does not
    /// have.
    pub(super) async fn require_target_branch(&self, mirror: &Path) -> Result<()> {
        let Some(onto) = self.ticket.backport_to() else {
            return Ok(());
        };
        let rev = format!("refs/remotes/{}", self.base_ref()?);
        if self.svc.workspace.resolve(mirror, &rev).await.is_ok() {
            return Ok(());
        }
        let repo = &self.ticket.repo;
        Err(blocked(format!("{repo} has no branch `{onto}`")))
    }

    /// What the pull request put on its base branch. Two requests, which GitHub
    /// answers from its cache as long as nobody touches the pull request.
    async fn change_to_backport(&self) -> Result<Change> {
        let ForgeItem { repo, number, .. } = self.merged_pull()?;
        let repo = &repo;
        let pull = self.svc.forge.pull(repo, number).await?;
        let merged = pull
            .merged
            .ok_or_else(|| blocked(format!("#{number} is not merged")))?;
        let own = self.svc.forge.pull_commits(repo, number).await?;
        if own.len() >= MAX_PULL_COMMITS {
            return Err(blocked(format!(
                "#{number} has {MAX_PULL_COMMITS} commits or more, which GitHub does not list: \
                 backport it by hand"
            )));
        }
        let (ws, worktree) = (&self.svc.workspace, self.worktree()?);
        let commit = format!("{}^{{commit}}", merged.commit);
        if ws.resolve(&worktree, &commit).await.is_err() {
            return Err(blocked(format!(
                "the branches of {repo} do not have commit {}, which merged #{number}",
                merged.commit
            )));
        }
        ws.merged_change(&worktree, &merged.commit, &own)
            .await
            .map_err(|e| blocked(format!("cannot tell what #{number} changed: {e:#}")))
    }

    /// Put the change on the ticket's branch, unless it conflicts: the branch is
    /// then as it was, for an agent to pick the change and adapt it.
    pub(super) async fn cherry_pick(&mut self) -> Result<Backported> {
        let (worktree, base) = (self.worktree()?, self.base_ref()?);
        let change = self.change_to_backport().await?;
        let ws = &self.svc.workspace;
        // A run that starts over keeps what an earlier one did.
        let left = ws.left_to_pick(&worktree, &base, &change).await?;
        let picked = ws.pick(&worktree, &left).await?;
        let command = left.command();
        let details = match &picked {
            Picked::Clean => json!({ "command": command }),
            Picked::Conflicts(files) => json!({ "command": command, "conflicts": files }),
        };
        self.event("CHERRY_PICKED", &details)?;
        if let Picked::Conflicts(files) = picked {
            return Ok(Backported::Conflicts { command, files });
        }
        if !self.has_commits().await? {
            return Ok(Backported::Nothing);
        }
        self.took_over(ws, &worktree, &base).await?;
        Ok(Backported::Clean)
    }

    /// The branch holds the change as it merged: no agent has to say which files
    /// belong to it, or what it does.
    async fn took_over(&mut self, ws: &Workspace, worktree: &Path, base: &str) -> Result<()> {
        self.ticket.scope.files = ws.changed(worktree, base).await?;
        self.ticket.complete = true;
        self.ticket.summary = Some(format!(
            "Cherry-picked #{} onto `{}` without conflicts.",
            self.ticket.number,
            self.onto()?
        ));
        self.save()
    }

    /// Write what the agent needs to know of the merged pull request, which the
    /// guard screens first: what it says, what it changed, and how the branch it
    /// merged into differs from the ticket's in the files it touches.
    pub(super) async fn write_backport_files(&mut self) -> Result<()> {
        let text = format!("{}\n\n{}", self.ticket.title, self.ticket.body);
        self.screen_or_block(GuardInput::Review, "the pull request", &text)
            .await?;
        let (worktree, base) = (self.worktree()?, self.base_ref()?);
        let change = self.change_to_backport().await?;
        let ws = &self.svc.workspace;
        let range = format!("{}..{}", change.before, change.after);
        let diff = ws.diff_of(&worktree, &range, MAX_SOURCE_DIFF_BYTES).await?;
        let differs = ws
            .differs(&worktree, &base, &change, MAX_DIFF_BYTES)
            .await?;
        // Where the context goes: the worktree, or for a host the daemon's
        // copy that is sent to it.
        let dir = fresh_dir(&self.context_root()?)?;
        self.write_source_pull(&dir, &change)?;
        let title = format!("`git diff {range}`");
        self.context_diff(
            &dir,
            "source-diff.md",
            (&title, MAX_SOURCE_DIFF_BYTES),
            diff,
        )?;
        let title = format!("`git diff {base} {}`", change.before);
        let limit = MAX_DIFF_BYTES;
        self.context_diff(&dir, "branch-differences.md", (&title, limit), differs)
    }

    /// Give a backport its context before the job's first agent turn, whichever
    /// that is: after a clean pick no agent step came before it, so nothing has
    /// written the files or screened the title and body yet.
    pub(super) async fn know_the_source(&mut self) -> Result<()> {
        if self.ticket.backport_to().is_none() || !self.context_files.is_empty() {
            return Ok(());
        }
        Box::pin(self.prepare_agent_input()).await
    }

    /// What the reviewer of a backport compares it with. Empty for other tickets.
    pub(super) fn compared_with(&self) -> String {
        let Some(onto) = self.ticket.backport_to() else {
            return String::new();
        };
        format!(
            "\n\nThe change is a backport: {} is merged already, and the branch must make the same change on `{onto}`, adapted only where that branch differs. `.amaru/context/source-diff.md` has the change as it merged, and `.amaru/context/branch-differences.md` how the branches differ in the files it touches, when they do. Report what the backport lost, added or adapted wrongly, not what you would have done differently in the merged change.",
            self.issue_name()
        )
    }

    fn write_source_pull(&mut self, dir: &Path, change: &Change) -> Result<()> {
        let t = &self.ticket;
        let about = format!(
            "# {} (#{}, merged)\n\n**Commits:** {}\n\n{}\n",
            t.title,
            t.number,
            change.commits.join(", "),
            t.body.trim()
        );
        std::fs::write(dir.join("source-pr.md"), about).context("cannot write source-pr.md")?;
        self.context_files = vec!["source-pr.md".into()];
        Ok(())
    }

    /// Add a diff to the context, unless it is empty.
    fn context_diff(
        &mut self,
        dir: &Path,
        file: &str,
        (title, limit): (&str, usize),
        (diff, total): (String, usize),
    ) -> Result<()> {
        if write_diff(&dir.join(file), title, (&diff, total), limit)? {
            self.context_files.push(file.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
