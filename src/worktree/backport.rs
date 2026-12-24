//! Putting the change of a merged pull request on another branch.

use super::{WITHOUT_RERERE, Workspace, git, git_text, lines};
use crate::{forge::PullCommit, site::Site};
use anyhow::{Context, Result, bail};
use std::{collections::HashSet, path::Path};

/// The change of a merged pull request, as the base branch has it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// The commits to pick, oldest first.
    pub commits: Vec<String>,
    /// `commits` is one merge commit: its change is the one since its first
    /// parent.
    pub is_merge: bool,
    /// The commit of the base branch that the change went on top of.
    pub before: String,
    /// The last commit of the change.
    pub after: String,
}

impl Change {
    /// The options and commits of the `git` command that picks the change. `-x`
    /// names the commit each one comes from.
    fn args(&self) -> Vec<&str> {
        let mut args = vec!["cherry-pick", "-x"];
        if self.is_merge {
            args.extend(["-m", "1"]);
        }
        args.extend(self.commits.iter().map(String::as_str));
        args
    }

    /// The command that picks the change, for whoever does it by hand.
    pub fn command(&self) -> String {
        format!("git {}", self.args().join(" "))
    }
}

/// How picking a change went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picked {
    /// Every commit is on the branch, without those it had already.
    Clean,
    /// A commit conflicts in these files. The branch is as it was.
    Conflicts(Vec<String>),
}

/// Who wrote a commit and when: a squash or rebase merge keeps neither the id of
/// a commit nor, always, its message, but a rebase merge keeps this.
type Written = (String, i64);

fn written(commit: &PullCommit) -> Result<Written> {
    let at = chrono::DateTime::parse_from_rfc3339(&commit.authored_at)
        .with_context(|| format!("commit {} has no date", commit.sha))?;
    Ok((commit.author_email.to_lowercase(), at.timestamp()))
}

impl Workspace {
    /// What the pull request with the commits `own` put on its base branch when
    /// it merged as `merge`: with a merge commit, squashed, rebased or pushed.
    pub async fn merged_change(
        &self,
        worktree: &Path,
        merge: &str,
        own: &[PullCommit],
    ) -> Result<Change> {
        let line = git(
            &*self.site,
            worktree,
            &["rev-list", "--parents", "-n", "1", merge],
        )
        .await?;
        let ids: Vec<&str> = line.split_whitespace().collect();
        match ids.as_slice() {
            [merge, first, second] => {
                merge_commit(&*self.site, worktree, [merge, first, second]).await
            }
            [merge, _] => one_parent(&*self.site, worktree, merge, own).await,
            _ => bail!("{merge} is not a commit that merges a pull request"),
        }
    }

    /// What of `change` the branch does not have since `base_ref`, by the lines
    /// that `-x` adds: a pick that finished is not done again. One that a stopped
    /// daemon left halfway is taken back first, with every commit it had picked.
    pub async fn left_to_pick(
        &self,
        worktree: &Path,
        base_ref: &str,
        change: &Change,
    ) -> Result<Change> {
        self.abort(worktree).await?;
        self.abort_pick(worktree).await?;
        let range = format!("{base_ref}..HEAD");
        let log = git(&*self.site, worktree, &["log", "--format=%B", &range]).await?;
        let mut left = change.clone();
        left.commits
            .retain(|c| !log.contains(&format!("(cherry picked from commit {c})")));
        Ok(left)
    }

    /// Pick `change`, as [`Self::left_to_pick`] gives it, onto the worktree's
    /// HEAD. A commit that changes nothing there is left out. A pick that stops is taken back; one that stops for
    /// anything but a conflict is an error.
    pub async fn pick(&self, worktree: &Path, change: &Change) -> Result<Picked> {
        if change.commits.is_empty() {
            return Ok(Picked::Clean);
        }
        let mut args = change.args();
        loop {
            // Without `rerere`: a conflict resolved once, by an earlier run's
            // agent, would come back staged with nothing unmerged, and read
            // here as a failure instead of the conflict it is.
            let run = [&WITHOUT_RERERE[..], &args[..]].concat();
            let Err(error) = git(&*self.site, worktree, &run).await else {
                return Ok(Picked::Clean);
            };
            let unmerged = ["diff", "--name-only", "--diff-filter=U"];
            let files = lines(&git(&*self.site, worktree, &unmerged).await?);
            if files.is_empty() && self.stopped_on_empty(worktree).await? {
                args = vec!["cherry-pick", "--skip"];
                continue;
            }
            self.abort(worktree).await?;
            self.abort_pick(worktree).await?;
            if files.is_empty() {
                return Err(error);
            }
            return Ok(Picked::Conflicts(files));
        }
    }

