//! Repository mirrors and one git worktree per ticket. Every clone has two
//! remotes, set by the daemon and never by the agent: `origin`, where branches
//! are pushed (the bot's fork, the repository itself, or for a babysit the
//! pull request's own repository), and `upstream`, the repository pull
//! requests go to and ticket branches start from. A clone's worktrees share
//! its remotes, so each ticket sets them again before it uses them.

use crate::{
    forge::Target,
    process,
    site::{LocalSite, Site},
};
use anyhow::{Context, Result, bail};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// Where a server's clone keeps the commits a host sent in a bundle.
const INCOMING: &str = "refs/amaru/incoming";

/// What [`Workspace::publish`] pushes, and where.
struct Publish<'a> {
    /// The worktree, or the clone, `rev` is read in.
    worktree: &'a Path,
    target: &'a Target,
    branch: &'a str,
    /// What to push: `HEAD`, or a full ref name (a bundle holds refs, not
    /// bare commits).
    rev: &'a str,
    /// `--force-with-lease=...` for a rewritten branch, or `--force`.
    lease: Option<&'a str>,
}

impl<'a> Publish<'a> {
    const fn new(
        worktree: &'a Path,
        target: &'a Target,
        branch: &'a str,
        lease: Option<&'a str>,
    ) -> Self {
        Self {
            worktree,
            target,
            branch,
            rev: "HEAD",
            lease,
        }
    }
}

const GIT_TIMEOUT: Duration = Duration::from_secs(600);

/// The remote branches are pushed to: the bot's fork, or the repository
/// itself when there is no fork, or a babysat pull request's own repository.
pub const PUSH_REMOTE: &str = "origin";
/// The remote pull requests go to, which ticket branches start from.
pub const UPSTREAM_REMOTE: &str = "upstream";
/// The fork remote of clones made before `origin` was the fork.
const OLD_FORK_REMOTE: &str = "fork";

/// Per-repo lock for the server-side part of a host's push: refresh, fetch
/// of the bundle and the push itself.
type PublishLocks =
    Arc<std::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>>;

/// Mirrors under `<state>/repos/<owner>/<name>/mirror`, worktrees next to them.
#[derive(Clone, Debug)]
pub struct Workspace {
    root: PathBuf,
    /// Prefix of clone URLs; tests point it at local directories.
    url_base: String,
    /// Where processes and file access run; default is the daemon's machine.
    site: Arc<dyn Site>,
    /// The server's own workspace that pushes for a remote host.
    publisher: Option<Box<Workspace>>,
    /// Serializes the server-side part of `publish` per upstream repository,
    /// so two hosts pushing at the same time do not race on the clone.
    publish_locks: PublishLocks,
}

