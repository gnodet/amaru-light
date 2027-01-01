//! The repositories are bare Git repositories under `<root>/<owner>/<name>.git`.

use anyhow::{Context, Result, bail};
use std::{path::Path, time::Duration};

/// What a Git command ended with.
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// These win over the `user.name` and `user.email` a command is given.
const IDENTITY: [&str; 4] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

pub async fn run(dir: &Path, args: &[&str]) -> Result<Output> {
    let mut command = tokio::process::Command::new("git");
    command.args(args).current_dir(dir).kill_on_drop(true);
    // The host's settings must not change what the repositories hold.
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    for name in IDENTITY {
        command.env_remove(name);
    }
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .context("git took more than a minute")??;
    Ok(Output {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    })
}

/// Run Git in `dir` and give back its trimmed output, or fail with its error.
pub async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = run(dir, args).await?;
    if out.code != Some(0) {
        bail!("git {} failed: {}", args.join(" "), out.stderr);
    }
    Ok(out.stdout)
}

/// The commit a branch points at, or an empty string when it has none.
pub async fn head_sha(repo: &Path, branch: &str) -> Result<String> {
    let rev = format!("refs/heads/{branch}");
    Ok(run(repo, &["rev-parse", "--verify", "-q", &rev])
        .await?
        .stdout)
}

/// The head a pull request had when it was last fetched into the base
/// repository, or an empty string when it never was.
pub async fn pull_head(base: &Path, number: u64) -> Result<String> {
    let rev = format!("refs/pull/{number}/head");
    Ok(run(base, &["rev-parse", "--verify", "-q", &rev])
        .await?
        .stdout)
}

/// Copy a pull request's head into the base repository as
/// `refs/pull/<number>/head`, as GitHub does.
pub async fn fetch_head(base: &Path, head: &Path, branch: &str, number: u64) -> Result<String> {
    let target = format!("refs/pull/{number}/head");
    let spec = format!("+refs/heads/{branch}:{target}");
    git(base, &["fetch", "-q", &head.to_string_lossy(), &spec]).await?;
    Ok(target)
}

/// How many commits `head` has that the branch `base` of `repo` does not.
pub async fn ahead(repo: &Path, base: &str, head: &str) -> Result<u64> {
    let range = format!("refs/heads/{base}..{head}");
    let count = git(repo, &["rev-list", "--count", &range]).await?;
    count.parse().context("git rev-list --count gave no number")
}

/// The tree of merging `head` into `base`, or `None` on a conflict.
pub async fn merge_tree(repo: &Path, base: &str, head: &str) -> Result<Option<String>> {
    let out = run(repo, &["merge-tree", "--write-tree", base, head]).await?;
    match out.code {
        Some(0) => Ok(out.stdout.lines().next().map(str::to_owned)),
        Some(1) => Ok(None),
        _ => bail!("git merge-tree failed: {}", out.stderr),
    }
}

/// Merge `head` into the branch `base` with a merge commit, like GitHub's
/// merge button. Fails on a conflict, which GitHub refuses to merge.
pub async fn merge(repo: &Path, base: &str, head: &str, message: &str) -> Result<String> {
    let base_ref = format!("refs/heads/{base}");
    let tree = merge_tree(repo, &base_ref, head)
        .await?
        .context("Pull Request is not mergeable")?;
    let args = [
        "-c",
        "user.name=GitHub",
        "-c",
        "user.email=noreply@github.com",
        "commit-tree",
        &tree,
        "-p",
        &base_ref,
        "-p",
        head,
        "-m",
        message,
    ];
    let commit = git(repo, &args).await?;
    git(repo, &["update-ref", &base_ref, &commit]).await?;
    Ok(commit)
}

/// Make the bare repository `bare` with one commit on `main` holding
/// `files`, built in the scratch folder `work`, which is removed after.
pub async fn seed(work: &Path, bare: &Path, files: &[(&str, &str)]) -> Result<()> {
    std::fs::create_dir_all(work)?;
    git(work, &["init", "-q", "-b", "main"]).await?;
    for (name, content) in files {
        let path = work.join(name);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, content)?;
    }
    git(work, &["add", "-A"]).await?;
    let identity = [
        "-c",
        "user.name=simhub",
        "-c",
        "user.email=simhub@example.com",
    ];
    git(work, &[&identity[..], &["commit", "-qm", "init"]].concat()).await?;
    std::fs::create_dir_all(bare.parent().context("repository path has no parent")?)?;
    git(
        work,
        &["clone", "-q", "--bare", ".", &bare.to_string_lossy()],
    )
    .await?;
    std::fs::remove_dir_all(work)?;
    Ok(())
}

/// Commit `files` on `branch` of the bare repository `bare`, as a person
/// pushing from a clone in the scratch folder `work`, which is removed after.
pub async fn push_files(
    work: &Path,
    bare: &Path,
    branch: &str,
    files: &[(&str, &str)],
    message: &str,
) -> Result<String> {
    let parent = work.parent().context("scratch path has no parent")?;
    let (source, dest) = (bare.to_string_lossy(), work.to_string_lossy());
    git(parent, &["clone", "-q", "-b", branch, &source, &dest]).await?;
    commit_and_push(work, branch, files, message).await
}

