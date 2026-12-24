#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::expect_used, clippy::disallowed_methods)
)]
//! Where tickets come from and where pull requests go.
//!
//! `TicketSource` and `Forge` are separate so a ticket from one system (for
//! example Jira) can still end as a pull request on another (GitHub).

pub mod github;
mod issue;
pub mod jira;
pub mod provider;

pub use github::{Refused, is_not_found};
pub use issue::{IssueRef, Kind};
pub use provider::{Clients, IssueProvider};

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// An issue as the daemon needs it.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Issue {
    pub number: u64,
    /// The Jira key, such as `CAMEL-12345`, for an issue from Jira.
    #[serde(default)]
    pub key: Option<String>,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub milestone: Option<String>,
    /// The milestone's due date, as an RFC 3339 time.
    pub milestone_due: Option<String>,
    pub open: bool,
    pub created_at: String,
    /// Open issues this one depends on.
    pub blocked_by: Vec<u64>,
}

/// Which issues the autonomous mode picks up: any label, or the assignee.
#[derive(Clone, Debug, Default)]
pub struct Selector {
    pub labels: Vec<String>,
    pub assignee: Option<String>,
}

/// Where branches are pushed and pull requests are opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The repository the pull request is opened on.
    pub upstream: String,
    /// Set for fork-based contributions: the repository branches go to.
    pub fork: Option<String>,
}

impl Target {
    /// The repository that receives the pushed branches.
    pub fn push_repo(&self) -> &str {
        self.fork.as_deref().unwrap_or(&self.upstream)
    }

    /// The `head` of a pull request: `owner:branch` for forks.
    pub fn head(&self, branch: &str) -> String {
        let owner = self.push_repo().split('/').next().unwrap_or_default();
        format!("{owner}:{branch}")
    }
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PullRequest {
    pub number: u64,
    pub url: String,
    pub open: bool,
    pub merged: bool,
    /// The login that opened the pull request. Empty when the forge did not
    /// report it; a re-request then does not filter on it, and a 422 from
    /// requesting the author is still handled best-effort.
    #[serde(default)]
    pub author: String,
    pub head_sha: String,
    /// When the pull request last changed, as an RFC 3339 time. Used to gate
    /// the review-threads query, which has no ETag: an unchanged `updated_at`
    /// (with an unchanged head) lets the forge reuse the threads it last read.
    #[serde(default)]
    pub updated_at: String,
    /// How many line comments the pull request has. Also gates the
    /// review-threads query: GitHub does not always move `updated_at` for a
    /// line-comment reply, but this count rises with every one, so a reply is
    /// seen on the next tick rather than only after the refresh interval.
    #[serde(default)]
    pub review_comments: u64,
    /// The branch name of the pull request's head.
    #[serde(default)]
    pub head_ref: String,
    /// The repository the head branch lives on (`owner/name`).
    #[serde(default)]
    pub head_repo: String,
    /// Whether repo maintainers can push to the PR's head branch.
    #[serde(default)]
    pub maintainer_can_modify: bool,
    /// False when the pull request conflicts with its base branch; `None`
    /// while the forge has not worked it out yet.
    #[serde(default)]
    pub mergeable: Option<bool>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackKind {
    /// A submitted review with a body or "changes requested".
    Review,
    /// A comment on a line of the diff.
    LineComment,
    /// A comment on the pull request conversation.
    Comment,
    /// A failing check run.
    FailedCheck,
    /// The pull request conflicts with its base branch.
    Conflict,
}

/// One piece of feedback on a pull request.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Feedback {
    /// Stable across polls, used to remember what was handled.
    pub id: String,
    pub kind: FeedbackKind,
    pub author: String,
    /// Whether the author is a bot account (GitHub `Bot` type). Re-requesting a
    /// review from an app needs a different API, so these are skipped.
    #[serde(default)]
    pub author_is_bot: bool,
    pub body: String,
    pub path: Option<String>,
    pub line: Option<u64>,
    /// GitHub's global id of the review or comment, used to react to it.
    #[serde(default)]
    pub node_id: Option<String>,
    /// The `PRRT_...` review-thread node id, set for `LineComment` items so
    /// the thread can be resolved once the feedback is addressed. `None` for
    /// every other kind.
    #[serde(default)]
    pub thread_node_id: Option<String>,
    /// Whether the review thread of a `LineComment` is resolved. Always
    /// false for every other kind.
    #[serde(default)]
    pub thread_resolved: bool,
    /// The pull request it was left on, when that is not the one the ticket
    /// tracks: a takeover carries over the review its original pull request
    /// still waits on, and answers it there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_pr: Option<u64>,
}

/// The emoji the daemon puts on feedback it picks up.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reaction {
    /// React to nothing.
    Off,
    #[default]
    ThumbsUp,
    Eyes,
    Heart,
    Rocket,
    Hooray,
    Laugh,
}

impl Reaction {
    /// The name GitHub's GraphQL API uses.
    pub const fn github_name(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::ThumbsUp => Some("THUMBS_UP"),
            Self::Eyes => Some("EYES"),
            Self::Heart => Some("HEART"),
            Self::Rocket => Some("ROCKET"),
            Self::Hooray => Some("HOORAY"),
            Self::Laugh => Some("LAUGH"),
        }
    }
}

