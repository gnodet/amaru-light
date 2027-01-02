//! Pre-fetched issue and PR context written to `.amaru/context/` in the
//! worktree so the agent has the full picture from its first turn, without
//! tool calls to fetch it. Everything in it is third-party text, so it goes
//! through the prompt guard before it is written.

use super::Job;
use crate::{
    forge::{Feedback, FeedbackKind, Issue, IssueComment, NotAnIssue, PullRequest},
    settings::GuardInput,
    site::Site,
};
use anyhow::{Context, Result};
use serde_json::json;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use super::profile::CONTEXT_DIR;

/// An issue the ticket's issue mentions, with its comments.
struct Referenced {
    number: u64,
    issue: Issue,
    comments: Vec<IssueComment>,
}

impl Job<'_> {
    /// Get the issue ready for an agent turn: fetch it with what it links
    /// to, screen the text with the guard, and write what passes to
    /// `.amaru/context/`, listing the files in `self.context_files`. Every
    /// turn that works on the issue goes through here, in the built-in steps
    /// and in workflow agent steps. A rejected issue stops the
    /// ticket, as on every other path. A comment or referenced issue that
    /// is rejected, or that the guard cannot check, is left out, so that a
    /// third party cannot stop the work with a comment.
    pub(super) async fn prepare_agent_input(&mut self) -> Result<()> {
        Box::pin(self.follow_build()).await?;
        let pr = self.context_pr().await?;
        Box::pin(self.prepare_input(pr.as_ref())).await
    }

    /// [`Self::prepare_agent_input`] with the ticket's pull request, which
    /// the caller already fetched, or `None` when it has none.
    pub(super) async fn prepare_input(&mut self, pr: Option<&PullRequest>) -> Result<()> {
        let worktree = self.context_root()?;
        if self.ticket.is_discussion() {
            // A discussion has no forge issue to fetch or screen: the agent
            // works from the topic (the ticket body, user-authored like
            // guidance) and the conversation so far, on the code as it is now.
            // Just clear stale context.
            self.refresh_discussion(&self.worktree()?).await?;
            return self.clear_context(&worktree).map(drop);
        }
        if self.ticket.backport_to().is_some() {
            Box::pin(self.write_backport_files()).await?;
            return self.write_context_pr(&ensure_dir(&worktree)?, pr);
        }
        if self.ticket.number_is_pr() {
            // There is no issue: the agent works from the pull request and
            // its feedback, which the review round or guidance writes.
            let text = format!("{}\n\n{}", self.ticket.title, self.ticket.body);
            self.screen_or_block(GuardInput::Review, "the pull request", &text)
                .await?;
            let dir = self.clear_context(&worktree)?;
            return self.write_context_pr(&dir, pr);
        }
        self.write_issue_input(&worktree, pr).await
    }

    /// The context for a ticket that works from an issue: the issue itself,
    /// the comments the agent may read and the issues they reference.
    async fn write_issue_input(&mut self, worktree: &Path, pr: Option<&PullRequest>) -> Result<()> {
        // `#N` names an issue of the issue's own repository: the fork's for a
        // fork issue.
        let item = self.ticket.forge_item();
        let repo = item.map_or_else(|| self.ticket.repo.clone(), |i| i.repo);
        let issue = self.svc.issue_of(&self.ticket).await?;
        Box::pin(self.screen_issue(&issue)).await?;
        let comments = self.issue_comments().await?;
        let comments = Box::pin(self.keep_passed_comments("the issue", &issue, comments)).await?;
        let refs = find_references(&issue.body, &comments, issue.number);
        let referenced = Box::pin(self.referenced(&repo, &refs, Some(&issue))).await?;
        let dir = self.clear_context(worktree)?;
        self.write_issue_context(&dir, &issue, &comments, &referenced)?;
        self.write_context_pr(&dir, pr)
    }

    /// The comments on the ticket's issue; none for a failed build that no
    /// issue reports.
    async fn issue_comments(&self) -> Result<Vec<IssueComment>> {
        match self.ticket.forge_item() {
            Some(item) => self.svc.source.all_comments(&item.repo, item.number).await,
            None => Ok(Vec::new()),
        }
    }

    /// Empty the worktree's context directory and forget the files it held.
    fn clear_context(&mut self, worktree: &Path) -> Result<PathBuf> {
        let dir = fresh_dir(worktree)?;
        self.context_files.clear();
        Ok(dir)
    }

    fn write_issue_context(
        &mut self,
        dir: &Path,
        issue: &Issue,
        comments: &[IssueComment],
        referenced: &[Referenced],
    ) -> Result<()> {
        write_issue(dir, issue)?;
        self.context_files.push("issue.md".into());
        if !comments.is_empty() {
            write_comments(dir, comments)?;
            self.context_files.push("issue-comments.md".into());
        }
        self.write_referenced(dir, referenced)
    }

    /// Write what the reviewers of a pull request read besides its code: its
    /// `feedback` so far, and the issues `refs` that the guard lets through.
    pub(super) async fn write_pull_files(
        &mut self,
        pr: &PullRequest,
        feedback: &[Feedback],
        refs: &[u64],
    ) -> Result<()> {
        let repo = self.ticket.repo.clone();
        let referenced = Box::pin(self.referenced(&repo, refs, None)).await?;
        let dir = fresh_dir(&self.worktree()?)?;
        self.context_files.clear();
        self.write_context_pr(&dir, Some(pr))?;
        if !feedback.is_empty() {
            write_pr_reviews(&dir, feedback)?;
            self.context_files.push("pr-reviews.md".into());
        }
        self.write_referenced(&dir, &referenced)
    }

    /// Write what the pull request changes, for a reviewer that cannot run
    /// `git`: its commits, its diff, and in a later round the diff since the
    /// commit reviewed `before`.
    pub(super) async fn write_change(&mut self, before: Option<&str>) -> Result<()> {
        let (worktree, base) = (self.worktree()?, self.base_ref()?);
        let dir = ensure_dir(&worktree)?;
        let (log, stat) = self.svc.workspace.summary(&worktree, &base).await?;
        std::fs::write(
            dir.join("pr-commits.md"),
            format!("# Commits\n\n{log}\n\n# Changed files\n\n```\n{stat}\n```\n"),
        )
        .context("cannot write pr-commits.md")?;
        self.context_files.push("pr-commits.md".into());
        // A reviewer without it would approve what it did not see.
        self.write_range(&dir, &format!("{base}...HEAD"), "pr-diff.md")
            .await?;
        let Some(before) = before else { return Ok(()) };
        // A rebase can have taken the commit away; the whole diff is enough.
        let range = format!("{before}..HEAD");
        match self.write_range(&dir, &range, SINCE_FILE).await {
            Err(e) => self.skip_context(&format!("`git diff {range}`"), &e),
            done => done,
        }
    }

    /// Write the diff of `range` to `file` in the context directory `dir`.
    async fn write_range(&mut self, dir: &Path, range: &str, file: &str) -> Result<()> {
        let (worktree, limit) = (self.worktree()?, MAX_REVIEW_DIFF_BYTES);
        let (diff, total) = self.svc.workspace.diff_of(&worktree, range, limit).await?;
        let title = format!("`git diff {range}`");
        if write_diff(&dir.join(file), &title, (&diff, total), limit)? {
            self.context_files.push(file.into());
        }
        Ok(())
    }

    fn write_referenced(&mut self, dir: &Path, referenced: &[Referenced]) -> Result<()> {
        for r in referenced {
            write_referenced_issue(dir, r.number, &r.issue, &r.comments)?;
            self.context_files
                .push(format!("referenced-issues/{}.md", r.number));
        }
        Ok(())
    }

    fn write_context_pr(&mut self, dir: &Path, pr: Option<&PullRequest>) -> Result<()> {
        if let Some(pr) = pr {
            write_pr(dir, pr)?;
            self.context_files.push("pr.md".into());
        }
        Ok(())
    }

    /// The comments the guard lets through, without Amaru's own notices and,
    /// unless `review.comments` is `anyone`, without those of strangers. They
    /// are left out before the guard sees them, so that a third party cannot
    /// steer the work, or pull in a referenced issue, by commenting on a
    /// labelled issue.
    async fn keep_passed_comments(
        &mut self,
        on: &str,
        people: &Issue,
        mut comments: Vec<IssueComment>,
    ) -> Result<Vec<IssueComment>> {
        let bot = self.svc.settings.daemon.bot_login.as_deref();
        comments.retain(|c| !crate::forge::notice::is_notice(c, bot));
        if !self.project.review.comments.trusts_anyone() {
            comments = self.keep_trusted(on, people, comments).await?;
        }
        let what = |c: &IssueComment| format!("comment {} by {} on {on}", c.id, c.author);
        self.keep_passed(GuardInput::Issue, comments, what, |c| c.body.as_str())
            .await
    }

    /// The comments of the people the ticket trusts (`trusts_author`) and of
    /// Amaru itself. Its login is only looked up when a comment is about to be
    /// left out.
    async fn keep_trusted(
        &self,
        on: &str,
        people: &Issue,
        comments: Vec<IssueComment>,
    ) -> Result<Vec<IssueComment>> {
        let trusted = |c: &IssueComment| self.trusts_author(people, &c.author);
        if comments.iter().all(trusted) {
            return Ok(comments);
        }
        let bot = self.own_account().await;
        let own = |c: &IssueComment| {
            let is_own = |b: &str| b.eq_ignore_ascii_case(&c.author);
            !c.author.is_empty() && bot.as_deref().is_some_and(is_own)
        };
        let (kept, left): (Vec<_>, Vec<_>) =
            comments.into_iter().partition(|c| trusted(c) || own(c));
        self.report_left_out(on, &left)?;
        Ok(kept)
    }

    /// Say once, on the ticket and in the daemon's log, whose comments on `on`
    /// the agent does not get, so that the operator can add them to
    /// the project's trusted people. The events tell what was said before.
    fn report_left_out(&self, on: &str, left: &[IssueComment]) -> Result<()> {
        const KIND: &str = "ISSUE_COMMENTS_IGNORED";
        let events = self.svc.store.events_of_kind(self.ticket.id, KIND)?;
        let said = |id: &str| {
            let mut ids = events
                .iter()
                .filter_map(|e| e.payload["comments"].as_array());
            ids.any(|ids| ids.iter().any(|i| i == id))
        };
        let new: Vec<&IssueComment> = left.iter().filter(|c| !said(&c.id)).collect();
        if new.is_empty() {
            return Ok(());
        }
        let ids: Vec<&str> = new.iter().map(|c| c.id.as_str()).collect();
        // A deleted account has no login to name.
        let named = new.iter().map(|c| c.author.as_str());
        let authors: BTreeSet<&str> = named.filter(|a| !a.is_empty()).collect();
        let list = self.project.provider().trusted_in();
        self.event(
            KIND,
            &json!({ "on": on, "authors": authors, "comments": ids, "list": list }),
        )?;
        self.log(&format!(
            "left {} comment(s) on {on} out of the agent's context: not from the reporter or an assignee of the ticket's issue, or somebody in `{list}`",
            ids.len()
        ));
        Ok(())
    }

    /// Whether `author` is someone the ticket trusts to add context through a
    /// comment: the reporter or an assignee of `people`, or somebody the
    /// settings name (`IssueProvider::trusts`). `people` is the ticket's own
    /// issue, also for the comments on an issue it references; only the review
    /// of a pull request, which has no issue, passes the referenced one itself.
    /// An empty author never matches.
    fn trusts_author(&self, people: &Issue, author: &str) -> bool {
        if author.is_empty() {
            return false;
        }
        let eq = |a: &str| a.eq_ignore_ascii_case(author);
        eq(&people.author) || people.assignees.iter().any(|a| eq(a)) || {
            let reviewers = &self.project.review.reviewers;
            self.project.provider().trusts(author, reviewers)
        }
    }

    /// Amaru's own login in the tracker: the one of the tracker's own account,
    /// or else `bot_login`, or else the account Amaru acts as on GitHub. Going on
    /// without it is safe: only Amaru's own comments are then missing from the
    /// context, and the log says what to set.
    async fn own_account(&self) -> Option<String> {
        if self.project.provider().account().is_some() {
            return self.tracker_account().await;
        }
        if let Some(login) = &self.svc.settings.daemon.bot_login {
            return Some(login.clone());
        }
        match self.svc.forge.login().await {
            Ok(login) => Some(login),
            // An app's token cannot ask who it is.
            Err(e) => {
                self.log(&format!(
                    "cannot tell which comments are Amaru's own, so the agent does not get them: set `bot_login` ({e:#})"
                ));
                None
            }
        }
    }

    /// Amaru's login on a tracker with accounts of its own, where `bot_login`,
    /// a GitHub login, may be somebody else.
    async fn tracker_account(&self) -> Option<String> {
        let account = self.svc.source.signed_in_as(&self.ticket.repo).await;
        account.unwrap_or_else(|e| {
            self.log(&format!(
                "cannot tell which comments are Amaru's own, so the agent does not get them ({e:#})"
            ));
            None
        })
    }

    /// The issues mentioned as `#N`, each with its comments, that the guard
    /// lets through. One that cannot be fetched is left out. `ticket_issue` is
    /// the issue the ticket works on, if it works on one.
    async fn referenced(
        &mut self,
        repo: &str,
        refs: &[u64],
        ticket_issue: Option<&Issue>,
    ) -> Result<Vec<Referenced>> {
        let mut found = Vec::with_capacity(refs.len());
        for &number in refs {
            if let Some(r) = Box::pin(self.one_referenced(repo, number, ticket_issue)).await? {
                found.push(r);
            }
        }
        Ok(found)
    }

    async fn one_referenced(
        &mut self,
        repo: &str,
        number: u64,
        ticket_issue: Option<&Issue>,
    ) -> Result<Option<Referenced>> {
        let what = format!("referenced issue #{number}");
        let Some(issue) = self.fetch_referenced(repo, number, &what).await? else {
            return Ok(None);
        };
        let text = format!("{}\n\n{}", issue.title, issue.body);
        if !Box::pin(self.passes_optional(GuardInput::Issue, &what, &text)).await? {
            return Ok(None);
        }
        let comments = match self.svc.source.all_comments(repo, number).await {
            Ok(comments) => comments,
            Err(e) => {
                self.skip_context(&format!("the comments of {what}"), &e)?;
                Vec::new()
            }
        };
        // The review of a pull request has no issue of its own: there, the
        // people of each issue it names count on that issue.
        let people = ticket_issue.unwrap_or(&issue);
        let comments = Box::pin(self.keep_passed_comments(&what, people, comments)).await?;
        Ok(Some(Referenced {
            number,
            issue,
            comments,
        }))
    }

    /// The referenced issue, unless it cannot be fetched or is a pull
    /// request.
    async fn fetch_referenced(&self, repo: &str, number: u64, what: &str) -> Result<Option<Issue>> {
        match self.svc.source.issue(repo, number).await {
            Ok(issue) => Ok(Some(issue)),
            Err(e) if e.downcast_ref::<NotAnIssue>().is_some() => {
                // Nothing went wrong: a pull request is just not an issue.
                self.log(&format!(
                    "#{number} is a pull request: left out of the context"
                ));
                Ok(None)
            }
            Err(e) => {
                self.skip_context(what, &e)?;
                Ok(None)
            }
        }
    }

    /// The ticket's pull request, when it has one that can be fetched.
    async fn context_pr(&self) -> Result<Option<PullRequest>> {
        let Some(pr) = self.ticket.pr() else {
            return Ok(None);
        };
        match self.svc.forge.pr(&pr.repo, pr.number).await {
            Ok(pr) => Ok(Some(pr)),
            Err(e) => {
                self.skip_context(&format!("pull request #{}", pr.number), &e)?;
                Ok(None)
            }
        }
    }

    /// Record that optional context was left out: the turn goes on without
    /// it, and the agent can still fetch it itself.
    pub(super) fn skip_context(&self, what: &str, e: &anyhow::Error) -> Result<()> {
        let error = format!("{e:#}");
        self.log(&format!("left {what} out of the agent's context: {error}"));
        self.event("CONTEXT_SKIPPED", &json!({ "what": what, "error": error }))
    }
}

