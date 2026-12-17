//! Repository mirrors and one git worktree per ticket. Every clone has two
//! remotes, set by the daemon and never by the agent: `origin`, where branches
//! are pushed (the bot's fork, or the repository itself), and `upstream`, the
//! repository pull requests go to and ticket branches start from.

use crate::{forge::Target, process};
use anyhow::{Context, Result, bail};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const GIT_TIMEOUT: Duration = Duration::from_secs(600);

/// The remote branches are pushed to: the bot's fork, or the repository
/// itself when there is no fork.
pub const PUSH_REMOTE: &str = "origin";
/// The remote pull requests go to, which ticket branches start from.
pub const UPSTREAM_REMOTE: &str = "upstream";
/// The fork remote of clones made before `origin` was the fork.
const OLD_FORK_REMOTE: &str = "fork";

/// Mirrors under `<state>/repos/<owner>/<name>/mirror`, worktrees next to them.
#[derive(Clone, Debug)]
pub struct Workspace {
    root: PathBuf,
    /// Prefix of clone URLs; tests point it at local directories.
    url_base: String,
}

async fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    process::capture("git", args, cwd, GIT_TIMEOUT).await
}

/// The non-empty lines of git output.
fn lines(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// What `Workspace::commit_leftovers` did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Leftovers {
    /// Whether it made a commit.
    pub committed: bool,
    /// New files it left uncommitted, as not part of the change.
    pub left: Vec<String>,
}