/// Whether a number refers to an issue or a pull request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefKind {
    #[default]
    Issue,
    PullRequest,
}

/// The result of resolving a reference.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, Serialize)]
pub struct ResolvedRef {
    pub kind: RefKind,
    pub title: String,
    pub author: String,
    pub open: bool,
    /// The configured project's repository (`owner/name`), so the dialog can
    /// find the project even when the input was a Jira key rather than a
    /// GitHub reference.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub repo: String,
    /// How the reference is named: `CAMEL-7`, `owner/name#7` for a
    /// `tickets_from` issue, or `owner/name#7` for a pull request.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Issue numbers this PR closes (`Fixes #N`, `Closes #N`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub closes: Vec<u64>,
    /// Open PR numbers that address this issue the way its kind is referenced
    /// (see `pr_addresses`): a closing keyword for a GitHub issue, the key in
    /// the title or body for Jira, `Tests for` for a `tickets_from` issue.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub existing_prs: Vec<u64>,
    /// Whether the daemon can push to at least one of `existing_prs`, so
    /// it can babysit it; any of them can be taken over.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub can_adopt: bool,
    /// True on positive evidence that adopting is *not* the daemon's own work,
    /// so the babysit-or-takeover choice is real: for a pull request, its author
    /// is known to differ from the account the daemon pushes as; for an issue,
    /// at least one of its existing pull requests lives outside the daemon's own
    /// repository. Drives the info box, not whether to hide the selector.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub external: bool,
    /// True on positive evidence that adopting *is* the daemon's own work, so
    /// babysit is implicit and the selector is hidden: for a pull request, its
    /// author is known to match the daemon's account; for an issue, it has
    /// existing pull requests and all of them are on the daemon's own
    /// repository. Stays false when ownership cannot be determined, so the
    /// dialog keeps the selector (and the takeover escape) in that case.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub own: bool,
    /// Whether repo maintainers can push to the PR's head branch.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub maintainer_can_modify: bool,
    /// An unfinished ticket that already covers this issue or PR.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing_ticket: Option<ExistingTicket>,
}

/// A ticket that already covers an issue or PR, surfaced in the resolve
/// response so the dialog can warn the user before they submit.
#[derive(Clone, Debug, Serialize)]
pub struct ExistingTicket {
    pub id: i64,
    pub state: String,
    /// The pull request the ticket waits for a person to choose babysit or
    /// takeover for: claiming with a mode settles it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub awaiting_mode: Option<u64>,
}

#[async_trait]
pub trait TicketSource: Send + Sync {
    /// Open issues matching the selector.
    async fn eligible(&self, repo: &str, selector: &Selector) -> Result<Vec<Issue>>;
    /// Open issues of a milestone, found by title or number.
    async fn milestone(&self, repo: &str, milestone: &str) -> Result<Vec<Issue>>;
    async fn issue(&self, repo: &str, number: u64) -> Result<Issue>;
    async fn comment(&self, repo: &str, number: u64, body: &str) -> Result<()>;
    async fn add_label(&self, repo: &str, number: u64, label: &str) -> Result<()>;
    async fn remove_label(&self, repo: &str, number: u64, label: &str) -> Result<()>;
    /// All comments on the issue, oldest first.
    async fn all_comments(&self, _repo: &str, _number: u64) -> Result<Vec<IssueComment>> {
        Ok(Vec::new())
    }
    /// Comments on the issue made or updated at or after `since`, an RFC
    /// 3339 time, oldest first: the comment at `since` itself is included,
    /// as GitHub's `since` does. Callers filter on `created_at` themselves,
    /// and the reviewer-comment cursor (`answers` in
    /// `src/scheduler/maintain.rs`) needs the comments made in the same
    /// second as `since`. A tracker that cannot tell who wrote a comment
    /// returns none.
    async fn comments_since(
        &self,
        _repo: &str,
        _number: u64,
        _since: &str,
    ) -> Result<Vec<IssueComment>> {
        Ok(Vec::new())
    }
    /// Tell whether a number is an issue or a pull request, with its title
    /// and author. The default treats everything as an issue.
    async fn resolve(&self, repo: &str, number: u64) -> Result<ResolvedRef> {
        let issue = self.issue(repo, number).await?;
        Ok(ResolvedRef {
            kind: RefKind::Issue,
            title: issue.title,
            open: issue.open,
            ..Default::default()
        })
    }
    /// Sign in to the tracker of `repo` and describe the account, or `None`
    /// when it has nothing to check (GitHub, checked through the forge).
    /// Used by the access check on the web page, its setup and `amaru doctor`,
    /// never per turn.
    async fn check_access(&self, _repo: &str) -> Result<Option<String>> {
        Ok(None)
    }
    /// Open a new issue on `repo`. Only GitHub can: the default refuses.
    async fn create_issue(&self, repo: &str, title: &str, body: &str) -> Result<Issue> {
        let _ = (title, body);
        anyhow::bail!("cannot create an issue on {repo}: not supported by this tracker")
    }
    /// Close an issue as completed, with `comment` posted on it first so the
    /// reason is there when people see it closed.
    async fn close_issue(&self, repo: &str, number: u64, comment: &str) -> Result<()> {
        let _ = comment;
        anyhow::bail!("cannot close {repo}#{number}: not supported by this tracker")
    }
    /// An open issue of `repo` whose body contains `marker`, so that a step
    /// that opens an issue can find the one it opened before instead of
    /// opening a second one.
    async fn find_issue(&self, repo: &str, marker: &str) -> Result<Option<Issue>> {
        let _ = marker;
        anyhow::bail!("cannot search the issues of {repo}: not supported by this tracker")
    }
}

