//! Keeping the pull request to the change itself. The agent reports the
//! files that belong to its change; Amaru commits only those of the files
//! it leaves uncommitted, and before every push it sends back to the agent
//! any file the branch changes, or the agent left new in the worktree, that
//! the agent did not list. What the agent still leaves on the branch after
//! that, Amaru takes out itself.

use super::{Job, turn::Session};
use crate::{contract::Report, ticket::State};
use anyhow::Result;
use serde_json::json;

/// Turns the agent gets to keep unrelated files out of the branch, before
/// Amaru takes them out itself.
pub const MAX_SCOPE_TURNS: u32 = 2;

/// Whether `path` is one of `files`, or inside a directory listed there.
pub fn listed(path: &str, files: &[String]) -> bool {
    files.iter().any(|f| {
        let f = f.trim().trim_start_matches("./");
        let dir = f.trim_end_matches('/');
        !dir.is_empty()
            && (path == f
                || path == dir
                || path
                    .strip_prefix(dir)
                    .is_some_and(|rest| rest.starts_with('/')))
    })
}

/// Files the agent has not said anything about yet.
#[derive(Debug, Default, PartialEq, Eq)]
struct Unlisted {
    /// Files the branch changes that are not part of the change.
    committed: Vec<String>,
    /// New files in the worktree, neither committed nor set aside.
    untracked: Vec<String>,
}

impl Unlisted {
    const fn is_empty(&self) -> bool {
        self.committed.is_empty() && self.untracked.is_empty()
    }
}