impl Workspace {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            root: state_dir.join("repos"),
            url_base: "https://github.com/".into(),
        }
    }

    pub fn with_url_base(mut self, url_base: &str) -> Self {
        url_base.clone_into(&mut self.url_base);
        self
    }

    fn url(&self, repo: &str) -> String {
        format!("{}{repo}.git", self.url_base)
    }

    pub fn mirror(&self, repo: &str) -> PathBuf {
        self.root.join(repo).join("mirror")
    }

    fn worktree_path(&self, repo: &str, branch: &str) -> PathBuf {
        self.root
            .join(repo)
            .join("worktrees")
            .join(branch.replace('/', "-"))
    }

    /// The remotes every clone and worktree has, and their URLs.
    fn remotes(&self, target: &Target) -> [(&'static str, String); 2] {
        [
            (PUSH_REMOTE, self.url(target.push_repo())),
            (UPSTREAM_REMOTE, self.url(&target.upstream)),
        ]
    }

    /// Clone the repository if needed, set its remotes and fetch upstream.
    pub async fn sync(&self, target: &Target) -> Result<PathBuf> {
        let mirror = self.mirror(&target.upstream);
        if !mirror.join(".git").is_dir() {
            let parent = mirror.parent().context("mirror has no parent")?;
            tokio::fs::create_dir_all(parent).await?;
            let dest = mirror.to_string_lossy().into_owned();
            let url = self.url(&target.upstream);
            git(
                parent,
                &["clone", "--quiet", "--origin", UPSTREAM_REMOTE, &url, &dest],
            )
            .await?;
        }
        self.set_remotes(&mirror, target).await?;
        git(&mirror, &["fetch", "--quiet", "--prune", UPSTREAM_REMOTE]).await?;
        ensure_identity(&mirror).await?;
        Ok(mirror)
    }

    /// Fetch `branch` from `origin` so that a stacked ticket sees its parent
    /// branch's latest commits, and return the tracking ref to read it by.
    /// Only `refs/remotes/origin/<branch>` is written: the local
    /// `refs/heads/<branch>` belongs to the parent's own job and may hold
    /// commits it has not pushed, so this never moves it.
    pub async fn fetch_ref(&self, mirror: &Path, branch: &str) -> Result<String> {
        let remote_ref = format!("refs/remotes/{PUSH_REMOTE}/{branch}");
        let refspec = format!("{branch}:{remote_ref}");
        git(
            mirror,
            &["fetch", "--quiet", "--force", PUSH_REMOTE, &refspec],
        )
        .await
        .with_context(|| format!("{branch} not found on {PUSH_REMOTE}"))?;
        Ok(format!("{PUSH_REMOTE}/{branch}"))
    }

    /// The commit `rev` resolves to in `dir`.
    pub async fn resolve(&self, dir: &Path, rev: &str) -> Result<String> {
        Ok(git(dir, &["rev-parse", rev]).await?.trim().to_owned())
    }

    /// Make sure the clone, and `worktree` when given, push to `origin` (the
    /// fork, or the repository without one) and take their base from
    /// `upstream`, whatever changed them since. Idempotent: it changes
    /// nothing on a clone that is already right.
    pub async fn ensure_remotes(&self, target: &Target, worktree: Option<&Path>) -> Result<()> {
        let mirror = self.mirror(&target.upstream);
        if self.set_remotes(&mirror, target).await? {
            // A clone from before `upstream` existed has no upstream refs
            // for the ticket's base yet.
            git(&mirror, &["fetch", "--quiet", "--prune", UPSTREAM_REMOTE]).await?;
        }
        for dir in std::iter::once(mirror.as_path()).chain(worktree) {
            for (name, url) in self.remotes(target) {
                let fetch = remote_url(dir, name, false).await;
                let push = remote_url(dir, name, true).await;
                if fetch.as_deref() != Some(url.as_str()) || push.as_deref() != Some(url.as_str()) {
                    bail!(
                        "{}: remote {name} is {} (push {}), not {url}",
                        dir.display(),
                        fetch.as_deref().unwrap_or("missing"),
                        push.as_deref().unwrap_or("missing"),
                    );
                }
            }
        }
        Ok(())
    }

    /// Set `origin` and `upstream` on the clone; true when anything changed.
    async fn set_remotes(&self, mirror: &Path, target: &Target) -> Result<bool> {
        let mut changed = migrate_remotes(mirror).await?;
        for (name, url) in self.remotes(target) {
            match remote_url(mirror, name, false).await {
                Some(current) if current == url => {}
                Some(_) => {
                    git(mirror, &["remote", "set-url", name, &url]).await?;
                    changed = true;
                }
                None => {
                    git(mirror, &["remote", "add", name, &url]).await?;
                    changed = true;
                }
            }
            if remote_url(mirror, name, true).await.as_deref() != Some(url.as_str()) {
                // A push URL of its own would send pushes elsewhere.
                let key = format!("remote.{name}.pushurl");
                let _ = git(mirror, &["config", "--unset-all", &key]).await;
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Create (or reuse after a restart) the worktree for a ticket branch.
    pub async fn create(&self, target: &Target, branch: &str, base_ref: &str) -> Result<PathBuf> {
        let mirror = self.mirror(&target.upstream);
        let path = self.worktree_path(&target.upstream, branch);
        if !path.join(".git").exists() {
            ensure_ref(&mirror, base_ref).await?;
            add_worktree(&mirror, &path, branch, base_ref).await?;
        }
        exclude_amaru(&mirror).await?;
        Ok(path)
    }

    /// Create a worktree for an adopted PR: fetch the PR's head from
    /// upstream and check it out as a local branch.
    pub async fn adopt(&self, target: &Target, branch: &str, pr_number: u64) -> Result<PathBuf> {
        let mirror = self.mirror(&target.upstream);
        let path = self.worktree_path(&target.upstream, branch);
        if !path.join(".git").exists() {
            let refspec = format!("refs/pull/{pr_number}/head:{branch}");
            if git(&mirror, &["fetch", "--quiet", PUSH_REMOTE, &refspec])
                .await
                .is_err()
            {
                git(&mirror, &["fetch", "--quiet", UPSTREAM_REMOTE, &refspec]).await?;
            }
            let dest = path.to_string_lossy().into_owned();
            git(&mirror, &["worktree", "prune"]).await?;
            git(&mirror, &["worktree", "add", "--quiet", &dest, branch]).await?;
        }
        exclude_amaru(&mirror).await?;
        Ok(path)
    }

    /// The commit `branch` points at on `origin`, or `None` when `origin` has
    /// no such branch.
    pub async fn pushed(&self, worktree: &Path, branch: &str) -> Result<Option<String>> {
        let name = format!("refs/heads/{branch}");
        let out = git(worktree, &["ls-remote", PUSH_REMOTE, &name]).await?;
        Ok(out
            .lines()
            .find_map(|l| l.split_whitespace().next())
            .map(str::to_owned))
    }

    /// Fetch `branch` from `origin` into `refs/remotes/origin/<branch>` and
    /// give back the commit it points at, or `None` when `origin` has no such
    /// branch. Unlike [`Workspace::pushed`], which only reads the remote, the
    /// commit then exists locally, which `rev-list` and a rebase onto it need.
    pub async fn fetch_pushed(&self, worktree: &Path, branch: &str) -> Result<Option<String>> {
        let remote_ref = format!("refs/remotes/{PUSH_REMOTE}/{branch}");
        let refspec = format!("+refs/heads/{branch}:{remote_ref}");
        if let Err(e) = git(worktree, &["fetch", "--quiet", PUSH_REMOTE, &refspec]).await {
            // A fetch of a branch that is gone fails: ls-remote tells that
            // apart from a real fetch failure, which must not be swallowed, and
            // keeps git's own error as the cause.
            return match self.pushed(worktree, branch).await? {
                None => Ok(None),
                Some(_) => Err(e).context(format!("cannot fetch {branch} from {PUSH_REMOTE}")),
            };
        }
        let sha = git(worktree, &["rev-parse", &remote_ref]).await?;
        Ok(Some(sha.trim().to_owned()))
    }

    /// How many commits `tip` has that the worktree's HEAD does not, past
    /// `seen`: the ones someone else pushed since the daemon last saw the
    /// branch. Zero when the daemon only rewrote its own commits, as by a
    /// rebase onto the base.
    pub async fn foreign(&self, worktree: &Path, tip: &str, seen: Option<&str>) -> Result<u64> {
        let exclude_seen = seen.map(|s| format!("^{s}"));
        let mut args = vec!["rev-list", "--count", tip, "^HEAD"];
        if let Some(exclude) = &exclude_seen {
            args.push(exclude);
        }
        let out = git(worktree, &args).await?;
        out.trim().parse().context("unexpected rev-list output")
    }

    /// Fetch `branch` from `origin` into the worktree's objects, giving back
    /// the commit it points at, or `None` when `origin` has no such branch.
    /// Unlike `pushed`, this brings the commits across so the branch can be
    /// rebased onto or compared with the worktree's HEAD.
    ///
    /// A missing branch is told apart from a failed fetch with `ls-remote`
    /// first: only the first is `None`; a network, auth or timeout failure is
    /// propagated instead of being read as "no such branch".
    pub async fn fetch_branch(
        &self,
        worktree: &Path,
        target: &Target,
        branch: &str,
    ) -> Result<Option<String>> {
        self.ensure_remotes(target, Some(worktree)).await?;
        if self.pushed(worktree, branch).await?.is_none() {
            // `origin` has no such branch yet.
            return Ok(None);
        }
        let refspec = format!("refs/heads/{branch}");
        git(worktree, &["fetch", "--quiet", PUSH_REMOTE, &refspec]).await?;
        Ok(Some(
            git(worktree, &["rev-parse", "FETCH_HEAD"])
                .await?
                .trim()
                .to_owned(),
        ))
    }

    /// The subjects of the commits `include` has that `exclude` does not,
    /// newest first, as `<short-sha> <subject>` lines.
    pub async fn commits_between(
        &self,
        worktree: &Path,
        exclude: &str,
        include: &str,
    ) -> Result<Vec<String>> {
        let range = format!("{exclude}..{include}");
        Ok(lines(
            &git(worktree, &["log", "--format=%h %s", &range]).await?,
        ))
    }

    /// The files the commits in `exclude..include` changed, for the change's
    /// scope: the contributor's new files belong to the pull request.
    pub async fn changed_between(
        &self,
        worktree: &Path,
        exclude: &str,
        include: &str,
    ) -> Result<Vec<String>> {
        let args = [
            "-c",
            "core.quotePath=off",
            "diff",
            "--name-only",
            "--no-renames",
            exclude,
            include,
        ];
        Ok(lines(&git(worktree, &args).await?))
    }

    /// The commit the worktree's HEAD points at.
    pub async fn head(&self, worktree: &Path) -> Result<String> {
        Ok(git(worktree, &["rev-parse", "HEAD"])
            .await?
            .trim()
            .to_owned())
    }

    /// Commits on the worktree's HEAD that `base_ref` does not have.
    pub async fn ahead(&self, worktree: &Path, base_ref: &str) -> Result<u64> {
        let range = format!("{base_ref}..HEAD");
        let out = git(worktree, &["rev-list", "--count", &range]).await?;
        out.trim().parse().context("unexpected rev-list output")
    }

    /// The number of commits in `range` (any `rev-list` range, e.g. `a..b`).
    pub async fn count(&self, worktree: &Path, range: &str) -> Result<u64> {
        let out = git(worktree, &["rev-list", "--count", range]).await?;
        out.trim().parse().context("unexpected rev-list output")
    }

    /// Commit what the agent left uncommitted that belongs to the change:
    /// every change to a file git tracks, and the new files `belongs`
    /// accepts. Other new files, such as build output, logs or scratch
    /// notes, stay in the worktree uncommitted.
    pub async fn commit_leftovers(
        &self,
        worktree: &Path,
        message: &str,
        belongs: impl Fn(&str) -> bool,
    ) -> Result<Leftovers> {
        git(worktree, &["add", "--update"]).await?;
        let mut left = Vec::new();
        for file in self.untracked(worktree).await? {
            if belongs(&file) {
                git(worktree, &["add", "--", &file]).await?;
            } else {
                left.push(file);
            }
        }
        let staged = git(worktree, &["diff", "--cached", "--quiet"])
            .await
            .is_err();
        if staged {
            git(worktree, &["commit", "--quiet", "-m", message]).await?;
        }
        Ok(Leftovers {
            committed: staged,
            left,
        })
    }

    /// New files in the worktree that git does not track or ignore.
    pub async fn untracked(&self, worktree: &Path) -> Result<Vec<String>> {
        let args = [
            "-c",
            "core.quotePath=off",
            "ls-files",
            "--others",
            "--exclude-standard",
        ];
        Ok(lines(&git(worktree, &args).await?))
    }

    /// Files the branch adds, changes or deletes since it left `base_ref`:
    /// the files of its pull request. A rename counts as both names.
    pub async fn changed(&self, worktree: &Path, base_ref: &str) -> Result<Vec<String>> {
        let range = format!("{base_ref}...HEAD");
        let args = [
            "-c",
            "core.quotePath=off",
            "diff",
            "--name-only",
            "--no-renames",
            &range,
        ];
        Ok(lines(&git(worktree, &args).await?))
    }

    /// Take `files` out of the branch with one commit, so that its pull
    /// request no longer changes them: each goes back to how it is where
    /// the branch left `base_ref`, and one that is new there stops being
    /// tracked but stays in the worktree. True when a commit was made.
    pub async fn leave_out(
        &self,
        worktree: &Path,
        base_ref: &str,
        files: &[String],
        message: &str,
    ) -> Result<bool> {
        let fork = git(worktree, &["merge-base", base_ref, "HEAD"]).await?;
        let fork = fork.trim();
        for file in files {
            let spec = format!("{fork}:{file}");
            if git(worktree, &["cat-file", "-e", &spec]).await.is_ok() {
                git(worktree, &["checkout", fork, "--", file]).await?;
            } else {
                git(
                    worktree,
                    &["rm", "--cached", "--quiet", "--ignore-unmatch", "--", file],
                )
                .await?;
            }
        }
        let staged = git(worktree, &["diff", "--cached", "--quiet"])
            .await
            .is_err();
        if staged {
            git(worktree, &["commit", "--quiet", "-m", message]).await?;
        }
        Ok(staged)
    }

    /// Push the worktree's HEAD to `branch` on `origin`, after making sure
    /// `origin` is still the push repository of `target`.
    pub async fn push(&self, worktree: &Path, target: &Target, branch: &str) -> Result<()> {
        self.ensure_remotes(target, Some(worktree)).await?;
        let refspec = format!("HEAD:refs/heads/{branch}");
        git(worktree, &["push", "--quiet", PUSH_REMOTE, &refspec]).await?;
        Ok(())
    }

    /// Push the worktree's HEAD over a rewritten `branch` on `origin`, for
    /// example after a rebase onto the base. The push only goes through when
    /// `origin` still has the branch at `expected` — the commit the daemon
    /// last pushed, or, when babysitting, the tip it rebased its work onto:
    /// work someone else pushed meanwhile is never lost.
    pub async fn force_push(
        &self,
        worktree: &Path,
        target: &Target,
        branch: &str,
        expected: &str,
    ) -> Result<()> {
        self.ensure_remotes(target, Some(worktree)).await?;
        let refspec = format!("HEAD:refs/heads/{branch}");
        let lease = format!("--force-with-lease=refs/heads/{branch}:{expected}");
        git(
            worktree,
            &["push", "--quiet", &lease, PUSH_REMOTE, &refspec],
        )
        .await?;
        Ok(())
    }

    /// Whether `commit` is in the history of the worktree's HEAD: false
    /// when the branch was rewritten, as by a rebase.
    pub async fn contains(&self, worktree: &Path, commit: &str) -> Result<bool> {
        let args = ["merge-base", "--is-ancestor", commit, "HEAD"];
        Ok(git(worktree, &args).await.is_ok())
    }

    /// Merge commits on the worktree's HEAD that `base_ref` does not have.
    pub async fn merges(&self, worktree: &Path, base_ref: &str) -> Result<u64> {
        let range = format!("{base_ref}..HEAD");
        let out = git(worktree, &["rev-list", "--merges", "--count", &range]).await?;
        out.trim().parse().context("unexpected rev-list output")
    }

    /// The git operation the worktree is in the middle of, such as a rebase
    /// with conflicts left, if any.
    pub async fn unfinished(&self, worktree: &Path) -> Result<Option<&'static str>> {
        for (marker, what) in [
            ("rebase-merge", "a rebase"),
            ("rebase-apply", "a rebase"),
            ("MERGE_HEAD", "a merge"),
            ("CHERRY_PICK_HEAD", "a cherry-pick"),
            ("REVERT_HEAD", "a revert"),
        ] {
            let path = git(worktree, &["rev-parse", "--git-path", marker]).await?;
            if worktree.join(path.trim()).exists() {
                return Ok(Some(what));
            }
        }
        Ok(None)
    }

    /// Rebase the worktree's branch onto `base_ref`, which also drops merge
    /// commits; true when it applied cleanly. A rebase that stops, on
    /// conflicts or anything else, is aborted: the branch is as it was.
    pub async fn rebase(&self, worktree: &Path, base_ref: &str) -> Result<bool> {
        if git(worktree, &["rebase", "--quiet", base_ref])
            .await
            .is_ok()
        {
            return Ok(true);
        }
        self.abort(worktree).await?;
        Ok(false)
    }

    /// Rebase only the commits since `fork` onto `base_ref` (`git rebase
    /// --onto`), so commits already in `base_ref` under new ids, as after a
    /// squash or rebase merge of the branch this one was stacked on, are not
    /// replayed. True when it applied cleanly; a rebase that stops is aborted.
    pub async fn rebase_onto(&self, worktree: &Path, base_ref: &str, fork: &str) -> Result<bool> {
        if git(worktree, &["rebase", "--quiet", "--onto", base_ref, fork])
            .await
            .is_ok()
        {
            return Ok(true);
        }
        self.abort(worktree).await?;
        Ok(false)
    }

    /// The most recent common ancestor of `a` and `b`, as a commit id.
    pub async fn merge_base(&self, worktree: &Path, a: &str, b: &str) -> Result<String> {
        let out = git(worktree, &["merge-base", a, b]).await?;
        Ok(out.trim().to_owned())
    }

    /// Replay the commits in `base..tip` onto the worktree's HEAD, keeping
    /// their content under new ids (`git cherry-pick`). Used to take someone
    /// else's commits in when the daemon has rewritten its own since the last
    /// push, so that replaying the daemon's side would copy the base's commits
    /// instead. A commit that becomes empty (already applied) is dropped. True
    /// when it applied cleanly; a pick that stops on a conflict is aborted,
    /// leaving HEAD unchanged.
    pub async fn cherry_pick_range(&self, worktree: &Path, base: &str, tip: &str) -> Result<bool> {
        let range = format!("{base}..{tip}");
        // Not `cherry-pick --empty=drop`: that option needs Git 2.45, newer
        // than the Git 2.38 the project targets. Start the pick, then skip any
        // commit that becomes empty (already applied) so the range still
        // applies on older Git, where the pick stops on it instead.
        let mut args: Vec<&str> = vec!["cherry-pick", &range];
        loop {
            if git(worktree, &args).await.is_ok() {
                return Ok(true);
            }
            // A commit that became empty stops the pick with nothing staged;
            // skip it and resume. A real conflict leaves changes to resolve:
            // abort and report it.
            if !self.stopped_on_empty(worktree).await? {
                self.abort(worktree).await?;
                return Ok(false);
            }
            args = vec!["cherry-pick", "--skip"];
        }
    }

    /// Whether a stopped cherry-pick sits on a commit that became empty
    /// (already applied): the pick is in progress and nothing is staged. A
    /// conflict instead leaves unmerged paths, so the index is not clean.
    async fn stopped_on_empty(&self, worktree: &Path) -> Result<bool> {
        if self.unfinished(worktree).await? != Some("a cherry-pick") {
            return Ok(false);
        }
        Ok(git(worktree, &["diff", "--cached", "--quiet"])
            .await
            .is_ok())
    }

    /// Whether the worktree's HEAD holds, by patch id, every commit in
    /// `base..tip`: `git cherry` marks a commit `-` when an equivalent patch
    /// is already in HEAD and `+` when it is missing. False when any commit
    /// someone else pushed was dropped or rewritten rather than taken in.
    pub async fn contains_patches(&self, worktree: &Path, tip: &str, base: &str) -> Result<bool> {
        let out = git(worktree, &["cherry", "HEAD", tip, base]).await?;
        Ok(!out.lines().any(|l| l.starts_with('+')))
    }

    /// Replay the worktree's own commits since `base` onto `onto`
    /// (`git rebase --onto onto base`), so only `base..HEAD` is moved and the
    /// commits up to `base` are dropped rather than replayed. `None` when it
    /// applied cleanly; `Some(files)` with the unmerged files on a conflict,
    /// in which case the rebase is aborted and the branch is left as it was.
    /// Any other rebase failure (no unmerged files to show) is propagated,
    /// rather than reported as a conflict that names none.
    pub async fn rebase_onto_conflicts(
        &self,
        worktree: &Path,
        onto: &str,
        base: &str,
    ) -> Result<Option<Vec<String>>> {
        if git(worktree, &["rebase", "--quiet", "--onto", onto, base])
            .await
            .is_ok()
        {
            return Ok(None);
        }
        let conflicts = lines(&git(worktree, &["diff", "--name-only", "--diff-filter=U"]).await?);
        self.abort(worktree).await?;
        if conflicts.is_empty() {
            anyhow::bail!("git rebase --onto {onto} {base} failed without conflicting files");
        }
        Ok(Some(conflicts))
    }

    /// Abort the git operation the worktree is in the middle of, if any:
    /// the branch goes back to where it was before it started.
    pub async fn abort(&self, worktree: &Path) -> Result<()> {
        let command = match self.unfinished(worktree).await? {
            Some("a rebase") => "rebase",
            Some("a merge") => "merge",
            Some("a cherry-pick") => "cherry-pick",
            Some("a revert") => "revert",
            _ => return Ok(()),
        };
        git(worktree, &[command, "--abort"]).await?;
        Ok(())
    }

    /// Commit subjects and a diff summary against `base_ref`.
    pub async fn summary(&self, worktree: &Path, base_ref: &str) -> Result<(String, String)> {
        let range = format!("{base_ref}..HEAD");
        let log = git(worktree, &["log", "--format=- %s", &range]).await?;
        let stat = git(worktree, &["diff", "--stat", &format!("{base_ref}...HEAD")]).await?;
        Ok((log, stat))
    }

    /// The change of the worktree's HEAD since it forked from `base_ref`,
    /// without what `base_ref` gained since, cut after about `limit` bytes;
    /// and the size of the whole diff.
    pub async fn diff(
        &self,
        worktree: &Path,
        base_ref: &str,
        limit: usize,
    ) -> Result<(String, usize)> {
        let range = format!("{base_ref}...HEAD");
        let spec = process::Spec {
            program: "git".into(),
            args: vec!["diff".into(), range.clone()],
            cwd: worktree.to_path_buf(),
            timeout: GIT_TIMEOUT,
            ..process::Spec::default()
        };
        let (mut text, mut total) = (String::new(), 0);
        let output = process::run(&spec, None, &mut |line| {
            total += line.len() + 1;
            if text.len() <= limit {
                text.push_str(line);
                text.push('\n');
            }
        })
        .await?;
        if !output.success() {
            bail!(
                "git diff {range} failed ({:?}): {}",
                output.exit,
                output.stderr.trim()
            );
        }
        Ok((text, total))
    }

    /// Added and deleted line counts per changed file against `base_ref`, from
    /// `git diff --numstat <base>...HEAD`: `(path, added, deleted)`. A binary
    /// file reports `-` counts, which are read as zero. The adaptive self
    /// review (#30) measures the change from this.
    pub async fn numstat(
        &self,
        worktree: &Path,
        base_ref: &str,
    ) -> Result<Vec<(String, u32, u32)>> {
        let range = format!("{base_ref}...HEAD");
        let args = [
            "-c",
            "core.quotePath=off",
            "diff",
            "--numstat",
            "--no-renames",
            &range,
        ];
        let out = git(worktree, &args).await?;
        let mut rows = Vec::new();
        for line in out.lines() {
            let mut cols = line.split('\t');
            let (Some(added), Some(deleted), Some(path)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            let path = path.trim();
            if path.is_empty() {
                continue;
            }
            rows.push((
                path.to_owned(),
                added.trim().parse().unwrap_or(0),
                deleted.trim().parse().unwrap_or(0),
            ));
        }
        Ok(rows)
    }

    /// Delete a ticket's worktree with everything in it, build output
    /// included, and make the clone forget it. The branch stays. A worktree
    /// that is already gone, or that git no longer knows, is not an error.
    pub async fn remove(&self, repo: &str, worktree: &Path) -> Result<()> {
        let climbs = worktree
            .components()
            .any(|c| c == std::path::Component::ParentDir);
        if climbs
            || !worktree.starts_with(&self.root)
            || worktree.components().count() <= self.depth()
        {
            bail!("{} is not a worktree of this daemon", worktree.display());
        }
        let mirror = self.mirror(repo);
        let known = mirror.join(".git").is_dir();
        if known {
            let path = worktree.to_string_lossy().into_owned();
            // Twice --force also removes a locked worktree. When git cannot
            // remove it (it may not know it), the files go below.
            let args = ["worktree", "remove", "--force", "--force", &path];
            let _ = git(&mirror, &args).await;
        }
        match tokio::fs::remove_dir_all(worktree).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("cannot delete {}", worktree.display()));
            }
            _ => {}
        }
        if known {
            git(&mirror, &["worktree", "prune"]).await?;
        }
        Ok(())
    }

    /// Path components of a worktree's parent, `<root>/<owner>/<name>/worktrees`.
    fn depth(&self) -> usize {
        self.root.components().count() + 3
    }

    /// Every worktree directory on disk, with its repository `owner/name`,
    /// whether a ticket still uses it or not.
    pub fn worktrees(&self) -> Result<Vec<(String, PathBuf)>> {
        let mut found = Vec::new();
        for owner in subdirs(&self.root)? {
            for name in subdirs(&owner)? {
                let (Some(o), Some(n)) = (owner.file_name(), name.file_name()) else {
                    continue;
                };
                let repo = format!("{}/{}", o.to_string_lossy(), n.to_string_lossy());
                for dir in subdirs(&name.join("worktrees"))? {
                    found.push((repo.clone(), dir));
                }
            }
        }
        found.sort();
        Ok(found)
    }

    /// The directory that holds every clone and worktree.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where the worktree of `branch` is, used or not.
    pub fn path_of(&self, repo: &str, branch: &str) -> PathBuf {
        self.worktree_path(repo, branch)
    }
}