/// A comment on an issue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueComment {
    pub id: String,
    pub author: String,
    pub body: String,
    /// When it was made, as an RFC 3339 time.
    pub created_at: String,
}

/// The fork of a target cannot be used, and retrying will not change that:
/// for example the repository exists but is not a fork of the upstream one.
#[derive(Debug)]
pub struct ForkError(pub String);

impl std::fmt::Display for ForkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ForkError {}

/// The number asked for as an issue is a pull request.
#[derive(Debug)]
pub struct NotAnIssue(pub String);

impl std::fmt::Display for NotAnIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is not an issue", self.0)
    }
}

impl std::error::Error for NotAnIssue {}

/// A repository as the authenticated user sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    /// `owner/name`, as the forge spells it.
    pub name: String,
    /// `None` when the forge names none.
    pub default_branch: Option<String>,
    /// `ADMIN`, `MAINTAIN`, `WRITE`, `TRIAGE` or `READ`.
    pub permission: Option<String>,
    pub private: bool,
    pub url: String,
}

#[async_trait]
pub trait Forge: Send + Sync {
    /// Whether the authenticated user can push to `repo`.
    async fn can_push(&self, repo: &str) -> Result<bool> {
        Ok(self.repo_access(repo).await? == Some(true))
    }
    /// What the authenticated user may do with `repo`: `None` when it cannot
    /// see it (it does not exist, or is private to it), else whether it can
    /// push to it. The default sees every repository and pushes to all.
    async fn repo_access(&self, _repo: &str) -> Result<Option<bool>> {
        Ok(Some(true))
    }
    /// Look a repository up; fails when the user cannot see it.
    async fn repository(&self, repo: &str) -> Result<Repository> {
        anyhow::bail!("this forge cannot look up {repo}")
    }
    /// The login the forge acts as.
    async fn login(&self) -> Result<String> {
        anyhow::bail!("this forge cannot tell which account it acts as")
    }
    /// Make sure the target's fork exists and is a fork of its upstream
    /// repository, creating it when it is missing. Does nothing without a
    /// fork. Safe to call before every step.
    async fn ensure_fork(&self, target: &Target) -> Result<()>;
    /// The pull request for a branch, open or not.
    async fn find_pr(&self, target: &Target, branch: &str) -> Result<Option<PullRequest>>;
    async fn open_pr(&self, target: &Target, pr: &NewPullRequest) -> Result<PullRequest>;
    async fn pr(&self, repo: &str, number: u64) -> Result<PullRequest>;
    /// Reviews, comments and failing checks on the pull request.
    async fn feedback(&self, repo: &str, pr: &PullRequest) -> Result<Vec<Feedback>>;
    /// Answer feedback: in its thread for line comments, otherwise on the PR.
    async fn reply(&self, repo: &str, pr: u64, to: &Feedback, body: &str) -> Result<()>;
    /// Comment on a pull request. Not [`TicketSource::comment`]: a project's
    /// tickets may come from Jira or another repository, where the pull
    /// request's number names some other issue.
    async fn comment_on_pr(&self, repo: &str, pr: u64, body: &str) -> Result<()>;
    /// Resolve a review thread once its feedback is addressed. The default
    /// does nothing, for forges with no review threads.
    async fn resolve_thread(&self, _thread_node_id: &str) -> Result<()> {
        Ok(())
    }
    /// Put an emoji on a review or comment. Reacting twice with the same
    /// emoji leaves one reaction.
    async fn react(&self, to: &Feedback, reaction: Reaction) -> Result<()>;
    /// Ask these people to review the pull request again. The default does
    /// nothing, for forges with no review requests.
    async fn request_review(&self, _repo: &str, _pr: u64, _reviewers: &[String]) -> Result<()> {
        Ok(())
    }
    /// Change the base branch of a pull request on the forge.
    async fn retarget_pr(&self, _repo: &str, _pr_number: u64, _new_base: &str) -> Result<()> {
        Ok(())
    }
    /// The commit `branch` points at in `repo`, or `None` when there is no
    /// such branch.
    async fn branch_head(&self, repo: &str, branch: &str) -> Result<Option<String>>;
    /// Delete `branch` from `repo`. True when it was deleted, false when it
    /// was gone already (GitHub answers 422 "Reference does not exist"),
    /// which counts as done.
    async fn delete_branch(&self, repo: &str, branch: &str) -> Result<bool>;
    /// Open pull requests of `repo` that address `issue`, each in the way its
    /// kind is referenced: a GitHub issue by a closing keyword and `#N`, a
    /// `tickets_from` issue by `Tests for owner/name#N`, a Jira issue by its
    /// key in the title or after a closing keyword. See [`pr_addresses`].
    async fn prs_for_issue(&self, repo: &str, issue: &IssueRef) -> Result<Vec<PullRequest>> {
        let _ = (repo, issue);
        Ok(Vec::new())
    }
    /// Labels on a pull request. Used by `maintain_adopted` instead of
    /// `TicketSource::issue`, which rejects PR numbers on plain GitHub
    /// projects. A forge that cannot tell fails: no labels would read as a
    /// person removing `amaru:blocked`, and unblock the ticket.
    async fn pr_labels(&self, repo: &str, pr_number: u64) -> Result<Vec<String>> {
        anyhow::bail!("this forge cannot read the labels of {repo}#{pr_number}")
    }
    /// Close a pull request without merging it, with `comment` posted on it
    /// first.
    async fn close_pr(&self, repo: &str, number: u64, comment: &str) -> Result<()> {
        let _ = comment;
        anyhow::bail!("cannot close {repo}#{number}: not supported by this forge")
    }
    /// Bring `branch` of the fork `fork` up to the same branch of the
    /// repository it was forked from, so that a pull request from the fork
    /// does not show upstream's newer commits as its own. Fails with
    /// [`ForkDiverged`] when the fork's branch has commits upstream lacks:
    /// GitHub then either refuses on a conflict, leaving
    /// the branch as it was, or merges upstream in with a merge commit, which
    /// leaves the branch different from upstream's. A fork branch that is
    /// not behind upstream is left as it is, even with commits of its own:
    /// GitHub answers that there is nothing to merge.
    async fn sync_fork(&self, fork: &str, branch: &str) -> Result<()> {
        anyhow::bail!("cannot sync {branch} of {fork}: not supported by this forge")
    }
    /// Whether `repo` has its issues turned on.
    async fn issues_enabled(&self, repo: &str) -> Result<bool> {
        anyhow::bail!("cannot tell whether {repo} has issues: not supported by this forge")
    }
}

