//! The integration branch of a ticket stacked on several parents: the
//! project's base with each parent's branch merged in, built in the shared
//! clone without a worktree and force-pushed. It is always rebuilt from
//! scratch: parents are rebased and squash-merged, so merging into the old
//! one would replay their old commits.

use super::{PUSH_REMOTE, Publish, Workspace, git};
use crate::{forge::Target, process, site::Site};
use anyhow::{Result, bail};
use std::path::{Path, PathBuf};

/// Where a host's clone names an integration commit while it is pushed.
const OUTGOING: &str = "refs/amaru/outgoing";

/// What merging the parents together came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Merged {
    /// The integration commit.
    Built(String),
    /// Parent `at`, by its index in the list given, does not merge onto
    /// `onto`, the commit built from the base and the parents before it.
    /// `with` is the first earlier parent it conflicts with on its own, or
    /// the one just before it when only their merge together conflicts.
    Clash {
        at: usize,
        with: usize,
        onto: String,
    },
    /// The parent at this index conflicts with the base itself.
    Base(usize),
}

/// How a merge started in a temporary worktree came out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Started {
    /// Git resolved every conflict from the resolutions it remembers, and
    /// the merge is committed: the merge commit.
    Committed(String),
    /// Conflicts are left in these files, for someone to resolve.
    Left(Vec<String>),
}

/// Run git in `dir`; whether it exited 0, and its non-empty output lines.
/// Exit 1 is git's "no" (a conflict, not an ancestor, no match); anything
/// else is an error, such as a repository it cannot read.
async fn ask(site: &dyn Site, dir: &Path, args: &[&str]) -> Result<(bool, Vec<String>)> {
    let (out, text) = super::git_run(site, dir, args).await?;
    let lines = super::lines(&text);
    match out.exit {
        process::Exit::Code(0) => Ok((true, lines)),
        process::Exit::Code(1) => Ok((false, lines)),
        _ => bail!("git {} failed: {}", args.join(" "), out.stderr.trim()),
    }
}

/// Run git in `dir` and return its first line of output when it exits 0,
/// `None` when it exits 1 (see [`ask`]).
async fn answer(site: &dyn Site, dir: &Path, args: &[&str]) -> Result<Option<String>> {
    let (yes, lines) = ask(site, dir, args).await?;
    Ok(yes.then(|| lines.into_iter().next().unwrap_or_default()))
}

/// The tree of merging `b` into `a`, or `None` on a conflict.
async fn merge_tree(site: &dyn Site, dir: &Path, a: &str, b: &str) -> Result<Option<String>> {
    answer(site, dir, &["merge-tree", "--write-tree", a, b]).await
}

/// The files that conflict when `b` is merged into `a`; none when it merges
/// cleanly.
async fn conflicted(site: &dyn Site, dir: &Path, a: &str, b: &str) -> Result<Vec<String>> {
    let args = [
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        a,
        b,
    ];
    let (clean, lines) = ask(site, dir, &args).await?;
    if clean {
        return Ok(Vec::new());
    }
    // The first line is the tree, with conflict markers in it.
    Ok(lines.into_iter().skip(1).collect())
}

/// The message of the merge that brings `branch` into the integration branch.
fn merge_message(branch: &str) -> String {
    format!("Merge {branch} into the integration branch")
}

impl Workspace {
    /// Merge each of `parents` (a branch name and its commit), in order, onto
    /// `base` (a ref of the clone of `target`, such as `upstream/main`), and
    /// return the integration commit; or where it stopped. Nothing is pushed.
    pub async fn merge_parents(
        &self,
        target: &Target,
        base: &str,
        parents: &[(String, String)],
    ) -> Result<Merged> {
        self.merge_from(target, base, parents, (base, 0)).await
    }