/// The directories in `dir`, none when it does not exist.
fn subdirs(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("cannot list {}", dir.display())),
    };
    let mut dirs = Vec::new();
    for entry in entries {
        let entry = entry?;
        // A symbolic link is never followed: only real directories count.
        if entry.file_type()?.is_dir() {
            dirs.push(entry.path());
        }
    }
    Ok(dirs)
}

/// Bytes the files under `path` take, not following symbolic links.
pub fn disk_usage(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(path).map_or(0, |entries| {
        entries
            .filter_map(std::result::Result::ok)
            .map(|e| disk_usage(&e.path()))
            .sum()
    })
}

/// When `git_ref` does not resolve locally, fetch it from `origin` so that a
/// stacked ticket's base branch, pushed to the fork, is available.
async fn ensure_ref(mirror: &Path, git_ref: &str) -> Result<()> {
    if git(mirror, &["rev-parse", "--verify", "--quiet", git_ref])
        .await
        .is_ok()
    {
        return Ok(());
    }
    let refspec = format!("{git_ref}:{git_ref}");
    git(mirror, &["fetch", "--quiet", PUSH_REMOTE, &refspec])
        .await
        .with_context(|| format!("{git_ref} not found locally or on {PUSH_REMOTE}"))?;
    Ok(())
}