/// A fork sync could not make the fork's `branch` the same as upstream's,
/// because the fork has commits upstream lacks: `merged` when the forge
/// merged upstream in with a merge commit, otherwise it refused on a conflict
/// and left the branch as it was. Retrying does not help: a person must
/// reset the branch, so the lifecycle stops the ticket on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkDiverged {
    pub fork: String,
    pub branch: String,
    pub merged: bool,
}

impl ForkDiverged {
    pub fn error(fork: &str, branch: &str, merged: bool) -> anyhow::Error {
        Self {
            fork: fork.to_owned(),
            branch: branch.to_owned(),
            merged,
        }
        .into()
    }
}

impl std::fmt::Display for ForkDiverged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { fork, branch, .. } = self;
        let what = if self.merged {
            "GitHub merged upstream into it with a merge commit"
        } else {
            "merging upstream into it conflicts"
        };
        write!(
            f,
            "cannot bring {branch} of the fork {fork} up to upstream: it has commits upstream does not have and {what}; reset it to upstream's {branch} by hand"
        )
    }
}

impl std::error::Error for ForkDiverged {}

/// Sends each project's ticket calls to its tracker: Jira for the
/// repositories that have one, GitHub for every other.
#[derive(Clone)]
pub struct Trackers {
    default: Arc<dyn TicketSource>,
    by_repo: Vec<Route>,
}

/// The tracker of one repository.
#[derive(Clone)]
struct Route {
    /// Lowercase `owner/name`.
    repo: String,
    source: Arc<dyn TicketSource>,
    /// The repository the tracker reads instead, when the tickets come from
    /// another one.
    from: Option<String>,
}

impl std::fmt::Debug for Trackers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let repos: Vec<&str> = self.by_repo.iter().map(|r| r.repo.as_str()).collect();
        f.debug_struct("Trackers")
            .field("by_repo", &repos)
            .finish_non_exhaustive()
    }
}

impl Trackers {
    pub fn new(default: Arc<dyn TicketSource>) -> Self {
        Self {
            default,
            by_repo: Vec::new(),
        }
    }
    /// Use `source` for the tickets of `repo`.
    #[must_use]
    pub fn with(mut self, repo: &str, source: Arc<dyn TicketSource>) -> Self {
        self.by_repo.push(Route {
            repo: repo.to_lowercase(),
            source,
            from: None,
        });
        self
    }

    /// Take the tickets of `repo` from the repository `from`, through
    /// `source`: every call for `repo` goes to `from` instead.
    #[must_use]
    pub fn redirect(mut self, repo: &str, from: &str, source: Arc<dyn TicketSource>) -> Self {
        self.by_repo.push(Route {
            repo: repo.to_lowercase(),
            source,
            from: Some(from.to_owned()),
        });
        self
    }