/// Prepare the context directory with nothing an earlier turn wrote in
/// it, as a file left out this time must not stay readable; only its
/// `.gitignore` stays. Return its path.
pub(super) fn fresh_dir(worktree: &Path) -> Result<PathBuf> {
    let dir = ensure_dir(worktree)?;
    let entries =
        std::fs::read_dir(&dir).with_context(|| format!("cannot read {}", dir.display()))?;
    for entry in entries {
        let entry = entry?;
        if entry.file_name() == ".gitignore" {
            continue;
        }
        let path = entry.path();
        let removed = if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        removed.with_context(|| format!("cannot remove {}", path.display()))?;
    }
    Ok(dir)
}

/// On a remote host, copy the context staged under `root` on the server to
/// the host's worktree, replacing what an earlier turn left there. On the
/// daemon's machine the context is already in the worktree.
pub(super) async fn send(site: &dyn Site, worktree: &Path, root: &Path) -> Result<()> {
    if site.host().is_none() {
        return Ok(());
    }
    let files = collect(&root.join(CONTEXT_DIR))?;
    site.replace_dir(&worktree.join(CONTEXT_DIR), files).await
}

/// Every file under `dir`, by path relative to it, with its content; empty
/// when `dir` does not exist. What a remote host's worktree gets.
pub(super) fn collect(dir: &Path) -> Result<Vec<(String, Vec<u8>)>> {
    let mut files = Vec::new();
    if dir.is_dir() {
        collect_into(dir, dir, &mut files)?;
    }
    files.sort();
    Ok(files)
}

