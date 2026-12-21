//! The integration branch of a ticket stacked on several parents: the
//! project's base with each parent's branch merged in, built in the shared
//! clone without a worktree and force-pushed. It is always rebuilt from
//! scratch: parents are rebased and squash-merged, so merging into the old
//! one would replay their old commits.

use super::{PUSH_REMOTE, Workspace, git};
use crate::{forge::Target, process};
use anyhow::{Result, bail};
use std::path::Path;

/// What merging the parents together came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Merged {
    /// The integration commit.
    Built(String),
    /// The parents, by their index in the list given, that conflict with
    /// each other; one index alone conflicts with the base.
    Conflict(Vec<usize>),
}

/// The tree of merging `b` into `a`, or `None` on a conflict.
async fn merge_tree(dir: &Path, a: &str, b: &str) -> Result<Option<String>> {
    let spec = process::Spec {
        program: "git".into(),
        args: ["merge-tree", "--write-tree", a, b]
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        cwd: dir.to_path_buf(),
        timeout: super::GIT_TIMEOUT,
        ..process::Spec::default()
    };
    let mut tree = None;
    let out = process::run(&spec, None, &mut |line| {
        if tree.is_none() {
            tree = Some(line.trim().to_owned());
        }
    })
    .await?;
    match out.exit {
        process::Exit::Code(0) => Ok(tree),
        process::Exit::Code(1) => Ok(None),
        _ => bail!("git merge-tree {a} {b} failed: {}", out.stderr.trim()),
    }
}

impl Workspace {
    /// Merge each of `parents` (a branch name and its commit), in order, onto
    /// `base` (a ref of the clone of `target`, such as `upstream/main`), and
    /// return the integration commit; or which parents conflict. Nothing is
    /// pushed.
    pub async fn merge_parents(
        &self,
        target: &Target,
        base: &str,
        parents: &[(String, String)],
    ) -> Result<Merged> {
        let mirror = self.mirror(&target.upstream);
        let mut tip = self.resolve(&mirror, base).await?;
        for (k, (branch, parent)) in parents.iter().enumerate() {
            let Some(tree) = merge_tree(&mirror, &tip, parent).await? else {
                return Ok(Merged::Conflict(culprits(&mirror, parents, k).await?));
            };
            let message = format!("Merge {branch} into the integration branch");
            let args = [
                "commit-tree",
                &tree,
                "-p",
                &tip,
                "-p",
                parent,
                "-m",
                &message,
            ];
            tip = git(&mirror, &args).await?.trim().to_owned();
        }
        Ok(Merged::Built(tip))
    }

    /// Force-push `commit` to `branch` on the push repository of `target`,
    /// and point `origin/<branch>` at it. By URL, as `fetch_ref` reads: the
    /// clone's `origin` may point at another ticket's push repository.
    pub async fn push_integration(
        &self,
        target: &Target,
        commit: &str,
        branch: &str,
    ) -> Result<()> {
        let mirror = self.mirror(&target.upstream);
        let url = self.url(target.push_repo());
        let refspec = format!("+{commit}:refs/heads/{branch}");
        git(&mirror, &["push", "--quiet", &url, &refspec]).await?;
        let tracking = format!("refs/remotes/{PUSH_REMOTE}/{branch}");
        git(&mirror, &["update-ref", &tracking, commit]).await?;
        Ok(())
    }

    /// Delete `branch` on the push repository of `target`, and its
    /// remote-tracking ref. A plain git push: no forge call.
    pub async fn delete_remote_branch(&self, target: &Target, branch: &str) -> Result<()> {
        let mirror = self.mirror(&target.upstream);
        let url = self.url(target.push_repo());
        let refspec = format!(":refs/heads/{branch}");
        git(&mirror, &["push", "--quiet", &url, &refspec]).await?;
        let tracking = format!("refs/remotes/{PUSH_REMOTE}/{branch}");
        // The tracking ref may never have been written; the branch is gone
        // on the remote either way, which is what matters.
        let _ = git(&mirror, &["update-ref", "-d", &tracking]).await;
        Ok(())
    }

    /// Whether `ancestor` is in the history of `descendant`, in `dir`.
    pub async fn is_ancestor(&self, dir: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
        let args = ["merge-base", "--is-ancestor", ancestor, descendant];
        Ok(git(dir, &args).await.is_ok())
    }
}

/// Which parents to name when parent `k` does not merge onto the others: the
/// first earlier parent it conflicts with, or `k` alone when it conflicts
/// with the base itself.
async fn culprits(mirror: &Path, parents: &[(String, String)], k: usize) -> Result<Vec<usize>> {
    for j in 0..k {
        if merge_tree(mirror, &parents[j].1, &parents[k].1)
            .await?
            .is_none()
        {
            return Ok(vec![j, k]);
        }
    }
    Ok(vec![k])
}