impl Job<'_> {
    /// Remember the files the agent says belong to the change.
    pub(super) fn with_files(&mut self, report: Report) -> Report {
        self.remember_files(&report.files);
        report
    }

    /// Add the files an agent listed to the change's.
    pub(super) fn remember_files(&mut self, files: &[String]) {
        for file in files {
            let file = file.trim().trim_start_matches("./");
            if !file.is_empty() && !self.ticket.scope.files.iter().any(|f| f == file) {
                self.ticket.scope.files.push(file.to_owned());
            }
        }
    }

    /// Commit what the agent left uncommitted that belongs to the change:
    /// changes to tracked files, and the new files the agent listed. New
    /// files it did not list stay in the worktree for the push to ask about.
    pub(super) async fn commit_leftovers(&self, message: &str) -> Result<()> {
        let worktree = self.worktree()?;
        let files = &self.ticket.scope.files;
        let leftovers = self
            .svc
            .workspace
            .commit_leftovers(&worktree, message, |f| listed(f, files))
            .await?;
        if !leftovers.left.is_empty() {
            self.log(&format!(
                "left uncommitted, as not listed by the agent: {}",
                leftovers.left.join(", ")
            ));
        }
        Ok(())
    }

    /// Make sure the branch carries only the change before it is pushed.
    /// The state to go to instead of pushing, when the branch changed on
    /// the way and has to go through the checks again.
    pub(super) async fn keep_to_the_change(&mut self) -> Result<Option<State>> {
        let worktree = self.worktree()?;
        let start = self.svc.workspace.head(&worktree).await?;
        loop {
            let unlisted = self.unlisted().await?;
            if unlisted.is_empty() {
                break;
            }
            if self.ticket.scope.turns >= MAX_SCOPE_TURNS {
                self.leave_out(unlisted).await?;
                break;
            }
            self.remember_lease().await?;
            Box::pin(self.scope_turn(&unlisted)).await?;
        }
        let head = self.svc.workspace.head(&worktree).await?;
        Ok((head != start).then_some(State::Checking))
    }

    async fn unlisted(&self) -> Result<Unlisted> {
        let worktree = self.worktree()?;
        let t = &self.ticket;
        let ws = &self.svc.workspace;
        let committed = ws.changed(&worktree, &self.base_ref()?).await?;
        let untracked = ws.untracked(&worktree).await?;
        Ok(Unlisted {
            committed: committed
                .into_iter()
                .filter(|f| !listed(f, &t.scope.files))
                .collect(),
            untracked: untracked
                .into_iter()
                .filter(|f| !listed(f, &t.scope.files) && !t.scope.unrelated.contains(f))
                .collect(),
        })
    }

    /// One agent turn to say which of the unlisted files belong to the
    /// change and to take the others out of the branch.
    async fn scope_turn(&mut self, unlisted: &Unlisted) -> Result<()> {
        self.ticket.scope.turns += 1;
        let (committed, untracked) = (&unlisted.committed, &unlisted.untracked);
        self.log(&format!(
            "asking the agent about files it did not list: {}",
            [&committed[..], &untracked[..]].concat().join(", ")
        ));
        let what = json!({ "committed": committed, "untracked": untracked });
        self.event("SCOPE_CHECK", &what)?;
        let prompt = self.scope_prompt(unlisted)?;
        let report = self.turn(&self.agent()?, &prompt, Session::Ticket).await?;
        self.accept(report, State::Checking).await?;
        Box::pin(self.repair_history()).await?;
        self.commit_leftovers("Complete the agent's changes")
            .await?;
        // New files the agent saw and still did not list are not part of
        // the change: they are not asked about again.
        let worktree = self.worktree()?;
        let left = self.svc.workspace.untracked(&worktree).await?;
        self.set_aside(left.into_iter().filter(|f| untracked.contains(f)));
        self.save()
    }

    fn scope_prompt(&self, unlisted: &Unlisted) -> Result<String> {
        let base = self.base_ref()?;
        let branch = self.ticket.branch.clone().unwrap_or_default();
        let vars = [
            ("base", base.as_str()),
            ("branch", branch.as_str()),
            ("committed", &bullets(&unlisted.committed)),
            ("untracked", &bullets(&unlisted.untracked)),
        ];
        Ok(self.svc.prompts.render("scope", &vars))
    }

    /// The agent left files that are not part of the change on the branch:
    /// take them out with a commit of their own, and set aside the new
    /// files it left in the worktree. Never the whole change, though: an
    /// agent that lists none of the branch's files does not report them.
    async fn leave_out(&mut self, unlisted: Unlisted) -> Result<()> {
        let worktree = self.worktree()?;
        let base = self.base_ref()?;
        let files = &unlisted.committed;
        let changed = self.svc.workspace.changed(&worktree, &base).await?;
        if !files.is_empty() && changed.len() == files.len() {
            self.log("the agent lists none of the branch's files; pushing it as it is");
            self.event("SCOPE_UNKNOWN", &json!({ "files": files }))?;
        } else if !files.is_empty() {
            self.log(&format!(
                "taking files the agent did not list out of the branch: {}",
                files.join(", ")
            ));
            self.event("FILES_LEFT_OUT", &json!({ "files": files }))?;
            let message = "Leave out files unrelated to the change";
            let ws = &self.svc.workspace;
            ws.leave_out(&worktree, &base, files, message).await?;
        }
        self.set_aside(unlisted.committed.into_iter().chain(unlisted.untracked));
        self.save()
    }

    /// Remember `files` as not part of the change.
    fn set_aside(&mut self, files: impl IntoIterator<Item = String>) {
        let unrelated = &mut self.ticket.scope.unrelated;
        for file in files {
            if !unrelated.contains(&file) {
                unrelated.push(file);
            }
        }
    }
}

/// `files` as a Markdown list, or a line that says there are none.
fn bullets(files: &[String]) -> String {
    if files.is_empty() {
        return "(none)".into();
    }
    files
        .iter()
        .map(|f| format!("- `{f}`"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::listed;

    #[test]
    fn lists_files_and_directories() {
        let files = vec![
            "src/a.rs".to_owned(),
            "docs/".to_owned(),
            "./web".to_owned(),
        ];
        assert!(listed("src/a.rs", &files));
        assert!(!listed("src/a.rs.orig", &files));
        assert!(!listed("src/b.rs", &files));
        assert!(listed("docs/guide.md", &files));
        assert!(listed("web/app.js", &files));
        assert!(!listed("webby/app.js", &files));
        assert!(!listed("anything", &[" ".to_owned(), "/".to_owned()]));
    }
}