fn collect_into(root: &Path, dir: &Path, files: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            collect_into(root, &path, files)?;
            continue;
        }
        let name = path.strip_prefix(root)?.to_string_lossy().into_owned();
        let data =
            std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
        files.push((name, data));
    }
    Ok(())
}

/// Prepare the context directory and return its path.
pub fn ensure_dir(worktree: &Path) -> Result<PathBuf> {
    let dir = worktree.join(CONTEXT_DIR);
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let gitignore = dir.join(".gitignore");
    if !gitignore.exists() {
        std::fs::write(&gitignore, "*\n")?;
    }
    Ok(dir)
}

/// What a context file holds, for the manifest; empty when it has no short
/// description.
fn file_desc(f: &str) -> &'static str {
    match f {
        "issue.md" => "issue title, body, labels, assignees",
        "issue-comments.md" => "issue comments, without those Amaru left out",
        "pr.md" => "pull request metadata",
        "pr-reviews.md" => "reviews and comments on the pull request",
        "pr-diff.md" => "current diff",
        SINCE_FILE => "what changed since the last review",
        "pr-commits.md" => "its commits and changed files",
        "source-pr.md" => "the merged pull request to backport",
        "source-diff.md" => "what it changed on the branch it merged into",
        "branch-differences.md" => {
            "how the files it changed differed there from the branch to backport to"
        }
        other if other.starts_with("referenced-issues/") => "referenced issue",
        _ => "",
    }
}