    /// The tracker for `repo`, and the repository it reads.
    fn of<'a>(&'a self, repo: &'a str) -> (&'a dyn TicketSource, &'a str) {
        let lower = repo.to_lowercase();
        self.by_repo
            .iter()
            .find(|r| r.repo == lower)
            .map_or((self.default.as_ref(), repo), |r| {
                (r.source.as_ref(), r.from.as_deref().unwrap_or(repo))
            })
    }
}

#[async_trait]
impl TicketSource for Trackers {
    async fn eligible(&self, repo: &str, selector: &Selector) -> Result<Vec<Issue>> {
        let (source, repo) = self.of(repo);
        source.eligible(repo, selector).await
    }
    async fn milestone(&self, repo: &str, milestone: &str) -> Result<Vec<Issue>> {
        let (source, repo) = self.of(repo);
        source.milestone(repo, milestone).await
    }
    async fn issue(&self, repo: &str, number: u64) -> Result<Issue> {
        let (source, repo) = self.of(repo);
        source.issue(repo, number).await
    }
    async fn comment(&self, repo: &str, number: u64, body: &str) -> Result<()> {
        let (source, repo) = self.of(repo);
        source.comment(repo, number, body).await
    }
    async fn add_label(&self, repo: &str, number: u64, label: &str) -> Result<()> {
        let (source, repo) = self.of(repo);
        source.add_label(repo, number, label).await
    }
    async fn remove_label(&self, repo: &str, number: u64, label: &str) -> Result<()> {
        let (source, repo) = self.of(repo);
        source.remove_label(repo, number, label).await
    }
    async fn all_comments(&self, repo: &str, number: u64) -> Result<Vec<IssueComment>> {
        let (source, repo) = self.of(repo);
        source.all_comments(repo, number).await
    }
    async fn comments_since(
        &self,
        repo: &str,
        number: u64,
        since: &str,
    ) -> Result<Vec<IssueComment>> {
        let (source, repo) = self.of(repo);
        source.comments_since(repo, number, since).await
    }
    async fn resolve(&self, repo: &str, number: u64) -> Result<ResolvedRef> {
        let (source, repo) = self.of(repo);
        source.resolve(repo, number).await
    }
    async fn check_access(&self, repo: &str) -> Result<Option<String>> {
        let (source, repo) = self.of(repo);
        source.check_access(repo).await
    }
    async fn create_issue(&self, repo: &str, title: &str, body: &str) -> Result<Issue> {
        let (source, repo) = self.of(repo);
        source.create_issue(repo, title, body).await
    }
    async fn close_issue(&self, repo: &str, number: u64, comment: &str) -> Result<()> {
        let (source, repo) = self.of(repo);
        source.close_issue(repo, number, comment).await
    }
    async fn find_issue(&self, repo: &str, marker: &str) -> Result<Option<Issue>> {
        let (source, repo) = self.of(repo);
        source.find_issue(repo, marker).await
    }
}

/// What a new pull request contains.
#[derive(Clone, Debug)]
pub struct NewPullRequest {
    pub branch: String,
    pub base: String,
    pub title: String,
    pub body: String,
}

/// Find "Depends on #12" or "Blocked by #12" in an issue body.
pub fn body_dependencies(body: &str) -> Vec<u64> {
    let lower = body.to_lowercase();
    let mut found = Vec::new();
    for marker in ["depends on #", "blocked by #"] {
        for (at, _) in lower.match_indices(marker) {
            let digits: String = lower[at + marker.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            if let Ok(n) = digits.parse()
                && !found.contains(&n)
            {
                found.push(n);
            }
        }
    }
    found
}

/// Find issue numbers closed by a PR body (`Fixes #12`, `Closes #7`, etc.).
/// Shares the keyword list and word-boundary rule with [`pr_addresses`], so the
/// two agree on what a closing keyword is (`hot-fix #5` is not one).
pub fn body_closes(body: &str) -> Vec<u64> {
    let lower = body.to_lowercase();
    let mut found = Vec::new();
    for keyword in CLOSING_KEYWORDS {
        for after in spans_after(&lower, keyword) {
            if let Some(rest) = after.strip_prefix('#') {
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                if let Ok(n) = digits.parse()
                    && !found.contains(&n)
                {
                    found.push(n);
                }
            }
        }
    }
    found
}

/// Closing keywords a pull request body uses to link an issue, lowercase.
const CLOSING_KEYWORDS: [&str; 9] = [
    "fixes", "fixed", "fix", "closes", "closed", "close", "resolves", "resolved", "resolve",
];

/// A byte that keeps a word going: a letter, digit or `-`, so `hot-fix` and
/// `app-12` are single tokens. Matches the trailing class of [`word_at_start`].
const fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

/// For each standalone occurrence of `keyword` in `body` (already lowercase),
/// the text right after it, trimmed of leading whitespace. The keyword must
/// start on a word boundary, so it is not matched inside `hotfix` or `hot-fix`.
fn spans_after<'a>(body: &'a str, keyword: &str) -> impl Iterator<Item = &'a str> {
    let len = keyword.len();
    body.match_indices(keyword)
        .filter(move |(at, _)| *at == 0 || !is_word_byte(body.as_bytes()[at - 1]))
        .map(move |(at, _)| body[at + len..].trim_start())
}