/// Check out `branch` at `path`, creating the branch from `base_ref` if it
/// does not exist. An existing branch keeps its commits, for example after
/// the worktree of a blocked ticket was cleaned up.
async fn add_worktree(mirror: &Path, path: &Path, branch: &str, base_ref: &str) -> Result<()> {
    let dest = path.to_string_lossy().into_owned();
    let local = format!("refs/heads/{branch}");
    git(mirror, &["worktree", "prune"]).await?;
    if git(mirror, &["rev-parse", "--verify", "--quiet", &local])
        .await
        .is_ok()
    {
        git(mirror, &["worktree", "add", "--quiet", &dest, branch]).await?;
    } else {
        git(
            mirror,
            &["worktree", "add", "--quiet", "-b", branch, &dest, base_ref],
        )
        .await?;
    }
    Ok(())
}

/// The fetch or push URL of a remote, or `None` when there is no such remote.
async fn remote_url(dir: &Path, name: &str, push: bool) -> Option<String> {
    // Read the stored config value, not `git remote get-url`, which applies
    // `url.<base>.insteadOf` rewrites and can return a different scheme than
    // what was written by `git remote set-url`.
    if push {
        let key = format!("remote.{name}.pushurl");
        if let Ok(url) = git(dir, &["config", "--get", &key]).await {
            return Some(url.trim().to_owned());
        }
    }
    let key = format!("remote.{name}.url");
    git(dir, &["config", "--get", &key])
        .await
        .ok()
        .map(|url| url.trim().to_owned())
}