/// Format the manifest of written files for the prompt.
pub fn manifest(files: &[String]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut out =
        String::from("`.amaru/context/` contains the pre-fetched issue context for this work:\n");
    for f in files {
        let desc = file_desc(f);
        if desc.is_empty() {
            out.push_str(&format!("- {f}\n"));
        } else {
            out.push_str(&format!("- {f} — {desc}\n"));
        }
    }
    out.push_str("Read these files instead of fetching context with `gh` or other tools.");
    out
}

pub fn write_issue(dir: &Path, issue: &Issue) -> Result<()> {
    let state = if issue.open { "open" } else { "closed" };
    let labels = if issue.labels.is_empty() {
        String::new()
    } else {
        format!("\n**Labels:** {}", issue.labels.join(", "))
    };
    let assignees = if issue.assignees.is_empty() {
        String::new()
    } else {
        format!("\n**Assignees:** {}", issue.assignees.join(", "))
    };
    let content = format!(
        "# {} (#{}, {}){}{}\n\n{}\n",
        issue.title,
        issue.number,
        state,
        labels,
        assignees,
        issue.body.trim()
    );
    std::fs::write(dir.join("issue.md"), content).context("cannot write issue.md")
}

pub fn write_comments(dir: &Path, comments: &[IssueComment]) -> Result<()> {
    if comments.is_empty() {
        let _ = std::fs::remove_file(dir.join("issue-comments.md"));
        return Ok(());
    }
    let mut content = String::from("# Issue comments\n\n");
    for c in comments {
        content.push_str(&format!(
            "## {} ({})\n\n{}\n\n",
            c.author,
            c.created_at,
            c.body.trim()
        ));
    }
    std::fs::write(dir.join("issue-comments.md"), content).context("cannot write issue-comments.md")
}

