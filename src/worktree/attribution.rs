//! Whose names the commits of a branch carry: the author of those Amaru makes,
//! and the `Co-authored-by` lines of those the agent and Amaru made.

use super::{GIT_TIMEOUT, Workspace, git};
use crate::{forge::Identity, process::Spec, site::Site};
use anyhow::{Context, Result};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};

/// A commit Amaru makes in a worktree.
#[derive(Clone, Copy, Debug)]
pub struct NewCommit<'a> {
    pub message: &'a str,
    /// Its author; `None` is that of the machine's Git.
    pub author: Option<&'a Identity>,
}

/// The variables that make `author` the author of new commits. They win over
/// Git's configuration, and a rebase, a cherry-pick and an amend keep the
/// author a commit has whatever they say.
pub fn author_env(author: &Identity) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("GIT_AUTHOR_NAME".to_owned(), author.name.clone()),
        ("GIT_AUTHOR_EMAIL".to_owned(), author.email.clone()),
    ])
}

/// A commit of the branch, without its message.
struct Commit {
    id: String,
    parents: Vec<String>,
    author: Identity,
    /// When it was authored, as Git stores it: seconds and an offset.
    date: String,
    /// The values of its `Co-authored-by` lines.
    co_authors: String,
}

const FORMAT: &str = "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%ad%x1f%(trailers:key=Co-authored-by,valueonly,unfold,separator=%x1e)";

impl Commit {
    fn read(line: &str) -> Result<Self> {
        let mut fields = line.splitn(6, '\x1f').map(str::to_owned);
        let mut next = || fields.next().context("unexpected git log output");
        Ok(Self {
            id: next()?,
            parents: next()?.split_whitespace().map(str::to_owned).collect(),
            author: Identity {
                name: next()?,
                email: next()?,
            },
            date: next()?,
            co_authors: next()?.to_lowercase(),
        })
    }

    /// Those of `people` the commit does not name yet.
    fn missing<'p>(&self, people: &'p [Identity]) -> Vec<&'p Identity> {
        let unnamed = |p: &&Identity| {
            !p.email.eq_ignore_ascii_case(&self.author.email)
                && !self
                    .co_authors
                    .contains(&format!("<{}>", p.email.to_lowercase()))
        };
        people.iter().filter(unnamed).collect()
    }

    /// What stays the same when the commit is rebased or amended.
    fn origin(&self) -> (String, String) {
        (self.author.email.clone(), self.date.clone())
    }
}

/// The commits `revs` select, parents first.
async fn commits(site: &dyn Site, worktree: &Path, revs: &[String]) -> Result<Vec<Commit>> {
    let mut args = vec![
        "log",
        "--no-show-signature",
        "--reverse",
        "--topo-order",
        "--date=raw",
        FORMAT,
    ];
    args.extend(revs.iter().map(String::as_str));
    args.push("--");
    let out = git(site, worktree, &args).await?;
    out.lines().map(Commit::read).collect()
}

/// `message` with a line for each of `people` among its trailers.
async fn with_co_authors(
    site: &dyn Site,
    worktree: &Path,
    message: String,
    people: &[&Identity],
) -> Result<String> {
    if people.is_empty() {
        return Ok(message);
    }
    let lines = people
        .iter()
        .map(|p| format!("--trailer=Co-authored-by: {} <{}>", p.name, p.email));
    let fixed = ["interpret-trailers", "--no-divider", "--if-exists=add"];
    let spec = Spec {
        program: "git".into(),
        args: fixed.map(str::to_owned).into_iter().chain(lines).collect(),
        cwd: worktree.to_path_buf(),
        stdin: Some(message),
        timeout: GIT_TIMEOUT,
        ..Spec::default()
    };
    crate::site::capture_spec(site, &spec).await
}

/// The message of the commit `id`.
async fn message(site: &dyn Site, worktree: &Path, id: &str) -> Result<String> {
    let args = ["show", "-s", "--no-show-signature", "--format=%B", id];
    let message = git(site, worktree, &args).await?;
    Ok(format!("{}\n", message.trim_end()))
}

/// Whether Git is set to sign commits here, which `commit-tree` ignores.
async fn signs(site: &dyn Site, worktree: &Path) -> Result<bool> {
    let args = ["config", "--type=bool", "--default=false", "--get"];
    let value = git(site, worktree, &[&args[..], &["commit.gpgSign"]].concat()).await?;
    Ok(value.trim() == "true")
}