/// For each closing keyword standing on its own in `body` (already lowercase),
/// the text right after it, trimmed.
fn after_closing_keywords(body: &str) -> Vec<&str> {
    CLOSING_KEYWORDS
        .iter()
        .flat_map(|keyword| spans_after(body, keyword))
        .collect()
}

/// Whether `text` begins with `token` followed by a word boundary, so `app-1`
/// does not match inside `app-12`. A trailing digit, letter or `-` keeps the
/// token going; anything else (or the end) ends it.
fn word_at_start(text: &str, token: &str) -> bool {
    match text.strip_prefix(token) {
        Some(rest) => !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-'),
        None => false,
    }
}

/// Whether a pull request with this `title` and `body`, opened on `repo`,
/// addresses `issue`. Pure, so the real forge and the test double share it and
/// the fake cannot accept what GitHub would refuse. Inputs are matched, never
/// trusted: they are not put in a prompt. `web` is the GitHub instance's
/// address, such as `https://github.com`, which issue URLs start with.
pub fn pr_addresses(title: &str, body: &str, repo: &str, issue: &IssueRef, web: &str) -> bool {
    let body = body.to_lowercase();
    let web = web.to_lowercase();
    match issue {
        IssueRef::GitHub(n) => closes_github(&body, &repo.to_lowercase(), *n, &web),
        IssueRef::External { repo: from, number } => {
            tests_external(&body, &from.to_lowercase(), *number, &web)
        }
        // A pull request inside the fork that closes the fork's issue.
        IssueRef::Fork { repo: fork, number } => {
            closes_github(&body, &fork.to_lowercase(), *number, &web)
        }
        IssueRef::Jira(key) => mentions_jira(&title.to_lowercase(), &body, &key.to_lowercase()),
    }
}

/// A GitHub issue of the pull request's own repository: a closing keyword
/// followed by `#N`, `{repo}#N`, or the issue's URL. The same repository only,
/// so `other/repo#N` (another repository's issue) is not accepted.
fn closes_github(body: &str, repo: &str, n: u64, web: &str) -> bool {
    let hash_n = format!("#{n}");
    let repo_ref = format!("{repo}#{n}");
    let url = format!("{web}/{repo}/issues/{n}");
    let refs = [repo_ref.as_str(), url.as_str(), hash_n.as_str()];
    after_closing_keywords(body)
        .iter()
        .any(|after| refs.iter().any(|r| ends_number(after, r)))
}

/// A `tickets_from` issue or pull request of the source repository `from`: a
/// closing keyword or `Tests for`, followed by `{from}#N` or its URL.
fn tests_external(body: &str, from: &str, n: u64, web: &str) -> bool {
    let repo_ref = format!("{from}#{n}");
    let issue_url = format!("{web}/{from}/issues/{n}");
    let pull_url = format!("{web}/{from}/pull/{n}");
    let refs = [repo_ref.as_str(), issue_url.as_str(), pull_url.as_str()];
    let matches = |after: &str| refs.iter().any(|r| ends_number(after, r));
    after_closing_keywords(body).iter().any(|a| matches(a))
        || spans_after(body, "tests for").any(matches)
}

/// A Jira issue: the title starts with the key (`APP-1:`, `APP-1 `, `[APP-1]`),
/// or a closing keyword is followed by the key, its Markdown link `[KEY](`, or a
/// browse URL ending in `/browse/KEY`.
fn mentions_jira(title: &str, body: &str, key: &str) -> bool {
    let bare = title.trim_start();
    let bare = bare.strip_prefix('[').unwrap_or(bare);
    if word_at_start(bare, key) {
        return true;
    }
    let md = format!("[{key}](");
    let browse = format!("/browse/{key}");
    after_closing_keywords(body).iter().any(|after| {
        word_at_start(after, key)
            || after.starts_with(&md)
            || after.split_once(&browse).is_some_and(|(_, rest)| {
                !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-')
            })
    })
}