pub fn write_referenced_issue(
    dir: &Path,
    number: u64,
    issue: &Issue,
    comments: &[IssueComment],
) -> Result<()> {
    let subdir = dir.join("referenced-issues");
    std::fs::create_dir_all(&subdir)?;
    let state = if issue.open { "open" } else { "closed" };
    let mut content = format!(
        "# {} (#{}, {})\n\n{}\n",
        issue.title,
        number,
        state,
        issue.body.trim()
    );
    if !comments.is_empty() {
        content.push_str("\n## Comments\n\n");
        for c in comments {
            content.push_str(&format!(
                "### {} ({})\n\n{}\n\n",
                c.author,
                c.created_at,
                c.body.trim()
            ));
        }
    }
    std::fs::write(subdir.join(format!("{number}.md")), content)
        .with_context(|| format!("cannot write referenced-issues/{number}.md"))
}

pub fn write_pr(dir: &Path, pr: &PullRequest) -> Result<()> {
    let state = if pr.merged {
        "merged"
    } else if pr.open {
        "open"
    } else {
        "closed"
    };
    let sha = &pr.head_sha[..pr.head_sha.len().min(10)];
    let content = format!(
        "# Pull request #{} ({})\n\n\
         **URL:** {}\n\
         **Head:** {} ({})\n\
         **Mergeable:** {}\n",
        pr.number,
        state,
        pr.url,
        pr.head_ref,
        sha,
        pr.mergeable.map_or("unknown".into(), |m| m.to_string())
    );
    std::fs::write(dir.join("pr.md"), content).context("cannot write pr.md")
}