/// Make `commit` again on `parents`, with a line for each of `people`: the
/// same files, author and date, signed if Git signs commits.
async fn commit_again(
    site: &dyn Site,
    worktree: &Path,
    commit: &Commit,
    parents: &[String],
    people: &[&Identity],
) -> Result<String> {
    let message = message(site, worktree, &commit.id).await?;
    let message = with_co_authors(site, worktree, message, people).await?;
    let mut args = vec!["commit-tree".to_owned(), format!("{}^{{tree}}", commit.id)];
    for parent in parents {
        args.extend(["-p".to_owned(), parent.clone()]);
    }
    if signs(site, worktree).await? {
        args.push("-S".to_owned());
    }
    let mut env = author_env(&commit.author);
    env.insert("GIT_AUTHOR_DATE".into(), format!("@{}", commit.date));
    let spec = Spec {
        program: "git".into(),
        args,
        env,
        cwd: worktree.to_path_buf(),
        stdin: Some(message),
        timeout: GIT_TIMEOUT,
        ..Spec::default()
    };
    Ok(crate::site::capture_spec(site, &spec)
        .await?
        .trim()
        .to_owned())
}

/// Commit what is staged.
pub(super) async fn commit(site: &dyn Site, worktree: &Path, new: NewCommit<'_>) -> Result<()> {
    let args = ["commit", "--quiet", "-m", new.message];
    let spec = Spec {
        program: "git".into(),
        args: args.map(str::to_owned).to_vec(),
        env: new.author.map(author_env).unwrap_or_default(),
        cwd: worktree.to_path_buf(),
        timeout: GIT_TIMEOUT,
        ..Spec::default()
    };
    crate::site::capture_spec(site, &spec).await?;
    Ok(())
}

/// The commits that went out without a line for each of `people`: they stay as
/// they are. One that has every line is the daemon's: when the agent rewrites it
/// and drops them, they come back.
async fn went_out(
    site: &dyn Site,
    worktree: &Path,
    base: &str,
    known: &[String],
    people: &[Identity],
) -> Result<HashSet<(String, String)>> {
    // Without any, `git log` would start at HEAD.
    if known.is_empty() {
        return Ok(HashSet::new());
    }
    let revs = [known, &[base.to_owned()]].concat();
    let pushed = commits(site, worktree, &revs).await?;
    let without = pushed.iter().filter(|c| !c.missing(people).is_empty());
    Ok(without.map(Commit::origin).collect())
}

/// Make the commits `new` again with what each is missing of `people`, except
/// `kept` ones, and those on top of a changed one; the new ids by the old.
async fn rewrite(
    site: &dyn Site,
    worktree: &Path,
    new: &[Commit],
    kept: &HashSet<(String, String)>,
    people: &[Identity],
) -> Result<HashMap<String, String>> {
    let mut again: HashMap<String, String> = HashMap::new();
    for commit in new {
        let mut lines = commit.missing(people);
        if kept.contains(&commit.origin()) {
            lines.clear();
        }
        let moved = |p: &String| again.get(p).unwrap_or(p).clone();
        let parents: Vec<String> = commit.parents.iter().map(moved).collect();
        if !lines.is_empty() || parents != commit.parents {
            let id = commit_again(site, worktree, commit, &parents, &lines).await?;
            again.insert(commit.id.clone(), id);
        }
    }
    Ok(again)
}

impl Workspace {
    /// Give each new commit of the branch a `Co-authored-by` line for each of
    /// `people` it does not name yet. New are the commits on top of `base_ref`
    /// that none of `known` has (what is on the remote branch, whoever pushed
    /// it), also not under another id, as after a rebase: a commit that went
    /// out stays as it is. So does one that a merge brought in. Only messages
    /// change, never files, so nothing can conflict. True when a commit got a
    /// line.
    pub async fn add_co_authors(
        &self,
        worktree: &Path,
        base_ref: &str,
        known: &[String],
        people: &[Identity],
    ) -> Result<bool> {
        let site = &*self.site;
        let base = format!("^{base_ref}");
        let mut there = Vec::new();
        for rev in known {
            if self.has_commit(worktree, rev).await? {
                there.push(rev.clone());
            }
        }
        let kept = went_out(site, worktree, &base, &there, people).await?;
        let mut revs = vec!["--first-parent".to_owned(), "HEAD".to_owned(), base];
        revs.extend(there.iter().map(|rev| format!("^{rev}")));
        let new = commits(site, worktree, &revs).await?;
        let again = rewrite(site, worktree, &new, &kept, people).await?;
        let old = self.head(worktree).await?;
        let Some(head) = again.get(&old) else {
            return Ok(false);
        };
        let why = "amaru: name the co-authors";
        git(
            site,
            worktree,
            &["update-ref", "-m", why, "HEAD", head, &old],
        )
        .await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
