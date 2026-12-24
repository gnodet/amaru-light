//! The integration branch of a ticket stacked on several parents: the
//! project's base with each parent's branch merged in, built in the shared
//! clone without a worktree and force-pushed. It is always rebuilt from
//! scratch: parents are rebased and squash-merged, so merging into the old
//! one would replay their old commits.

use super::{PUSH_REMOTE, Workspace, git};
use crate::{forge::Target, process, site::Site};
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

/// Run git in `dir` and return its first line of output when it exits 0,
/// `None` when it exits 1, which git uses for a "no" answer (a conflict, not
/// an ancestor, no such commit); an error for anything else, such as a
/// repository it cannot read.
async fn answer(site: &dyn Site, dir: &Path, args: &[&str]) -> Result<Option<String>> {
    let spec = process::Spec {
        program: "git".into(),
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        cwd: dir.to_path_buf(),
        timeout: super::GIT_TIMEOUT,
        ..process::Spec::default()
    };
    let mut first = None;
    let out = site
        .run_watched(&spec, None, &mut |line| {
            if first.is_none() {
                first = Some(line.trim().to_owned());
            }
            true
        })
        .await?;
    match out.exit {
        process::Exit::Code(0) => Ok(Some(first.unwrap_or_default())),
        process::Exit::Code(1) => Ok(None),
        _ => bail!("git {} failed: {}", args.join(" "), out.stderr.trim()),
    }
}

/// The tree of merging `b` into `a`, or `None` on a conflict.
async fn merge_tree(site: &dyn Site, dir: &Path, a: &str, b: &str) -> Result<Option<String>> {
    answer(site, dir, &["merge-tree", "--write-tree", a, b]).await
}

impl Workspace {
    /// Merge each of `parents` (a branch name and its commit), in order, onto
    /// `base` (a ref of the clone of `target`, such as `upstream/main`), and
    /// return the integration commit; or which parents conflict. Nothing is
    /// pushed. It runs where the workspace's clone is, on its site.
    pub async fn merge_parents(
        &self,
        target: &Target,
        base: &str,
        parents: &[(String, String)],
    ) -> Result<Merged> {
        let site = self.site();
        let mirror = self.mirror(&target.upstream);
        let mut tip = self.resolve(&mirror, base).await?;
        for (k, (branch, parent)) in parents.iter().enumerate() {
            let Some(tree) = merge_tree(site, &mirror, &tip, parent).await? else {
                return Ok(Merged::Conflict(culprits(site, &mirror, parents, k).await?));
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
            tip = git(site, &mirror, &args).await?.trim().to_owned();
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
        git(self.site(), &mirror, &["push", "--quiet", &url, &refspec]).await?;
        let tracking = format!("refs/remotes/{PUSH_REMOTE}/{branch}");
        git(self.site(), &mirror, &["update-ref", &tracking, commit]).await?;
        Ok(())
    }

    /// Delete `branch` on the push repository of `target`, and its
    /// remote-tracking ref. A plain git push: no forge call. A branch that is
    /// already gone is left so, which makes a second delete (an operator's
    /// cancel, then the job's own end) harmless.
    pub async fn delete_remote_branch(&self, target: &Target, branch: &str) -> Result<()> {
        let site = self.site();
        let mirror = self.mirror(&target.upstream);
        let url = self.url(target.push_repo());
        let head = format!("refs/heads/{branch}");
        if !git(site, &mirror, &["ls-remote", "--heads", &url, &head])
            .await?
            .trim()
            .is_empty()
        {
            let refspec = format!(":{head}");
            git(site, &mirror, &["push", "--quiet", &url, &refspec]).await?;
        }
        let tracking = format!("refs/remotes/{PUSH_REMOTE}/{branch}");
        if self.has_commit(&mirror, &tracking).await? {
            git(site, &mirror, &["update-ref", "-d", &tracking]).await?;
        }
        Ok(())
    }

    /// Whether `ancestor` is in the history of `descendant`, in `dir`. A
    /// commit git does not know is an error, not a "no".
    pub async fn is_ancestor(&self, dir: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
        let args = ["merge-base", "--is-ancestor", ancestor, descendant];
        Ok(answer(self.site(), dir, &args).await?.is_some())
    }

    /// Whether `rev` names a commit in `dir`.
    pub async fn has_commit(&self, dir: &Path, rev: &str) -> Result<bool> {
        let rev = format!("{rev}^{{commit}}");
        let args = ["rev-parse", "--verify", "--quiet", &rev];
        Ok(answer(self.site(), dir, &args).await?.is_some())
    }
}

/// Which parents to name when parent `k` does not merge onto the others: the
/// first earlier parent it conflicts with, or `k` alone when it conflicts
/// with the base itself.
async fn culprits(
    site: &dyn Site,
    mirror: &Path,
    parents: &[(String, String)],
    k: usize,
) -> Result<Vec<usize>> {
    for j in 0..k {
        if merge_tree(site, mirror, &parents[j].1, &parents[k].1)
            .await?
            .is_none()
        {
            return Ok(vec![j, k]);
        }
    }
    Ok(vec![k])
}