pub fn write_pr_reviews(dir: &Path, feedback: &[Feedback]) -> Result<()> {
    let reviews: Vec<&Feedback> = feedback
        .iter()
        .filter(|f| !matches!(f.kind, FeedbackKind::FailedCheck))
        .collect();
    if reviews.is_empty() {
        let _ = std::fs::remove_file(dir.join("pr-reviews.md"));
        return Ok(());
    }
    let mut content = String::from("# Pull request reviews and comments\n\n");
    for f in reviews {
        let place = f.place().map_or_else(String::new, |p| format!(" on {p}"));
        let approval = if f.in_approval() {
            ", in an approval"
        } else if f.asks_nothing() {
            ", in a dismissed review"
        } else {
            ""
        };
        content.push_str(&format!(
            "## {:?} by {}{place}{approval}\n\n{}\n\n",
            f.kind,
            f.author,
            f.body.trim()
        ));
    }
    std::fs::write(dir.join("pr-reviews.md"), content).context("cannot write pr-reviews.md")
}

/// The most of a diff the agent's context gets.
pub(super) const MAX_DIFF_BYTES: usize = 50_000;

/// What changed since the last review of a pull request.
pub(super) const SINCE_FILE: &str = "pr-diff-since-last-review.md";

/// The most of a pull request's diff its reviewers get: one without a shell has
/// nothing else to read it from.
const MAX_REVIEW_DIFF_BYTES: usize = 1_000_000;