/// Start `branch` from `main` in the bare repository `bare` with a commit of
/// `files`, as a person pushing a new branch from a clone in `work`.
pub async fn push_new_branch(
    work: &Path,
    bare: &Path,
    branch: &str,
    files: &[(&str, &str)],
    message: &str,
) -> Result<String> {
    let parent = work.parent().context("scratch path has no parent")?;
    let (source, dest) = (bare.to_string_lossy(), work.to_string_lossy());
    git(parent, &["clone", "-q", "-b", "main", &source, &dest]).await?;
    git(work, &["checkout", "-qb", branch]).await?;
    commit_and_push(work, branch, files, message).await
}

async fn commit_and_push(
    work: &Path,
    branch: &str,
    files: &[(&str, &str)],
    message: &str,
) -> Result<String> {
    for (name, content) in files {
        let path = work.join(name);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, content)?;
    }
    git(work, &["add", "-A"]).await?;
    let commit = [
        "-c",
        "user.name=someone",
        "-c",
        "user.email=someone@example.com",
        "commit",
        "-qm",
        message,
    ];
    git(work, &commit).await?;
    git(work, &["push", "-q", "origin", branch]).await?;
    let sha = git(work, &["rev-parse", "HEAD"]).await?;
    std::fs::remove_dir_all(work)?;
    Ok(sha)
}

/// Whether the diff of `range` shows `line` of `path`, numbered as after the
/// change.
pub async fn shows(repo: &Path, range: &str, (path, line): (&str, u64)) -> Result<bool> {
    let diff = git(repo, &["diff", "--no-color", range, "--", path]).await?;
    let hunks = diff.lines().filter_map(|l| {
        let new = l.strip_prefix("@@ ")?.split(' ').nth(1)?;
        let (start, count) = new.split_once(',').unwrap_or((new, "1"));
        Some((start.parse::<u64>().ok()?, count.parse::<u64>().ok()?))
    });
    Ok(hunks
        .into_iter()
        .any(|(start, count)| (start..start + count).contains(&line)))
}

/// What bringing a fork's branch up to its upstream did.
#[derive(Debug, PartialEq, Eq)]
pub enum Sync {
    /// The branch was not behind upstream; nothing moved.
    UpToDate,
    /// The branch moved forward to upstream's commit.
    FastForwarded,
    /// The branch has commits upstream lacks and took upstream's in with a
    /// merge commit.
    Merged,
    /// The branch has commits upstream lacks and merging conflicts; nothing
    /// moved.
    Conflict,
}

/// Bring `branch` of the bare repository `fork` up to the same branch of
/// `upstream`, as GitHub's `merge-upstream` does: nothing when the fork is
/// not behind, a fast-forward when it can, otherwise a merge commit unless
/// the merge conflicts. A fork without the branch gets it.
pub async fn sync_branch(fork: &Path, upstream: &Path, branch: &str) -> Result<Sync> {
    let wanted = format!("refs/heads/{branch}");
    let theirs = head_sha(upstream, branch).await?;
    if theirs.is_empty() {
        bail!("{} has no branch {branch}", upstream.display());
    }
    let ours = head_sha(fork, branch).await?;
    git(fork, &["fetch", "-q", &upstream.to_string_lossy(), &wanted]).await?;
    if !ours.is_empty() && count(fork, &ours, &theirs).await? == "0" {
        return Ok(Sync::UpToDate);
    }
    if ours.is_empty() || count(fork, &theirs, &ours).await? == "0" {
        git(fork, &["update-ref", &wanted, &theirs]).await?;
        return Ok(Sync::FastForwarded);
    }
    if merge_tree(fork, &wanted, &theirs).await?.is_none() {
        return Ok(Sync::Conflict);
    }
    let message = format!("Merge branch '{branch}' of upstream");
    merge(fork, branch, &theirs, &message).await?;
    Ok(Sync::Merged)
}

/// How many commits `head` of `repo` has that `base` of `other` lacks, and
/// how many it lacks, as `(ahead, behind)`: what GitHub's compare counts.
pub async fn compare(repo: &Path, (other, base): (&Path, &str), head: &str) -> Result<(u64, u64)> {
    let theirs = "refs/simhub/compare";
    let spec = format!("+refs/heads/{base}:{theirs}");
    git(repo, &["fetch", "-q", &other.to_string_lossy(), &spec]).await?;
    let ours = format!("refs/heads/{head}");
    let number = |n: String| {
        n.trim()
            .parse::<u64>()
            .context("git rev-list --count gave no number")
    };
    let ahead = number(count(repo, theirs, &ours).await?)?;
    let behind = number(count(repo, &ours, theirs).await?)?;
    Ok((ahead, behind))
}

/// How many commits `to` has that `from` lacks.
async fn count(repo: &Path, from: &str, to: &str) -> Result<String> {
    git(repo, &["rev-list", "--count", &format!("{from}..{to}")]).await
}