    /// The diff from `base_ref` to what the base branch of `change` was before
    /// it, of the files that `change` touches: how the two branches differ there.
    /// Cut after about `limit` bytes, with the size of the whole.
    pub async fn differs(
        &self,
        worktree: &Path,
        base_ref: &str,
        change: &Change,
        limit: usize,
    ) -> Result<(String, usize)> {
        let range = format!("{}..{}", change.before, change.after);
        let touched = ["diff", "--name-only", "--no-renames", "-z", &range];
        let touched = git(&*self.site, worktree, &touched).await?;
        let files: Vec<&str> = touched.split('\0').filter(|f| !f.is_empty()).collect();
        if files.is_empty() {
            return Ok((String::new(), 0));
        }
        // Names as they are, not patterns.
        let options = [
            "--literal-pathspecs",
            "diff",
            base_ref,
            &change.before,
            "--",
        ];
        git_text(
            &*self.site,
            worktree,
            &[&options[..], &files].concat(),
            limit,
        )
        .await
    }
}

/// A merge commit brings the commits of its second parent. They are picked one by
/// one, unless some are merges themselves: then the merge commit is, as one.
async fn merge_commit(
    site: &dyn Site,
    worktree: &Path,
    [merge, first, second]: [&str; 3],
) -> Result<Change> {
    let range = format!("{first}..{second}");
    let merges = git(site, worktree, &["rev-list", "--merges", "--count", &range]).await?;
    let is_merge = merges.trim() != "0";
    let commits = if is_merge {
        vec![merge.to_owned()]
    } else {
        let order = ["rev-list", "--reverse", "--topo-order", &range];
        lines(&git(site, worktree, &order).await?)
    };
    Ok(Change {
        commits,
        is_merge,
        before: first.to_owned(),
        after: merge.to_owned(),
    })
}

/// A commit of the base branch.
struct Pushed {
    id: String,
    /// The ids of its parents, with spaces between.
    parents: String,
    by: Written,
}

/// The last `count` commits up to `merge`, newest first.
async fn history(
    site: &dyn Site,
    worktree: &Path,
    merge: &str,
    count: &str,
) -> Result<Vec<Pushed>> {
    let format = "--format=%H%x09%P%x09%at%x09%ae";
    let log = ["log", "--first-parent", "-n", count, format, merge];
    let log = git(site, worktree, &log).await?;
    let read = |line: &str| {
        let mut parts = line.splitn(4, '\t');
        let (id, parents) = (parts.next()?, parts.next()?);
        let at = parts.next()?.parse().ok()?;
        Some(Pushed {
            id: id.to_owned(),
            parents: parents.to_owned(),
            by: (parts.next()?.to_lowercase(), at),
        })
    };
    let read = log.lines().map(read).collect::<Option<_>>();
    read.context("git log answered something else")
}

/// A commit with one parent is the whole pull request squashed, or the last of
/// its commits after a rebase merge or a push. Those keep who wrote each and when,
/// which a squash does not.
async fn one_parent(
    site: &dyn Site,
    worktree: &Path,
    merge: &str,
    own: &[PullCommit],
) -> Result<Change> {
    let count = own.len().max(1).to_string();
    let own: HashSet<Written> = own.iter().map(written).collect::<Result<_>>()?;
    let log = history(site, worktree, merge, &count).await?;
    let mut commits = Vec::new();
    let mut before = String::new();
    for Pushed { id, parents, by } in log {
        if !commits.is_empty() && !own.contains(&by) {
            break;
        }
        if parents.contains(' ') {
            bail!("{id} is a merge commit that was pushed with the pull request");
        }
        commits.push(id);
        before = parents;
        // Squashed, or the only commit.
        if !own.contains(&by) {
            break;
        }
    }
    commits.reverse();
    Ok(Change {
        commits,
        is_merge: false,
        before,
        after: merge.to_owned(),
    })
}