/// Write `diff`, the start of a diff of `total` bytes, at most `limit` of them,
/// to `file`. `false` when there is nothing to write.
pub(super) fn write_diff(
    path: &Path,
    title: &str,
    (diff, total): (&str, usize),
    limit: usize,
) -> Result<bool> {
    if diff.trim().is_empty() {
        return Ok(false);
    }
    let (notice, body) = if total > diff.len() || diff.len() > limit {
        let end = (0..=limit.min(diff.len()))
            .rev()
            .find(|i| diff.is_char_boundary(*i))
            .unwrap_or(0);
        // At the top as well: not everyone reads such a file to its end.
        let notice = format!("**Truncated:** only the first {end} of {total} bytes are here.\n\n");
        let cut = format!("{}...\n\n(truncated, {total} bytes total)\n", &diff[..end]);
        (notice, cut)
    } else {
        (String::new(), diff.to_owned())
    };
    let content = format!("# {title}\n\n{notice}```diff\n{body}```\n");
    std::fs::write(path, content).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(true)
}

/// Write `diff`, the start of a diff of `total` bytes.
pub fn write_pr_diff(dir: &Path, diff: &str, total: usize) -> Result<()> {
    let path = dir.join("pr-diff.md");
    write_diff(&path, "Pull request diff", (diff, total), MAX_DIFF_BYTES)?;
    Ok(())
}

const MAX_REFERENCED_ISSUES: usize = 10;

/// Issue numbers referenced as `#NNN` in the body and comments. Not in a code
/// block, where GitHub links none either: a build log is full of `#12`.
pub fn find_references(body: &str, comments: &[IssueComment], own: u64) -> Vec<u64> {
    let mut found = Vec::new();
    extract_refs(body, own, &mut found);
    for c in comments {
        extract_refs(&c.body, own, &mut found);
    }
    found.truncate(MAX_REFERENCED_ISSUES);
    found
}

/// `text` without its fenced code blocks.
fn without_code(text: &str) -> String {
    let mut fence: Option<&str> = None;
    let mut kept = String::with_capacity(text.len());
    for line in text.lines() {
        let marks = fence_of(line);
        match (fence, marks) {
            (None, Some(open)) => fence = Some(open),
            (Some(open), Some(close)) if close.starts_with(open) && line.trim() == close => {
                fence = None;
            }
            (Some(_), _) => {}
            (None, None) => {
                kept.push_str(line);
                kept.push('\n');
            }
        }
    }
    kept
}

/// The three or more marks a code fence starts with, if `line` is one. Backticks
/// with another one after them on the line are inline code.
fn fence_of(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let end = line.find(|c| c != mark).unwrap_or(line.len());
    let inline = mark == '`' && line[end..].contains('`');
    (end >= 3 && !inline).then(|| &line[..end])
}