    /// Merge `parents` from index `from` on onto `onto`, a commit that holds
    /// `base` and the parents before `from`, as [`Workspace::merge_parents`]
    /// does: in the clone, without a worktree.
    pub async fn merge_from(
        &self,
        target: &Target,
        base: &str,
        parents: &[(String, String)],
        (onto, from): (&str, usize),
    ) -> Result<Merged> {
        let mirror = self.mirror(&target.upstream);
        let mut tip = self.resolve(&mirror, onto).await?;
        for (k, (branch, parent)) in parents.iter().enumerate().skip(from) {
            let Some(tree) = merge_tree(&*self.site, &mirror, &tip, parent).await? else {
                return stopped((&*self.site, &mirror), base, &tip, parents, k).await;
            };
            let message = merge_message(branch);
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
            tip = git(&*self.site, &mirror, &args).await?.trim().to_owned();
        }
        Ok(Merged::Built(tip))
    }

    /// Where the temporary worktree of a merge of parents for the
    /// integration branch `branch` goes: beside the tickets' worktrees, not
    /// among them, so that the sweep of unused worktrees never sees it.
    pub fn merge_dir(&self, repo: &str, branch: &str) -> PathBuf {
        self.root
            .join(repo)
            .join("merges")
            .join(branch.replace('/', "-"))
    }

    /// Make a temporary worktree at `dir` on `onto`, detached, and run a real
    /// `git merge` of `parent`, the tip of `branch`, there: unlike
    /// `merge-tree`, it lets Git replay the resolutions it remembers. When
    /// they cover every conflict the merge is committed; otherwise it is left
    /// in progress. A worktree left at `dir` by an earlier run is replaced.
    /// The caller removes `dir` with [`Workspace::remove`] in every case.
    pub async fn start_merge(
        &self,
        target: &Target,
        dir: &Path,
        onto: &str,
        (branch, parent): (&str, &str),
    ) -> Result<Started> {
        self.add_merge_worktree(target, dir, onto).await?;
        let message = merge_message(branch);
        let args = [
            "merge",
            "--quiet",
            "--no-ff",
            "--no-edit",
            "-m",
            &message,
            parent,
        ];
        if ask(&*self.site, dir, &args).await?.0 {
            return Ok(Started::Committed(self.head(dir).await?));
        }
        let left = self.left_to_resolve(dir).await?;
        if !left.is_empty() {
            return Ok(Started::Left(left));
        }
        // Strip the `# Conflicts:` lines Git adds to the merge message.
        let commit = ["commit", "--quiet", "--no-edit", "--cleanup=strip"];
        git(&*self.site, dir, &commit).await?;
        Ok(Started::Committed(self.head(dir).await?))
    }

    /// Make a worktree at `dir` on `onto`, detached, replacing one an earlier
    /// run left there.
    async fn add_merge_worktree(&self, target: &Target, dir: &Path, onto: &str) -> Result<()> {
        let mirror = self.mirror(&target.upstream);
        if self.site.exists(dir).await? {
            self.remove(&target.upstream, dir).await?;
        }
        if let Some(parent_dir) = dir.parent() {
            self.site.make_dir(parent_dir).await?;
        }
        let dest = dir.to_string_lossy().into_owned();
        git(&*self.site, &mirror, &["worktree", "prune"]).await?;
        let args = ["worktree", "add", "--quiet", "--detach", &dest, onto];
        git(&*self.site, &mirror, &args).await?;
        super::exclude_amaru(&*self.site, &mirror).await
    }

    /// The files of the merge in progress in `dir` that are still to
    /// resolve: those Git could not resolve from memory, and any path left
    /// unmerged in the index.
    async fn left_to_resolve(&self, dir: &Path) -> Result<Vec<String>> {
        let mut left = super::lines(&git(&*self.site, dir, &["rerere", "remaining"]).await?);
        let unmerged = ["diff", "--name-only", "--diff-filter=U"];
        for file in super::lines(&git(&*self.site, dir, &unmerged).await?) {
            if !left.contains(&file) {
                left.push(file);
            }
        }
        Ok(left)
    }

