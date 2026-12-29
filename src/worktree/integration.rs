//! The integration branch of a ticket stacked on several parents: the
//! project's base with each parent's branch merged in, built in the shared
//! clone and force-pushed. Parents that merge cleanly are merged without a
//! worktree; a clash between two of them is merged in a temporary worktree,
//! where Git can replay a resolution it remembers or the agent resolves it. It is always rebuilt from
//! scratch: parents are rebased and squash-merged, so merging into the old
//! one would replay their old commits.

use super::{PUSH_REMOTE, Workspace, git};
use crate::{forge::Target, process, site::Site};
use anyhow::{Result, bail};
use std::path::{Path, PathBuf};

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
    let spec = process::Spec {
        program: "git".into(),
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        cwd: dir.to_path_buf(),
        timeout: super::GIT_TIMEOUT,
        ..process::Spec::default()
    };
    let mut lines = Vec::new();
    let out = site
        .run_watched(&spec, None, &mut |line| {
            if !line.trim().is_empty() {
                lines.push(line.trim().to_owned());
            }
            process::Line::Progress
        })
        .await?;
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

/// Put before a `git` command that lists files: names as they are, not
/// quoted, so that they can be given back to git as paths.
const NO_QUOTES: [&str; 2] = ["-c", "core.quotePath=off"];

/// The files that conflict when `b` is merged into `a`; none when it merges
/// cleanly.
async fn conflicted(site: &dyn Site, dir: &Path, a: &str, b: &str) -> Result<Vec<String>> {
    let args = [
        NO_QUOTES[0],
        NO_QUOTES[1],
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

/// Commit `tree` as the merge of `parent`, the tip of `branch`, onto `onto`,
/// with the daemon's message. `commit-tree` runs no hook.
async fn merge_commit(
    site: &dyn Site,
    dir: &Path,
    tree: &str,
    (onto, parent): (&str, &str),
    branch: &str,
) -> Result<String> {
    let message = merge_message(branch);
    let args = [
        "commit-tree",
        tree,
        "-p",
        onto,
        "-p",
        parent,
        "-m",
        &message,
    ];
    Ok(git(site, dir, &args).await?.trim().to_owned())
}

/// Whether any of `files` still holds a conflict marker at `HEAD` in `dir`.
async fn markers_left(site: &dyn Site, dir: &Path, files: &[String]) -> Result<bool> {
    if files.is_empty() {
        return Ok(false);
    }
    // The names as they are, not patterns.
    let mut args = vec![
        "--literal-pathspecs",
        "grep",
        "-l",
        "-E",
        "^(<<<<<<<|>>>>>>>)( |$)",
        "HEAD",
        "--",
    ];
    args.extend(files.iter().map(String::as_str));
    Ok(ask(site, dir, &args).await?.0)
}

impl Workspace {
    /// Merge each of `parents` (a branch name and its commit), in order, onto
    /// `base` (a ref of the clone of `target`, such as `upstream/main`), and
    /// return the integration commit; or where it stopped. Nothing is pushed.
    /// It runs where the workspace's clone is, on its site.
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
        let site = self.site();
        let mirror = self.mirror(&target.upstream);
        let mut tip = self.resolve(&mirror, onto).await?;
        for (k, (branch, parent)) in parents.iter().enumerate().skip(from) {
            let Some(tree) = merge_tree(site, &mirror, &tip, parent).await? else {
                return stopped((site, &mirror), base, &tip, parents, k).await;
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
            tip = git(site, &mirror, &args).await?.trim().to_owned();
        }
        Ok(Merged::Built(tip))
    }

    /// Where the temporary worktree of a merge of parents named `name` goes:
    /// beside the tickets' worktrees, not among them, so that the sweep of
    /// unused worktrees never sees it.
    pub fn merge_dir(&self, repo: &str, name: &str) -> PathBuf {
        self.root
            .join(repo)
            .join("merges")
            .join(name.replace('/', "-"))
    }

    /// Make a temporary worktree at `dir` on `onto`, detached, and run a real
    /// `git merge` of `parent`, the tip of `branch`, there: unlike
    /// `merge-tree`, it lets Git replay the resolutions it remembers. When
    /// they cover every conflict the merge is committed; otherwise it is left
    /// in progress. A worktree left at `dir` by an earlier run is replaced.
    /// Neither runs the clone's hooks: the worktree has none of the tooling
    /// they may need, and the daemon builds the rest of the branch with
    /// `commit-tree`, which runs none either.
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
            super::NO_HOOKS[0],
            super::NO_HOOKS[1],
            "merge",
            "--quiet",
            "--no-ff",
            "--no-edit",
            "-m",
            &message,
            parent,
        ];
        let site = self.site();
        if ask(site, dir, &args).await?.0 {
            return Ok(Started::Committed(self.head(dir).await?));
        }
        let left = self.left_to_resolve(dir).await?;
        if !left.is_empty() {
            return Ok(Started::Left(left));
        }
        // Every conflict resolved from memory and staged: the merge commit
        // gets the daemon's message, without Git's `# Conflicts:` lines.
        let tree = git(site, dir, &["write-tree"]).await?;
        let commit = merge_commit(site, dir, tree.trim(), (onto, parent), branch).await?;
        Ok(Started::Committed(commit))
    }

    /// Make a worktree at `dir` on `onto`, detached, replacing one an earlier
    /// run left there.
    async fn add_merge_worktree(&self, target: &Target, dir: &Path, onto: &str) -> Result<()> {
        let site = self.site();
        let mirror = self.mirror(&target.upstream);
        if site.exists(dir).await? {
            self.remove(&target.upstream, dir).await?;
        }
        if let Some(parent_dir) = dir.parent() {
            site.make_dir(parent_dir).await?;
        }
        let dest = dir.to_string_lossy().into_owned();
        git(site, &mirror, &["worktree", "prune"]).await?;
        let args = ["worktree", "add", "--quiet", "--detach", &dest, onto];
        git(site, &mirror, &[&super::NO_HOOKS, &args[..]].concat()).await?;
        super::exclude_amaru(site, &mirror).await
    }

    /// The files of the merge in progress in `dir` that are still to
    /// resolve: those Git could not resolve from memory, and any path left
    /// unmerged in the index.
    async fn left_to_resolve(&self, dir: &Path) -> Result<Vec<String>> {
        let remaining = [NO_QUOTES[0], NO_QUOTES[1], "rerere", "remaining"];
        let mut left = super::lines(&git(self.site(), dir, &remaining).await?);
        let unmerged = [
            NO_QUOTES[0],
            NO_QUOTES[1],
            "diff",
            "--name-only",
            "--diff-filter=U",
        ];
        for file in super::lines(&git(self.site(), dir, &unmerged).await?) {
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
        if markers_left(self.site(), dir, files).await? {
            return Ok(None);
        }
        let commit = merge_commit(self.site(), dir, "HEAD^{tree}", (onto, parent), branch).await?;
        Ok(Some(commit))
    }

    /// Whether `HEAD` in `dir` is a merge of exactly `onto` and `parent`, in
    /// that order.
    async fn merges_exactly(&self, dir: &Path, onto: &str, parent: &str) -> Result<bool> {
        let out = git(
            self.site(),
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
        conflicted(self.site(), &self.mirror(&target.upstream), onto, parent).await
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