/// Rename the remotes of a clone made when `origin` was the upstream
/// repository and `fork` the fork: the upstream becomes `upstream`, keeping
/// its fetched refs, and the fork becomes `origin`. True when it renamed.
async fn migrate_remotes(mirror: &Path) -> Result<bool> {
    let names = git(mirror, &["remote"]).await?;
    let has = |name: &str| names.lines().any(|l| l.trim() == name);
    if !has(OLD_FORK_REMOTE) {
        return Ok(false);
    }
    if has(UPSTREAM_REMOTE) {
        git(mirror, &["remote", "remove", OLD_FORK_REMOTE]).await?;
    } else {
        if has(PUSH_REMOTE) {
            git(mirror, &["remote", "rename", PUSH_REMOTE, UPSTREAM_REMOTE]).await?;
        }
        git(mirror, &["remote", "rename", OLD_FORK_REMOTE, PUSH_REMOTE]).await?;
    }
    Ok(true)
}

/// Give commits an author when the machine has no git identity configured.
async fn ensure_identity(mirror: &Path) -> Result<()> {
    if git(mirror, &["config", "user.email"]).await.is_err() {
        git(mirror, &["config", "user.name", "Amaru Light"]).await?;
        let email = "amaru-light@users.noreply.github.com";
        git(mirror, &["config", "user.email", email]).await?;
    }
    Ok(())
}

/// Paths Amaru writes into a worktree that must never land in a commit: the
/// agent's result directory, and omp's MCP file, which sits in the worktree
/// (not under `.amaru/`) and is written and removed around each omp turn.
/// Not all of `.omp/`, since a repository may track its own omp config.
const EXCLUDED: [&str; 2] = [".amaru/", ".omp/mcp.json"];

/// Keep Amaru's own files out of commits in every worktree.
async fn exclude_amaru(mirror: &Path) -> Result<()> {
    let file = mirror.join(".git/info/exclude");
    // Only a missing file starts empty: one that cannot be read must not
    // be overwritten with the excludes alone.
    let current = match tokio::fs::read_to_string(&file).await {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", file.display())),
    };
    let missing: Vec<&str> = EXCLUDED
        .iter()
        .copied()
        .filter(|entry| !current.lines().any(|l| l.trim() == *entry))
        .collect();
    if !missing.is_empty() {
        if let Some(dir) = file.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        tokio::fs::write(&file, format!("{current}\n{}\n", missing.join("\n"))).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