    /// The merge commit someone made in `dir` for the merge
    /// [`Workspace::start_merge`] left of `parent`, the tip of `branch`:
    /// `None` unless the merge is finished, `HEAD` is a merge of exactly
    /// `onto` and `parent`, and none of `files` still holds conflict markers.
    /// It is given back as the same tree and parents under the daemon's own
    /// message, whatever message was written for it (Git's `# Conflicts:`
    /// lines included).
    pub async fn finished_merge(
        &self,
        dir: &Path,
        onto: &str,
        (branch, parent): (&str, &str),
        files: &[String],
    ) -> Result<Option<String>> {
        if self.unfinished(dir).await?.is_some() || !self.merges_exactly(dir, onto, parent).await? {
            return Ok(None);
        }
        if !files.is_empty() {
            let mut args = vec!["grep", "-l", "-E", "^(<<<<<<<|>>>>>>>)( |$)", "HEAD", "--"];
            args.extend(files.iter().map(String::as_str));
            if ask(&*self.site, dir, &args).await?.0 {
                return Ok(None);
            }
        }
        let message = merge_message(branch);
        let args = [
            "commit-tree",
            "HEAD^{tree}",
            "-p",
            onto,
            "-p",
            parent,
            "-m",
            &message,
        ];
        Ok(Some(git(&*self.site, dir, &args).await?.trim().to_owned()))
    }

    /// Whether `HEAD` in `dir` is a merge of exactly `onto` and `parent`, in
    /// that order.
    async fn merges_exactly(&self, dir: &Path, onto: &str, parent: &str) -> Result<bool> {
        let out = git(
            &*self.site,
            dir,
            &["rev-list", "--parents", "-n", "1", "HEAD"],
        )
        .await?;
        let ids: Vec<&str> = out.split_whitespace().collect();
        Ok(matches!(ids.as_slice(), [_, first, second] if *first == onto && *second == parent))
    }

    /// The files that conflict when `parent` is merged onto `onto`, in the
    /// clone of `target`.
    pub async fn conflicting_files(
        &self,
        target: &Target,
        onto: &str,
        parent: &str,
    ) -> Result<Vec<String>> {
        conflicted(&*self.site, &self.mirror(&target.upstream), onto, parent).await
    }

    /// Force-push `commit` to `branch` on the push repository of `target`,
    /// and point `origin/<branch>` at it. By URL, as `fetch_ref` reads: the
    /// clone's `origin` may point at another ticket's push repository. A host
    /// cannot push: its commit goes through the server, as a ticket's branch
    /// does (`Workspace::publish`).
    pub async fn push_integration(
        &self,
        target: &Target,
        commit: &str,
        branch: &str,
    ) -> Result<()> {
        let mirror = self.mirror(&target.upstream);
        if self.site.host().is_some() {
            Box::pin(self.publish_commit(&mirror, target, commit, branch)).await?;
        } else {
            let url = self.url(target.push_repo());
            let refspec = format!("+{commit}:refs/heads/{branch}");
            git(&*self.site, &mirror, &["push", "--quiet", &url, &refspec]).await?;
        }
        let tracking = format!("refs/remotes/{PUSH_REMOTE}/{branch}");
        git(&*self.site, &mirror, &["update-ref", &tracking, commit]).await?;
        Ok(())
    }

    /// Force-push `commit`, in a host's clone, through the server. No
    /// worktree has it checked out, so a ref names it for the bundle.
    async fn publish_commit(
        &self,
        mirror: &Path,
        target: &Target,
        commit: &str,
        branch: &str,
    ) -> Result<()> {
        let outgoing = format!("{OUTGOING}/{branch}");
        git(&*self.site, mirror, &["update-ref", &outgoing, commit]).await?;
        let job = Publish {
            rev: &outgoing,
            ..Publish::new(mirror, target, branch, Some("--force"))
        };
        let pushed = self.publish(&job).await;
        if let Err(e) = git(&*self.site, mirror, &["update-ref", "-d", &outgoing]).await {
            // The ref only keeps objects alive: the next push replaces it.
            crate::scheduler::log(&format!("cannot remove {outgoing}: {e:#}"));
        }
        pushed
    }