/// A git command for `site`. On a host git must never wait for someone to
/// type: no prompt for a password or a passphrase.
fn git_spec(site: &dyn Site, cwd: &Path, args: &[&str]) -> process::Spec {
    let mut spec = process::Spec {
        program: "git".into(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        cwd: cwd.to_path_buf(),
        timeout: GIT_TIMEOUT,
        ..process::Spec::default()
    };
    if site.host().is_some() {
        spec.env.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
    }
    spec
}

/// Run git: how it ended and what it printed on stdout.
async fn git_run(site: &dyn Site, cwd: &Path, args: &[&str]) -> Result<(process::Output, String)> {
    let spec = git_spec(site, cwd, args);
    let mut text = String::new();
    let output = site
        .run_watched(&spec, None, &mut |line| {
            text.push_str(line);
            text.push('\n');
            true
        })
        .await?;
    Ok((output, text))
}

async fn git(site: &dyn Site, cwd: &Path, args: &[&str]) -> Result<String> {
    let (output, text) = git_run(site, cwd, args).await?;
    if !output.success() {
        bail!(
            "git {} failed ({:?}): {}",
            args.join(" "),
            output.exit,
            output.stderr.trim(),
        );
    }
    Ok(text)
}

/// Run git and tell whether it succeeded: its output for exit code 0, `None`
/// for any other exit code (git said no). Anything else, such as a timeout,
/// a signal, a cancellation or a lost host, is an error: it answers nothing.
async fn git_try(site: &dyn Site, cwd: &Path, args: &[&str]) -> Result<Option<String>> {
    let (output, text) = git_run(site, cwd, args).await?;
    match output.exit {
        process::Exit::Code(0) => Ok(Some(text)),
        process::Exit::Code(_) => Ok(None),
        exit => bail!(
            "git {} did not finish ({exit:?}): {}",
            args.join(" "),
            output.stderr.trim()
        ),
    }
}

/// Whether git exits with 0 (true) or another code (false); see [`git_try`].
async fn git_ok(site: &dyn Site, cwd: &Path, args: &[&str]) -> Result<bool> {
    Ok(git_try(site, cwd, args).await?.is_some())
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
            site: Arc::new(LocalSite),
            publisher: None,
            publish_locks: PublishLocks::default(),
        }
    }

    pub fn with_url_base(mut self, url_base: &str) -> Self {
        url_base.clone_into(&mut self.url_base);
        self
    }

    /// The site where this workspace runs processes and accesses files.
    pub fn site(&self) -> &dyn Site {
        &*self.site
    }

    /// The server's own workspace that pushes for a remote host, if any.
    pub fn publisher(&self) -> Option<&Workspace> {
        self.publisher.as_deref()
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
        if !self.site.exists(&mirror.join(".git")).await? {
            let parent = mirror.parent().context("mirror has no parent")?;
            self.site.make_dir(parent).await?;
            let dest = mirror.to_string_lossy().into_owned();
            let url = self.url(&target.upstream);
            git(
                &*self.site,
                parent,
                &["clone", "--quiet", "--origin", UPSTREAM_REMOTE, &url, &dest],
            )
            .await?;
        }
        self.set_remotes(&mirror, target).await?;
        git(
            &*self.site,
            &mirror,
            &["fetch", "--quiet", "--prune", UPSTREAM_REMOTE],
        )
        .await?;
        ensure_identity(&*self.site, &mirror).await?;
        ensure_rerere(&*self.site, &mirror).await?;
        if self.site.host().is_some() {
            let pub_mirror = self.publisher().map(|p| p.mirror(&target.upstream));
            host_safety(&*self.site, &mirror, pub_mirror.as_deref()).await?;
        }
        Ok(mirror)
    }

    /// This workspace on a remote host: its processes and files go through
    /// `site`, under `root` on the host. `self` stays its publisher: it
    /// clones, fetches the bundles the host makes and pushes, because the
    /// host holds no credentials for the forge.
    pub fn on_host(&self, site: Arc<dyn Site>, root: &Path) -> Self {
        Self {
            root: root.join("repos"),
            url_base: self.url_base.clone(),
            site,
            publish_locks: Arc::clone(&self.publish_locks),
            publisher: Some(Box::new(self.clone())),
        }
    }

    /// Fetch `branch` from the push repository of `target` so that a stacked
    /// ticket sees its parent branch's latest commits, and return the tracking
    /// ref to read it by (`origin/<branch>`). It fetches by URL, not from the
    /// clone's `origin`: the clone and its worktrees share their remotes, and
    /// a ticket that pushes elsewhere (a babysit of a contributor's pull
    /// request) points `origin` at its own repository whenever it sets them.
    /// Only `refs/remotes/origin/<branch>` is written: the local
    /// `refs/heads/<branch>` belongs to the parent's own job and may hold
    /// commits it has not pushed, so this never moves it.
    pub async fn fetch_ref(&self, target: &Target, branch: &str) -> Result<String> {
        let mirror = self.mirror(&target.upstream);
        let remote_ref = format!("refs/remotes/{PUSH_REMOTE}/{branch}");
        let refspec = format!("{branch}:{remote_ref}");
        let url = self.url(target.push_repo());
        git(
            &*self.site,
            &mirror,
            &["fetch", "--quiet", "--force", &url, &refspec],
        )
        .await
        .with_context(|| format!("{branch} not found on {}", target.push_repo()))?;
        Ok(format!("{PUSH_REMOTE}/{branch}"))
    }

    /// The commit `rev` resolves to in `dir`.
    pub async fn resolve(&self, dir: &Path, rev: &str) -> Result<String> {
        Ok(git(&*self.site, dir, &["rev-parse", rev])
            .await?
            .trim()
            .to_owned())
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
            git(
                &*self.site,
                &mirror,
                &["fetch", "--quiet", "--prune", UPSTREAM_REMOTE],
            )
            .await?;
        }
        for dir in std::iter::once(mirror.as_path()).chain(worktree) {
            for (name, url) in self.remotes(target) {
                let fetch = remote_url(&*self.site, dir, name, false).await?;
                let push = remote_url(&*self.site, dir, name, true).await?;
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
        let mut changed = migrate_remotes(&*self.site, mirror).await?;
        for (name, url) in self.remotes(target) {
            match remote_url(&*self.site, mirror, name, false).await? {
                Some(current) if current == url => {}
                Some(_) => {
                    git(&*self.site, mirror, &["remote", "set-url", name, &url]).await?;
                    changed = true;
                }
                None => {
                    git(&*self.site, mirror, &["remote", "add", name, &url]).await?;
                    changed = true;
                }
            }
            let push = remote_url(&*self.site, mirror, name, true).await?;
            if push.as_deref() != Some(url.as_str()) {
                // A push URL of its own would send pushes elsewhere. Exit
                // code 5 only says there is none to remove.
                let key = format!("remote.{name}.pushurl");
                git_ok(&*self.site, mirror, &["config", "--unset-all", &key]).await?;
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Create (or reuse after a restart) the worktree for a ticket branch.
    pub async fn create(&self, target: &Target, branch: &str, base_ref: &str) -> Result<PathBuf> {
        let mirror = self.mirror(&target.upstream);
        let path = self.worktree_path(&target.upstream, branch);
        if !self.site.exists(&path.join(".git")).await? {
            ensure_ref(&*self.site, &mirror, base_ref).await?;
            add_worktree(&*self.site, &mirror, &path, branch, base_ref).await?;
        }
        exclude_amaru(&*self.site, &mirror).await?;
        Ok(path)
    }

    /// Create a worktree for an adopted PR: fetch the PR's head from
    /// upstream and check it out as a local branch.
    pub async fn adopt(&self, target: &Target, branch: &str, pr_number: u64) -> Result<PathBuf> {
        let mirror = self.mirror(&target.upstream);
        let path = self.worktree_path(&target.upstream, branch);
        if !self.site.exists(&path.join(".git")).await? {
            let refspec = format!("refs/pull/{pr_number}/head:{branch}");
            self.fetch_pull(&mirror, &refspec).await?;
            let dest = path.to_string_lossy().into_owned();
            git(&*self.site, &mirror, &["worktree", "prune"]).await?;
            git(
                &*self.site,
                &mirror,
                &["worktree", "add", "--quiet", &dest, branch],
            )
            .await?;
        }
        exclude_amaru(&*self.site, &mirror).await?;
        Ok(path)
    }

    /// Fetch a pull request's head from `origin`, else from `upstream`.
    async fn fetch_pull(&self, mirror: &Path, refspec: &str) -> Result<()> {
        let args = ["fetch", "--quiet", PUSH_REMOTE, refspec];
        if !git_ok(&*self.site, mirror, &args).await? {
            let args = ["fetch", "--quiet", UPSTREAM_REMOTE, refspec];
            git(&*self.site, mirror, &args).await?;
        }
        Ok(())
    }

    /// The commit `branch` points at on `origin`, or `None` when `origin` has
    /// no such branch.
    pub async fn pushed(&self, worktree: &Path, branch: &str) -> Result<Option<String>> {
        let name = format!("refs/heads/{branch}");
        let out = git(&*self.site, worktree, &["ls-remote", PUSH_REMOTE, &name]).await?;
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
        if let Err(e) = git(
            &*self.site,
            worktree,
            &["fetch", "--quiet", PUSH_REMOTE, &refspec],
        )
        .await
        {
            // A fetch of a branch that is gone fails: ls-remote tells that
            // apart from a real fetch failure, which must not be swallowed, and
            // keeps git's own error as the cause.
            return match self.pushed(worktree, branch).await? {
                None => Ok(None),
                Some(_) => Err(e).context(format!("cannot fetch {branch} from {PUSH_REMOTE}")),
            };
        }
        let sha = git(&*self.site, worktree, &["rev-parse", &remote_ref]).await?;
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
        let out = git(&*self.site, worktree, &args).await?;
        out.trim().parse().context("unexpected rev-list output")
    }

    /// The commits `tip` has that the worktree's HEAD does not, past `seen`:
    /// the ones someone else pushed since the daemon last saw the branch, as
    /// `(short_sha, subject)` pairs, newest first. The subject is the
    /// contributor's untrusted text, so a caller that shows it to an agent
    /// screens it first.
    pub async fn foreign_commits(
        &self,
        worktree: &Path,
        tip: &str,
        seen: Option<&str>,
    ) -> Result<Vec<(String, String)>> {
        let exclude_seen = seen.map(|s| format!("^{s}"));
        // A NUL between the short SHA and the subject keeps a subject with
        // spaces whole; `%x00` writes it.
        let mut args = vec!["log", "--format=%h%x00%s", tip, "^HEAD"];
        if let Some(exclude) = &exclude_seen {
            args.push(exclude);
        }
        let out = git(&*self.site, worktree, &args).await?;
        Ok(out
            .lines()
            .filter_map(|line| line.split_once('\0'))
            .map(|(sha, subject)| (sha.to_owned(), subject.to_owned()))
            .collect())
    }

    /// The commit the worktree's HEAD points at.
    pub async fn head(&self, worktree: &Path) -> Result<String> {
        Ok(git(&*self.site, worktree, &["rev-parse", "HEAD"])
            .await?
            .trim()
            .to_owned())
    }

    /// Commits on the worktree's HEAD that `base_ref` does not have.
    pub async fn ahead(&self, worktree: &Path, base_ref: &str) -> Result<u64> {
        let range = format!("{base_ref}..HEAD");
        let out = git(&*self.site, worktree, &["rev-list", "--count", &range]).await?;
        out.trim().parse().context("unexpected rev-list output")
    }

    /// Whether the branch has commits on top of `base_ref`, or changes to
    /// tracked files that are not committed yet.
    pub async fn has_work(&self, worktree: &Path, base_ref: &str) -> Result<bool> {
        let uncommitted = git(&*self.site, worktree, &["diff", "--name-only", "HEAD"]).await?;
        Ok(!uncommitted.trim().is_empty() || self.ahead(worktree, base_ref).await? > 0)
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
        git(&*self.site, worktree, &["add", "--update"]).await?;
        let mut left = Vec::new();
        for file in self.untracked(worktree).await? {
            if belongs(&file) {
                git(&*self.site, worktree, &["add", "--", &file]).await?;
            } else {
                left.push(file);
            }
        }
        let staged = !git_ok(&*self.site, worktree, &["diff", "--cached", "--quiet"]).await?;
        if staged {
            git(&*self.site, worktree, &["commit", "--quiet", "-m", message]).await?;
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
        Ok(lines(&git(&*self.site, worktree, &args).await?))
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
        Ok(lines(&git(&*self.site, worktree, &args).await?))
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
        let fork = git(&*self.site, worktree, &["merge-base", base_ref, "HEAD"]).await?;
        let fork = fork.trim();
        for file in files {
            let spec = format!("{fork}:{file}");
            if git_ok(&*self.site, worktree, &["cat-file", "-e", &spec]).await? {
                git(&*self.site, worktree, &["checkout", fork, "--", file]).await?;
            } else {
                git(
                    &*self.site,
                    worktree,
                    &["rm", "--cached", "--quiet", "--ignore-unmatch", "--", file],
                )
                .await?;
            }
        }
        let staged = !git_ok(&*self.site, worktree, &["diff", "--cached", "--quiet"]).await?;
        if staged {
            git(&*self.site, worktree, &["commit", "--quiet", "-m", message]).await?;
        }
        Ok(staged)
    }

    /// Push the worktree's HEAD to `branch` on `origin`, after making sure
    /// `origin` is still the push repository of `target`. For a worktree on
    /// a host the server pushes, by URL: see [`Workspace::publish`].
    pub async fn push(&self, worktree: &Path, target: &Target, branch: &str) -> Result<()> {
        self.ensure_remotes(target, Some(worktree)).await?;
        if self.site.host().is_some() {
            let job = Publish::new(worktree, target, branch, None);
            return Box::pin(self.publish(&job)).await;
        }
        let refspec = format!("HEAD:refs/heads/{branch}");
        git(
            &*self.site,
            worktree,
            &["push", "--quiet", PUSH_REMOTE, &refspec],
        )
        .await?;
        Ok(())
    }

    /// Push the worktree's HEAD over a rewritten `branch` on `origin`, for
    /// example after a rebase onto the base. The push only goes through when
    /// `origin` still has the branch at `expected`, the commit the daemon
    /// pushed last: work someone else pushed meanwhile is never lost.
    pub async fn force_push(
        &self,
        worktree: &Path,
        target: &Target,
        branch: &str,
        expected: &str,
    ) -> Result<()> {
        self.ensure_remotes(target, Some(worktree)).await?;
        let lease = format!("--force-with-lease=refs/heads/{branch}:{expected}");
        if self.site.host().is_some() {
            let job = Publish::new(worktree, target, branch, Some(&lease));
            return Box::pin(self.publish(&job)).await;
        }
        let refspec = format!("HEAD:refs/heads/{branch}");
        git(
            &*self.site,
            worktree,
            &["push", "--quiet", &lease, PUSH_REMOTE, &refspec],
        )
        .await?;
        Ok(())
    }

    /// Push a host worktree's HEAD through the server. The host makes a
    /// bundle of what upstream lacks, the server reads it, fetches it into
    /// `refs/amaru/incoming/<branch>` and pushes from there, by URL: the
    /// server's clone is shared by the tickets of a project, and a babysit
    /// ticket points its `origin` at another repository. A branch with no
    /// commits of its own needs no bundle (git refuses an empty one): the
    /// server has its commit already. Both bundle files are removed at the end.
    async fn publish(&self, job: &Publish<'_>) -> Result<()> {
        let publisher = self.publisher().context("a host has no publisher")?;
        let head = self.resolve(job.worktree, job.rev).await?;
        let own = self.own_commits(job.worktree, job.rev).await?;
        let bundle = if own {
            Some(self.make_bundle(job).await?)
        } else {
            None
        };
        // Serialize the server-side operations per upstream repo: two hosts
        // publishing at the same time must not race on the clone.
        let repo_lock = self.publish_lock(&job.target.upstream);
        let _guard = repo_lock.lock().await;
        let mirror = publisher.refresh(job.target).await?;
        let source = match bundle {
            Some(ref theirs) => self.carry_bundle(publisher, job, &mirror, theirs).await?,
            None => head,
        };
        self.push_source(publisher, job, &mirror, &source).await
    }

    async fn own_commits(&self, worktree: &Path, rev: &str) -> Result<bool> {
        let range = ["--not", "--remotes=upstream"];
        let args = [&["rev-list", "--count", rev][..], &range].concat();
        let out = git(&*self.site, worktree, &args).await?;
        Ok(out.trim() != "0")
    }

    async fn push_source(
        &self,
        publisher: &Workspace,
        job: &Publish<'_>,
        mirror: &Path,
        source: &str,
    ) -> Result<()> {
        let refspec = format!("{source}:refs/heads/{}", job.branch);
        let url = publisher.url(job.target.push_repo());
        let mut args = vec!["push", "--quiet"];
        args.extend(job.lease);
        args.extend([url.as_str(), refspec.as_str()]);
        let pushed = git(&*publisher.site, mirror, &args).await;
        publisher.drop_incoming(mirror, job.branch).await;
        pushed.map(drop)
    }

    fn publish_lock(&self, upstream: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .publish_locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(locks.entry(upstream.to_owned()).or_default())
    }

    /// Create the bundle on the host, before the server-side lock.
    async fn make_bundle(&self, job: &Publish<'_>) -> Result<PathBuf> {
        let name = format!("{}.bundle", job.branch.replace('/', "-"));
        let theirs = job.worktree.join(".amaru").join(&name);
        if let Some(dir) = theirs.parent() {
            self.site.make_dir(dir).await?;
        }
        let path = theirs.to_string_lossy();
        let args = ["bundle", "create", "--quiet", &path, job.rev];
        let args = [&args[..], &["--not", "--remotes=upstream"]].concat();
        git(&*self.site, job.worktree, &args).await?;
        Ok(theirs)
    }

    /// Copy the bundle to the server, fetch it and return the incoming ref.
    async fn carry_bundle(
        &self,
        publisher: &Self,
        job: &Publish<'_>,
        mirror: &Path,
        theirs: &Path,
    ) -> Result<String> {
        let name = format!("{}.bundle", job.branch.replace('/', "-"));
        let incoming = publisher.root.join(&job.target.upstream).join("incoming");
        let ours = incoming.join(&name);
        let moved = self.move_bundle_data(publisher, theirs, &ours).await;
        let fetched = match moved {
            Ok(()) => publisher.fetch_bundle(&ours, mirror, job).await,
            Err(e) => Err(e),
        };
        let removed = tokio::join!(self.site.remove(theirs), publisher.site.remove(&ours));
        for failed in [removed.0, removed.1].into_iter().filter_map(Result::err) {
            crate::scheduler::log(&format!("cannot remove a bundle: {failed:#}"));
        }
        fetched
    }

    async fn move_bundle_data(&self, publisher: &Self, theirs: &Path, ours: &Path) -> Result<()> {
        let data = (self.site.read(theirs).await?).context("the host made no bundle")?;
        publisher.site.write(ours, &data, 0o600).await
    }

    /// Fetch a bundle into `refs/amaru/incoming/<branch>` of `mirror`.
    async fn fetch_bundle(
        &self,
        bundle: &Path,
        mirror: &Path,
        job: &Publish<'_>,
    ) -> Result<String> {
        let incoming = format!("{INCOMING}/{}", job.branch);
        let refspec = format!("{}:{incoming}", job.rev);
        let path = bundle.to_string_lossy();
        let args = ["fetch", "--quiet", "--force", &path, &refspec];
        git(&*self.site, mirror, &args).await?;
        Ok(incoming)
    }

    /// Remove the ref a bundle was fetched into.
    async fn drop_incoming(&self, mirror: &Path, branch: &str) {
        let incoming = format!("{INCOMING}/{branch}");
        if let Err(e) = git(&*self.site, mirror, &["update-ref", "-d", &incoming]).await {
            // The ref only keeps objects alive: the next push replaces it.
            crate::scheduler::log(&format!("cannot remove {incoming}: {e:#}"));
        }
    }

    /// The clone of `target` with upstream's branches fetched, without
    /// touching its remotes: tickets of a project share it, and each one
    /// sets `origin` for itself.
    async fn refresh(&self, target: &Target) -> Result<PathBuf> {
        let mirror = self.mirror(&target.upstream);
        if !self.site.exists(&mirror.join(".git")).await? {
            return self.sync(target).await;
        }
        let url = self.url(&target.upstream);
        let spec = format!("+refs/heads/*:refs/remotes/{UPSTREAM_REMOTE}/*");
        let args = ["fetch", "--quiet", "--force", "--prune", &url, &spec];
        git(&*self.site, &mirror, &args).await?;
        Ok(mirror)
    }

    /// Whether `commit` is in the history of the worktree's HEAD: false
    /// when the branch was rewritten, as by a rebase.
    pub async fn contains(&self, worktree: &Path, commit: &str) -> Result<bool> {
        let args = ["merge-base", "--is-ancestor", commit, "HEAD"];
        git_ok(&*self.site, worktree, &args).await
    }

    /// Merge commits on the worktree's HEAD that `base_ref` does not have.
    pub async fn merges(&self, worktree: &Path, base_ref: &str) -> Result<u64> {
        let range = format!("{base_ref}..HEAD");
        let out = git(
            &*self.site,
            worktree,
            &["rev-list", "--merges", "--count", &range],
        )
        .await?;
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
            let path = git(&*self.site, worktree, &["rev-parse", "--git-path", marker]).await?;
            if self.site.exists(&worktree.join(path.trim())).await? {
                return Ok(Some(what));
            }
        }
        Ok(None)
    }

    /// Rebase the worktree's branch onto `base_ref`, which also drops merge
    /// commits; true when it applied cleanly. A rebase that stops, on
    /// conflicts or anything else, is aborted: the branch is as it was. That
    /// includes conflicts Git resolved from memory (`rerere`): it still
    /// stops on them, and the daemon never continues it.
    pub async fn rebase(&self, worktree: &Path, base_ref: &str) -> Result<bool> {
        if git_ok(&*self.site, worktree, &["rebase", "--quiet", base_ref]).await? {
            return Ok(true);
        }
        self.abort(worktree).await?;
        Ok(false)
    }

    /// Rebase only the commits since `fork` onto `base_ref` (`git rebase
    /// --onto`), so commits already in `base_ref` under new ids, as after a
    /// squash or rebase merge of the branch this one was stacked on, are not
    /// replayed. True when it applied cleanly; a rebase that stops is
    /// aborted, even on conflicts Git resolved from memory.
    pub async fn rebase_onto(&self, worktree: &Path, base_ref: &str, fork: &str) -> Result<bool> {
        if git_ok(
            &*self.site,
            worktree,
            &["rebase", "--quiet", "--onto", base_ref, fork],
        )
        .await?
        {
            return Ok(true);
        }
        self.abort(worktree).await?;
        Ok(false)
    }

    /// The most recent common ancestor of `a` and `b`, as a commit id.
    pub async fn merge_base(&self, worktree: &Path, a: &str, b: &str) -> Result<String> {
        let out = git(&*self.site, worktree, &["merge-base", a, b]).await?;
        Ok(out.trim().to_owned())
    }

    /// Replay the commits in `base..tip` onto the worktree's HEAD, keeping
    /// their content under new ids (`git cherry-pick`). Used to take someone
    /// else's commits in when the daemon has rewritten its own since the last
    /// push, so that replaying the daemon's side would copy the base's commits
    /// instead. A commit that becomes empty (already applied) is dropped. True
    /// when it applied cleanly; a pick that stops is aborted, leaving HEAD
    /// unchanged.
    pub async fn cherry_pick_range(&self, worktree: &Path, base: &str, tip: &str) -> Result<bool> {
        let range = format!("{base}..{tip}");
        // Not `cherry-pick --empty=drop`: that option needs Git 2.45, newer
        // than the Git 2.38 the project targets. Start the pick, then skip any
        // commit that becomes empty (already applied) so the range still
        // applies on older Git, where the pick stops on it instead.
        // Without `rerere`: a remembered resolution staged by
        // `rerere.autoUpdate` can leave the index clean, which would read as
        // an empty commit and be skipped, where the pick must be given up.
        const PICK: [&str; 3] = ["-c", "rerere.enabled=false", "cherry-pick"];
        let mut args: Vec<&str> = [&PICK[..], &[&range[..]]].concat();
        loop {
            if git_ok(&*self.site, worktree, &args).await? {
                return Ok(true);
            }
            // A commit that became empty stops the pick with nothing staged;
            // skip it and resume. Anything else is given up and aborted.
            if !self.stopped_on_empty(worktree).await? {
                self.abort_pick(worktree).await?;
                return Ok(false);
            }
            args = [&PICK[..], &["--skip"]].concat();
        }
    }

    /// Abort a range cherry-pick that stopped, by its `sequencer` directory. A
    /// conflict stops with `CHERRY_PICK_HEAD`, but a pick that fails before its
    /// merge begins (a merge commit in the range, an untracked file where a
    /// commit adds one) exits without one while leaving the sequencer and the
    /// commits it already picked; `abort` only looks for `CHERRY_PICK_HEAD`, so
    /// it would miss that. A range pick always writes the sequencer, so aborting
    /// on it takes HEAD back in both cases.
    async fn abort_pick(&self, worktree: &Path) -> Result<()> {
        let sequencer = git(
            &*self.site,
            worktree,
            &["rev-parse", "--git-path", "sequencer"],
        )
        .await?;
        if self.site.exists(&worktree.join(sequencer.trim())).await? {
            git(&*self.site, worktree, &["cherry-pick", "--abort"]).await?;
        }
        Ok(())
    }

    /// Whether a stopped cherry-pick sits on a commit that became empty
    /// (already applied): the pick is in progress and nothing is staged. A
    /// conflict instead leaves unmerged paths, so the index is not clean.
    async fn stopped_on_empty(&self, worktree: &Path) -> Result<bool> {
        if self.unfinished(worktree).await? != Some("a cherry-pick") {
            return Ok(false);
        }
        git_ok(&*self.site, worktree, &["diff", "--cached", "--quiet"]).await
    }

    /// Whether the worktree's HEAD holds, by patch id, every commit in
    /// `base..tip`: `git cherry` marks a commit `-` when an equivalent patch
    /// is already in HEAD and `+` when it is missing. False when any commit
    /// someone else pushed was dropped or rewritten rather than taken in.
    pub async fn contains_patches(&self, worktree: &Path, tip: &str, base: &str) -> Result<bool> {
        let out = git(&*self.site, worktree, &["cherry", "HEAD", tip, base]).await?;
        Ok(!out.lines().any(|l| l.starts_with('+')))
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
        git(&*self.site, worktree, &[command, "--abort"]).await?;
        Ok(())
    }

    /// Commit subjects and a diff summary against `base_ref`.
    pub async fn summary(&self, worktree: &Path, base_ref: &str) -> Result<(String, String)> {
        let range = format!("{base_ref}..HEAD");
        let log = git(&*self.site, worktree, &["log", "--format=- %s", &range]).await?;
        let stat = git(
            &*self.site,
            worktree,
            &["diff", "--stat", &format!("{base_ref}...HEAD")],
        )
        .await?;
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
        let output = self
            .site
            .run_watched(&spec, None, &mut |line| {
                total += line.len() + 1;
                if text.len() <= limit {
                    text.push_str(line);
                    text.push('\n');
                }
                true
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
        let out = git(&*self.site, worktree, &args).await?;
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

    /// Delete a ticket's worktree, or the temporary worktree of a merge of
    /// parents, with everything in it, build output included, and make the
    /// clone forget it. The branch stays. A worktree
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
        let known = self.site.exists(&mirror.join(".git")).await?;
        if known {
            let path = worktree.to_string_lossy().into_owned();
            // Twice --force also removes a locked worktree. When git cannot
            // remove it (it may not know it), the files go below.
            let args = ["worktree", "remove", "--force", "--force", &path];
            git_ok(&*self.site, &mirror, &args).await?;
        }
        // A worktree that is already gone is not an error.
        let gone = self.site.remove(worktree).await;
        gone.with_context(|| format!("cannot delete {}", worktree.display()))?;
        if known {
            git(&*self.site, &mirror, &["worktree", "prune"]).await?;
        }
        Ok(())
    }

    /// Path components of a worktree's parent, `<root>/<owner>/<name>/worktrees`.
    fn depth(&self) -> usize {
        self.root.components().count() + 3
    }

    /// Every worktree directory on disk, with its repository `owner/name`,
    /// whether a ticket still uses it or not.
    pub async fn worktrees(&self) -> Result<Vec<(String, PathBuf)>> {
        let mut found = Vec::new();
        for owner in self.subdirs(&self.root).await? {
            for name in self.subdirs(&owner).await? {
                let (Some(o), Some(n)) = (owner.file_name(), name.file_name()) else {
                    continue;
                };
                let repo = format!("{}/{}", o.to_string_lossy(), n.to_string_lossy());
                for dir in self.subdirs(&name.join("worktrees")).await? {
                    found.push((repo.clone(), dir));
                }
            }
        }
        found.sort();
        Ok(found)
    }

    /// The directories in `dir`, none when it does not exist.
    async fn subdirs(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let dirs = self.site.subdirs(dir).await;
        dirs.with_context(|| format!("cannot list {}", dir.display()))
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

/// Bytes the files under `path` take, not following symbolic links, or the
/// first error met: a missing root (`NotFound`), or an entry that cannot be
/// read. Unlike [`disk_usage`] it never passes off a partial figure as the
/// size. An entry deleted during the walk (a build running in the worktree)
/// counts as 0.
pub fn measure_usage(path: &Path) -> std::io::Result<u64> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    let mut bytes = 0;
    for entry in std::fs::read_dir(path)? {
        bytes += match measure_usage(&entry?.path()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            other => other?,
        };
    }
    Ok(bytes)
}

/// Bytes the files under `path` take, not following symbolic links. Best
/// effort: what cannot be read counts as 0 (see [`measure_usage`]).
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
async fn ensure_ref(site: &dyn Site, mirror: &Path, git_ref: &str) -> Result<()> {
    if git_ok(site, mirror, &["rev-parse", "--verify", "--quiet", git_ref]).await? {
        return Ok(());
    }
    let refspec = format!("{git_ref}:{git_ref}");
    git(site, mirror, &["fetch", "--quiet", PUSH_REMOTE, &refspec])
        .await
        .with_context(|| format!("{git_ref} not found locally or on {PUSH_REMOTE}"))?;
    Ok(())
}

/// Check out `branch` at `path`, creating the branch from `base_ref` if it
/// does not exist. An existing branch keeps its commits, for example after
/// the worktree of a blocked ticket was cleaned up.
async fn add_worktree(
    site: &dyn Site,
    mirror: &Path,
    path: &Path,
    branch: &str,
    base_ref: &str,
) -> Result<()> {
    let dest = path.to_string_lossy().into_owned();
    let local = format!("refs/heads/{branch}");
    git(site, mirror, &["worktree", "prune"]).await?;
    if git_ok(site, mirror, &["rev-parse", "--verify", "--quiet", &local]).await? {
        git(site, mirror, &["worktree", "add", "--quiet", &dest, branch]).await?;
    } else {
        git(
            site,
            mirror,
            &["worktree", "add", "--quiet", "-b", branch, &dest, base_ref],
        )
        .await?;
    }
    Ok(())
}

/// The fetch or push URL of a remote, or `None` when there is no such remote.
/// A git that cannot answer is an error, not a missing remote.
async fn remote_url(site: &dyn Site, dir: &Path, name: &str, push: bool) -> Result<Option<String>> {
    // Read the stored config value, not `git remote get-url`, which applies
    // `url.<base>.insteadOf` rewrites and can return a different scheme than
    // what was written by `git remote set-url`.
    if push {
        let key = format!("remote.{name}.pushurl");
        if let Some(url) = git_try(site, dir, &["config", "--get", &key]).await? {
            return Ok(Some(url.trim().to_owned()));
        }
    }
    let key = format!("remote.{name}.url");
    let url = git_try(site, dir, &["config", "--get", &key]).await?;
    Ok(url.map(|url| url.trim().to_owned()))
}

/// Rename the remotes of a clone made when `origin` was the upstream
/// repository and `fork` the fork: the upstream becomes `upstream`, keeping
/// its fetched refs, and the fork becomes `origin`. True when it renamed.
async fn migrate_remotes(site: &dyn Site, mirror: &Path) -> Result<bool> {
    let names = git(site, mirror, &["remote"]).await?;
    let has = |name: &str| names.lines().any(|l| l.trim() == name);
    if !has(OLD_FORK_REMOTE) {
        return Ok(false);
    }
    if has(UPSTREAM_REMOTE) {
        git(site, mirror, &["remote", "remove", OLD_FORK_REMOTE]).await?;
    } else {
        if has(PUSH_REMOTE) {
            git(
                site,
                mirror,
                &["remote", "rename", PUSH_REMOTE, UPSTREAM_REMOTE],
            )
            .await?;
        }
        git(
            site,
            mirror,
            &["remote", "rename", OLD_FORK_REMOTE, PUSH_REMOTE],
        )
        .await?;
    }
    Ok(true)
}

/// Give commits an author when the machine has no git identity configured.
async fn ensure_identity(site: &dyn Site, mirror: &Path) -> Result<()> {
    if !git_ok(site, mirror, &["config", "user.email"]).await? {
        git(site, mirror, &["config", "user.name", "Amaru Light"]).await?;
        let email = "amaru-light@users.noreply.github.com";
        git(site, mirror, &["config", "user.email", email]).await?;
    }
    Ok(())
}

/// Paths Amaru writes into a worktree that must never land in a commit: the
/// agent's result directory, and omp's MCP file, which sits in the worktree
/// (not under `.amaru/`) and is written and removed around each omp turn.
/// Not all of `.omp/`, since a repository may track its own omp config.
const EXCLUDED: [&str; 2] = [".amaru/", ".omp/mcp.json"];

/// Settings that keep git from waiting for a person on a host: commits are
/// not signed (a passphrase-protected key would hang), and have an author
/// that matches the server's clone.
async fn host_safety(site: &dyn Site, mirror: &Path, server_mirror: Option<&Path>) -> Result<()> {
    git(site, mirror, &["config", "commit.gpgsign", "false"]).await?;
    let (name, email) = server_identity(server_mirror).await;
    git(site, mirror, &["config", "user.name", &name]).await?;
    git(site, mirror, &["config", "user.email", &email]).await?;
    Ok(())
}

async fn server_identity(server_mirror: Option<&Path>) -> (String, String) {
    let fallback_name = "Amaru Light";
    let fallback_email = "amaru-light@users.noreply.github.com";
    let has_clone = match server_mirror {
        Some(m) => tokio::fs::try_exists(m.join(".git")).await.unwrap_or(false),
        None => false,
    };
    let name = read_git_config(server_mirror, has_clone, "user.name", fallback_name).await;
    let email = read_git_config(server_mirror, has_clone, "user.email", fallback_email).await;
    (name, email)
}

async fn read_git_config(
    mirror: Option<&Path>,
    has_clone: bool,
    key: &str,
    fallback: &str,
) -> String {
    let args: Vec<&str> = if has_clone {
        vec!["config", key]
    } else {
        vec!["config", "--global", key]
    };
    let cwd = if has_clone {
        mirror.unwrap_or(Path::new("/tmp"))
    } else {
        Path::new("/tmp")
    };
    match git_try(&LocalSite, cwd, &args).await {
        Ok(Some(s)) if !s.trim().is_empty() => s.trim().to_owned(),
        Ok(_) => fallback.to_owned(),
        Err(e) => {
            crate::scheduler::log(&format!("cannot read git {key}: {e:#}"));
            fallback.to_owned()
        }
    }
}

/// How long, in days, the clone keeps a recorded conflict resolution.
const RERERE_DAYS: &str = "365";

/// Have Git record how each conflict was resolved, and replay it when the
/// same conflict comes back (`git rerere`), for the clone and every worktree
/// of it, which share its cache. A replayed resolution is staged
/// (`rerere.autoUpdate`), but Git still stops: a rebase or merge is never
/// continued for the daemon. Kept for a year rather than Git's 60 days, so
/// that an integration branch rebuilt months later still finds it.
async fn ensure_rerere(site: &dyn Site, mirror: &Path) -> Result<()> {
    let kept = git_try(site, mirror, &["config", "--get", "gc.rerereResolved"]).await?;
    if kept.is_some_and(|days| days.trim() == RERERE_DAYS) {
        return Ok(());
    }
    git(site, mirror, &["config", "rerere.enabled", "true"]).await?;
    git(site, mirror, &["config", "rerere.autoUpdate", "true"]).await?;
    git(site, mirror, &["config", "gc.rerereResolved", RERERE_DAYS]).await?;
    Ok(())
}

/// Keep Amaru's own files out of commits in every worktree.
async fn exclude_amaru(site: &dyn Site, mirror: &Path) -> Result<()> {
    let file = mirror.join(".git/info/exclude");
    // Only a missing file starts empty: one that cannot be read must not
    // be overwritten with the excludes alone.
    let read = site.read(&file).await;
    let bytes = read.with_context(|| format!("cannot read {}", file.display()))?;
    let current = String::from_utf8(bytes.unwrap_or_default())
        .with_context(|| format!("{} is not text", file.display()))?;
    let missing: Vec<&str> = EXCLUDED
        .iter()
        .copied()
        .filter(|entry| !current.lines().any(|l| l.trim() == *entry))
        .collect();
    if !missing.is_empty() {
        let text = format!("{current}\n{}\n", missing.join("\n"));
        site.write(&file, text.as_bytes(), 0o644).await?;
    }
    Ok(())
}

mod integration;
pub use integration::{Merged, Started};

#[cfg(test)]
mod tests;