/// Whether `after` begins with `reference` and does not run straight into
/// another digit, so `#5` does not match `#50`.
fn ends_number(after: &str, reference: &str) -> bool {
    match after.strip_prefix(reference) {
        Some(rest) => !rest.starts_with(|c: char| c.is_ascii_digit()),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GH: &str = "https://github.com";

    /// Whether the pull request addresses `issue` on github.com.
    fn on_dotcom(title: &str, body: &str, repo: &str, issue: &IssueRef) -> bool {
        pr_addresses(title, body, repo, issue, GH)
    }

    #[test]
    fn github_prs_match_same_repo_closing_references() {
        let issue = IssueRef::GitHub(5);
        assert!(on_dotcom("", "Fixes #5", "me/app", &issue));
        assert!(on_dotcom("", "closes me/app#5", "me/app", &issue));
        assert!(on_dotcom(
            "",
            "Resolves https://github.com/me/app/issues/5",
            "me/app",
            &issue
        ));
        // Case-insensitive on the repository.
        assert!(on_dotcom("", "Fixes ME/App#5", "me/app", &issue));
        // Another repository's issue, or a different number, do not.
        assert!(!on_dotcom("", "Fixes other/app#5", "me/app", &issue));
        assert!(!on_dotcom("", "Fixes #50", "me/app", &issue));
        assert!(!on_dotcom("", "see #5", "me/app", &issue));
        // A keyword inside a word is not a closing keyword.
        assert!(!on_dotcom("", "hotfix #5", "me/app", &issue));
        assert!(!on_dotcom("", "hot-fix #5", "me/app", &issue));
    }

    #[test]
    fn issue_urls_are_matched_on_the_configured_github_instance() {
        let issue = IssueRef::GitHub(5);
        let ghes = "https://GitHub.Example.com";
        let on_ghes = "Fixes https://github.example.com/me/app/issues/5";
        let dotcom = "Fixes https://github.com/me/app/issues/5";
        assert!(pr_addresses("", on_ghes, "me/app", &issue, ghes));
        assert!(!pr_addresses("", dotcom, "me/app", &issue, ghes));
        assert!(!on_dotcom("", on_ghes, "me/app", &issue));
        let external = IssueRef::External {
            repo: "org/lib".into(),
            number: 5,
        };
        let tests = "Tests for https://github.example.com/org/lib/pull/5";
        assert!(pr_addresses("", tests, "org/lib-tests", &external, ghes));
        assert!(!on_dotcom("", tests, "org/lib-tests", &external));
    }

    #[test]
    fn fork_prs_close_the_fork_issue() {
        let issue = IssueRef::Fork {
            repo: "bot/app".into(),
            number: 5,
        };
        assert_eq!(issue.pr_repo("me/app"), "bot/app");
        assert!(on_dotcom("", "Fixes #5", "bot/app", &issue));
        assert!(on_dotcom("", "Closes Bot/App#5", "bot/app", &issue));
        // The upstream issue with the same number is another issue.
        assert!(!on_dotcom("", "Fixes me/app#5", "bot/app", &issue));
        assert!(!on_dotcom("", "Refs #5", "bot/app", &issue));
    }

    #[test]
    fn external_prs_match_tests_for_the_source_repository() {
        let issue = IssueRef::External {
            repo: "org/lib".into(),
            number: 5,
        };
        assert!(on_dotcom(
            "",
            "Tests for org/lib#5",
            "org/lib-tests",
            &issue
        ));
        assert!(on_dotcom(
            "",
            "Tests for https://github.com/org/lib/pull/5",
            "org/lib-tests",
            &issue
        ));
        assert!(on_dotcom("", "Fixes org/lib#5", "org/lib-tests", &issue));
        // A bare `#5` names this repository, not the source one.
        assert!(!on_dotcom("", "Fixes #5", "org/lib-tests", &issue));
        // `tests for` must stand on its own word, not end a longer one.
        assert!(!on_dotcom(
            "",
            "protests for org/lib#5",
            "org/lib-tests",
            &issue
        ));
    }

    #[test]
    fn jira_prs_match_the_key_in_title_or_closing_reference() {
        let issue = IssueRef::Jira("APP-1".into());
        assert!(on_dotcom("APP-1: do the thing", "", "me/app", &issue));
        assert!(on_dotcom("[APP-1] do the thing", "", "me/app", &issue));
        assert!(on_dotcom(
            "do the thing",
            "Fixes [APP-1](https://jira/browse/APP-1)",
            "me/app",
            &issue
        ));
        assert!(on_dotcom("do the thing", "Closes APP-1", "me/app", &issue));
        // A closing keyword followed by a Jira browse URL for the key.
        assert!(on_dotcom(
            "do the thing",
            "Fixes https://issues.apache.org/jira/browse/APP-1",
            "me/app",
            &issue
        ));
        // A longer key, a GitHub-style reference, or a mere mention do not.
        assert!(!on_dotcom("APP-12: other", "", "me/app", &issue));
        assert!(!on_dotcom("do the thing", "Fixes #1", "me/app", &issue));
        assert!(!on_dotcom("see APP-1 for context", "", "me/app", &issue));
        assert!(!on_dotcom(
            "do the thing",
            "Fixes https://issues.apache.org/jira/browse/APP-12",
            "me/app",
            &issue
        ));
    }

    #[test]
    fn fork_targets_push_to_the_fork() {
        let direct = Target {
            upstream: "org/app".into(),
            fork: None,
        };
        assert_eq!(direct.push_repo(), "org/app");
        assert_eq!(direct.head("amaru/1-x"), "org:amaru/1-x");
        let fork = Target {
            upstream: "org/app".into(),
            fork: Some("bot/app".into()),
        };
        assert_eq!(fork.push_repo(), "bot/app");
        assert_eq!(fork.head("amaru/1-x"), "bot:amaru/1-x");
    }

    #[test]
    fn finds_dependencies_in_the_body() {
        let body = "Depends on #12.\nAlso blocked by #7 and depends on #12";
        assert_eq!(body_dependencies(body), [12, 7]);
        assert!(body_dependencies("see #3").is_empty());
    }

    #[test]
    fn finds_closed_issues_in_the_body() {
        assert_eq!(body_closes("Fixes #12 and closes #7"), [12, 7]);
        assert_eq!(body_closes("Resolves #5"), [5]);
        assert_eq!(body_closes("fix #3"), [3]);
        assert!(body_closes("see #3").is_empty());
        assert!(body_closes("depends on #3").is_empty());
        assert!(
            body_closes("prefix #3").is_empty(),
            "must not match inside words"
        );
        assert!(body_closes("hotfix #3").is_empty());
    }

    /// Records the repository of every call.
    #[derive(Default)]
    struct Seen(std::sync::Mutex<Vec<String>>);

    impl Seen {
        fn saw(&self, repo: &str) -> Result<()> {
            self.0.lock().unwrap().push(repo.to_owned());
            Ok(())
        }
    }

    #[async_trait]
    impl TicketSource for Seen {
        async fn eligible(&self, repo: &str, _: &Selector) -> Result<Vec<Issue>> {
            self.saw(repo).map(|()| Vec::new())
        }
        async fn milestone(&self, repo: &str, _: &str) -> Result<Vec<Issue>> {
            self.saw(repo).map(|()| Vec::new())
        }
        async fn issue(&self, repo: &str, _: u64) -> Result<Issue> {
            self.saw(repo)?;
            anyhow::bail!("not needed")
        }
        async fn comment(&self, repo: &str, _: u64, _: &str) -> Result<()> {
            self.saw(repo)
        }
        async fn add_label(&self, repo: &str, _: u64, _: &str) -> Result<()> {
            self.saw(repo)
        }
        async fn remove_label(&self, repo: &str, _: u64, _: &str) -> Result<()> {
            self.saw(repo)
        }
        async fn create_issue(&self, repo: &str, _: &str, _: &str) -> Result<Issue> {
            self.saw(repo).map(|()| Issue::default())
        }
        async fn close_issue(&self, repo: &str, _: u64, _: &str) -> Result<()> {
            self.saw(repo)
        }
    }

    #[tokio::test]
    async fn trackers_forward_the_issue_writes_to_the_repository_they_read() {
        let (default, tests) = (Arc::new(Seen::default()), Arc::new(Seen::default()));
        let trackers =
            Trackers::new(default.clone()).redirect("org/tests", "org/lib", tests.clone());
        trackers.create_issue("org/tests", "t", "b").await.unwrap();
        trackers.close_issue("org/tests", 1, "done").await.unwrap();
        trackers.close_issue("org/app", 2, "done").await.unwrap();
        assert_eq!(*tests.0.lock().unwrap(), ["org/lib", "org/lib"]);
        assert_eq!(*default.0.lock().unwrap(), ["org/app"]);
        // A tracker that does not implement a call refuses it, naming the
        // repository it was sent to.
        let error = trackers.find_issue("org/tests", "m").await.unwrap_err();
        let message = error.to_string();
        assert!(message.contains("org/lib"), "{message}");
        assert!(message.contains("not supported"), "{message}");
    }

    /// A tracker that signs in as `bot`.
    struct SignsIn;

    #[async_trait]
    impl TicketSource for SignsIn {
        async fn eligible(&self, _: &str, _: &Selector) -> Result<Vec<Issue>> {
            Ok(Vec::new())
        }
        async fn milestone(&self, _: &str, _: &str) -> Result<Vec<Issue>> {
            Ok(Vec::new())
        }
        async fn issue(&self, _: &str, _: u64) -> Result<Issue> {
            anyhow::bail!("not needed")
        }
        async fn comment(&self, _: &str, _: u64, _: &str) -> Result<()> {
            Ok(())
        }
        async fn add_label(&self, _: &str, _: u64, _: &str) -> Result<()> {
            Ok(())
        }
        async fn remove_label(&self, _: &str, _: u64, _: &str) -> Result<()> {
            Ok(())
        }
        async fn check_access(&self, _: &str) -> Result<Option<String>> {
            Ok(Some("signed in as bot".into()))
        }
    }

    #[tokio::test]
    async fn checks_access_only_on_the_tracker_of_the_repository() {
        let trackers = Trackers::new(Arc::new(Seen::default())).with("org/Jira", Arc::new(SignsIn));
        let found = trackers.check_access("org/jira").await.unwrap();
        assert_eq!(found.as_deref(), Some("signed in as bot"));
        assert_eq!(trackers.check_access("org/app").await.unwrap(), None);
    }

    #[tokio::test]
    async fn redirected_trackers_read_the_other_repository() {
        let (default, tests) = (Arc::new(Seen::default()), Arc::new(Seen::default()));
        let trackers =
            Trackers::new(default.clone()).redirect("org/Tests", "org/lib", tests.clone());
        trackers.comment("org/tests", 1, "hi").await.unwrap();
        trackers.add_label("org/tests", 1, "x").await.unwrap();
        trackers.comment("org/app", 2, "hi").await.unwrap();
        assert_eq!(*tests.0.lock().unwrap(), ["org/lib", "org/lib"]);
        assert_eq!(*default.0.lock().unwrap(), ["org/app"]);
    }
}