    /// Delete `branch` on the push repository of `target`, and its
    /// remote-tracking ref. A plain git push, from the server also for a
    /// ticket on a host, and no forge call. A branch that is already gone is
    /// left so, which makes a second delete (an operator's cancel, then the
    /// job's own end) harmless.
    pub async fn delete_remote_branch(&self, target: &Target, branch: &str) -> Result<()> {
        let server = self.publisher().unwrap_or(self);
        let mirror = server.ensure_clone(target).await?;
        let url = server.url(target.push_repo());
        let head = format!("refs/heads/{branch}");
        if !git(
            &*server.site,
            &mirror,
            &["ls-remote", "--heads", &url, &head],
        )
        .await?
        .trim()
        .is_empty()
        {
            let refspec = format!(":{head}");
            git(&*server.site, &mirror, &["push", "--quiet", &url, &refspec]).await?;
        }
        server.forget_tracking(&mirror, branch).await?;
        if self.site.host().is_some()
            && let Err(e) = self
                .forget_tracking(&self.mirror(&target.upstream), branch)
                .await
        {
            // The branch is gone, which is what matters: the host's ref is
            // written again with the next integration branch of that name.
            crate::scheduler::log(&format!("cannot forget {branch} on the host: {e:#}"));
        }
        Ok(())
    }

    /// Delete the remote-tracking ref of `branch` in the clone, if any.
    async fn forget_tracking(&self, mirror: &Path, branch: &str) -> Result<()> {
        let tracking = format!("refs/remotes/{PUSH_REMOTE}/{branch}");
        if self.has_commit(mirror, &tracking).await? {
            git(&*self.site, mirror, &["update-ref", "-d", &tracking]).await?;
        }
        Ok(())
    }

    /// The clone of `target`, made first when it is missing: the server has
    /// none yet when every ticket of the project ran on a host.
    pub async fn ensure_clone(&self, target: &Target) -> Result<PathBuf> {
        let mirror = self.mirror(&target.upstream);
        if self.site.exists(&mirror.join(".git")).await? {
            return Ok(mirror);
        }
        self.sync(target).await
    }

    /// Whether `ancestor` is in the history of `descendant`, in `dir`. A
    /// commit git does not know is an error, not a "no".
    pub async fn is_ancestor(&self, dir: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
        let args = ["merge-base", "--is-ancestor", ancestor, descendant];
        Ok(answer(&*self.site, dir, &args).await?.is_some())
    }

    /// Whether `rev` names a commit in `dir`.
    pub async fn has_commit(&self, dir: &Path, rev: &str) -> Result<bool> {
        let rev = format!("{rev}^{{commit}}");
        let args = ["rev-parse", "--verify", "--quiet", &rev];
        Ok(answer(&*self.site, dir, &args).await?.is_some())
    }
}

/// Why parent `k` does not merge onto `tip`, the commit built from `base`
/// and the parents before it: it conflicts with `base` alone, or else with
/// the first earlier parent it conflicts with on its own, or with their merge
/// together, named by the parent just before it.
async fn stopped(
    (site, mirror): (&dyn Site, &Path),
    base: &str,
    tip: &str,
    parents: &[(String, String)],
    k: usize,
) -> Result<Merged> {
    let parent = &parents[k].1;
    if k == 0 || merge_tree(site, mirror, base, parent).await?.is_none() {
        return Ok(Merged::Base(k));
    }
    for (j, (_, earlier)) in parents.iter().enumerate().take(k) {
        if merge_tree(site, mirror, earlier, parent).await?.is_none() {
            return Ok(Merged::Clash {
                at: k,
                with: j,
                onto: tip.to_owned(),
            });
        }
    }
    Ok(Merged::Clash {
        at: k,
        with: k - 1,
        onto: tip.to_owned(),
    })
}