fn extract_refs(text: &str, own: u64, found: &mut Vec<u64>) {
    let text = &without_code(text);
    for (pos, _) in text.match_indices('#') {
        if pos > 0 && text.as_bytes()[pos - 1].is_ascii_alphanumeric() {
            continue;
        }
        let after = &text[pos + 1..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = digits.parse::<u64>()
            && n != own
            && n > 0
            && !found.contains(&n)
        {
            found.push(n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_issue_references() {
        let comments = [IssueComment {
            body: "see #3 and #4".into(),
            ..IssueComment::default()
        }];
        let refs = find_references("Depends on #1, see #2", &comments, 5);
        assert_eq!(refs, [1, 2, 3, 4]);
    }

    #[test]
    fn a_code_block_references_nothing() {
        let body = "See #1.\n````text\n#2 ERROR\n```\n#3 RUN\n````\nand #4\n~~~\n#5";
        assert_eq!(find_references(body, &[], 9), [1, 4]);
        let inline = "```cargo test``` fails, see #1\nand #2";
        assert_eq!(find_references(inline, &[], 9), [1, 2]);
    }

    #[test]
    fn skips_own_number_and_non_references() {
        let refs = find_references("fix #5, not a&# or word#7", &[], 5);
        assert!(refs.is_empty());
    }

    #[test]
    fn caps_at_max() {
        let body = (1..=20)
            .map(|n| format!("#{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        let refs = find_references(&body, &[], 0);
        assert_eq!(refs.len(), MAX_REFERENCED_ISSUES);
    }

    #[test]
    fn writes_issue_file() {
        let dir = tempfile::tempdir().unwrap();
        let issue = Issue {
            number: 42,
            title: "Fix the parser".into(),
            body: "It crashes on empty input".into(),
            labels: vec!["bug".into()],
            assignees: vec!["alice".into()],
            open: true,
            ..Issue::default()
        };
        write_issue(dir.path(), &issue).unwrap();
        let content = std::fs::read_to_string(dir.path().join("issue.md")).unwrap();
        assert!(content.contains("Fix the parser (#42, open)"));
        assert!(content.contains("**Labels:** bug"));
        assert!(content.contains("**Assignees:** alice"));
        assert!(content.contains("It crashes on empty input"));
    }

    #[test]
    fn writes_comments_file() {
        let dir = tempfile::tempdir().unwrap();
        let comments = vec![IssueComment {
            author: "bob".into(),
            body: "I can reproduce this".into(),
            created_at: "2024-01-01T00:00:00Z".into(),
            ..IssueComment::default()
        }];
        write_comments(dir.path(), &comments).unwrap();
        let content = std::fs::read_to_string(dir.path().join("issue-comments.md")).unwrap();
        assert!(content.contains("bob"));
        assert!(content.contains("I can reproduce this"));
    }

    #[test]
    fn writes_no_comments_file_when_empty() {
        let dir = tempfile::tempdir().unwrap();
        write_comments(dir.path(), &[]).unwrap();
        assert!(!dir.path().join("issue-comments.md").exists());
    }

    #[test]
    fn manifest_lists_written_files_with_descriptions() {
        let files = vec![
            "issue.md".into(),
            "issue-comments.md".into(),
            "referenced-issues/42.md".into(),
            "pr.md".into(),
        ];
        let m = manifest(&files);
        assert!(m.contains("- issue.md — issue title"));
        assert!(m.contains("- issue-comments.md — issue comments, without those Amaru left out"));
        assert!(m.contains("- referenced-issues/42.md — referenced issue"));
        assert!(m.contains("- pr.md — pull request metadata"));
        assert!(m.contains("Read these files instead of fetching"));
    }

    #[test]
    fn manifest_is_empty_when_no_files() {
        assert!(manifest(&[]).is_empty());
    }

    #[test]
    fn truncates_large_diffs() {
        let dir = tempfile::tempdir().unwrap();
        let big = "x".repeat(MAX_DIFF_BYTES + 1000);
        write_pr_diff(dir.path(), &big, big.len()).unwrap();
        let content = std::fs::read_to_string(dir.path().join("pr-diff.md")).unwrap();
        assert!(content.contains("truncated"));
        assert!(
            content
                .lines()
                .nth(2)
                .unwrap()
                .starts_with("**Truncated:**")
        );
        assert!(content.len() < MAX_DIFF_BYTES + 500);
    }
}
