#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::expect_used, clippy::disallowed_methods)
)]
//! Where tickets come from and where pull requests go.
//!
//! `TicketSource` and `Forge` are separate so a ticket from one system (for
//! example Jira) can still end as a pull request on another (GitHub).

pub mod access;
pub mod claim;
pub mod github;
mod issue;
pub mod jira;
pub mod notice;
pub mod provider;

pub use github::{Refused, is_not_found};
pub use issue::{IssueRef, Kind};
use provider::PullRequestText;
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
    /// The login of whoever opened the issue; empty when the source does not
    /// say. The reporter is trusted with their own issue's comments.
    pub author: String,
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
    /// The branch the pull request merges into. Empty when not known.
    #[serde(default)]
    pub base_ref: String,
    /// Whether repo maintainers can push to the PR's head branch.
    #[serde(default)]
    pub maintainer_can_modify: bool,
    /// False when the pull request conflicts with its base branch; `None`
    /// while the forge has not worked it out yet.
    #[serde(default)]
    pub mergeable: Option<bool>,
    /// As in [`Pull::requested_reviewers`].
    #[serde(default)]
    pub requested_reviewers: Vec<String>,
    /// Its description, as it reads now.
    #[serde(default)]
    pub body: String,
}

/// A pull request as the intake of reviews and a reviewer read it: what
/// people wrote about it, and what it changes. [`PullRequest`] holds what
/// following one needs instead.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pull {
    pub number: u64,
    pub open: bool,
    pub draft: bool,
    pub title: String,
    pub body: String,
    /// The login that opened it.
    pub author: String,
    pub labels: Vec<String>,
    /// The branch it merges into.
    pub base_ref: String,
    pub head_sha: String,
    /// When it was opened, as an RFC 3339 time.
    pub created_at: String,
    /// The logins asked for a review that they did not give yet. Teams are
    /// left out.
    pub requested_reviewers: Vec<String>,
    /// How it was merged; none for one that was not.
    pub merged: Option<Merged>,
}

/// The merge of a pull request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Merged {
    /// When, as an RFC 3339 time.
    pub at: String,
    /// The commit it put on the base branch: the merge commit, the squashed one,
    /// or the last of the rebased ones.
    pub commit: String,
}

/// The most commits of a pull request that GitHub lists.
pub const MAX_PULL_COMMITS: usize = 250;

/// A commit of a pull request as its author wrote it. A squash or rebase merge
/// gives it another id on the base branch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PullCommit {
    pub sha: String,
    pub author_email: String,
    /// When it was written, as an RFC 3339 time.
    pub authored_at: String,
}

/// What a review says of the pull request as a whole.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Findings and remarks, without a decision.
    #[default]
    Comment,
    Approve,
    RequestChanges,
}

/// A review to submit on a pull request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewReview {
    pub body: String,
    pub verdict: Verdict,
    /// The commit it is about, which need not be the newest one.
    pub commit: String,
    /// What it says about lines of the diff, next to them.
    pub comments: Vec<LineNote>,
}

/// What a review says about lines of a changed file, as they are after the
/// change.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct LineNote {
    pub path: String,
    /// The line it is about, or the last one of several.
    pub line: u64,
    /// The first line, when it is about several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u64>,
    pub body: String,
}

/// A review on a pull request, as it was submitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Submitted {
    pub author: String,
    pub body: String,
    /// A review dismissed since reads as a comment.
    pub verdict: Verdict,
    /// Somebody dismissed it: its author decides nothing any more.
    pub dismissed: bool,
    /// The commit it is about.
    pub commit: String,
}

/// The state of a review, as GitHub gives it.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    Commented,
    /// Somebody dismissed it, or GitHub did, as it does with approvals at each
    /// push where branch protection says so. What it said before is not known.
    Dismissed,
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
    /// Where a `LineComment` was written, once later commits changed the code it
    /// is about: it has no `line` then. `None` for every other one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outdated: Option<OldLines>,
    /// GitHub's global id of the review or comment, used to react to it.
    #[serde(default)]
    pub node_id: Option<String>,
    /// The `PRRT_...` review-thread node id, set for `LineComment` items so
    /// the thread can be resolved once the feedback is addressed. `None` for
    /// every other kind.
    #[serde(default)]
    pub thread_node_id: Option<String>,
    /// The REST id of the comment that starts the thread of a `LineComment`:
    /// GitHub takes a reply only there, not on another reply. `None` for
    /// every other kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_root: Option<u64>,
    /// Whether the review thread of a `LineComment` is resolved. Always
    /// false for every other kind.
    #[serde(default)]
    pub thread_resolved: bool,
    /// The pull request it was left on, when that is not the one the ticket
    /// tracks: a takeover carries over the review its original pull request
    /// still waits on, and answers it there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_pr: Option<u64>,
    /// The CI run a `FailedCheck` belongs to, when the forge can run its
    /// failed jobs again: a GitHub Actions run of the pull request's
    /// repository. `None` for a check of another app and every other kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_run: Option<u64>,
    /// The state of the review it belongs to: for a `Review`,
    /// and for a `LineComment` that came with one. `None` for every other kind,
    /// and for feedback stored before this was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewState>,
    /// The web page of the review or comment, when the forge names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// What people and checks say about a pull request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Received {
    pub feedback: Vec<Feedback>,
    /// Every review, oldest first, also those without a text.
    pub reviews: Vec<Submitted>,
}

/// Lines of a file as they were at a commit.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct OldLines {
    /// The line, or the last one of several.
    pub line: u64,
    /// The first line, when there are several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u64>,
    pub commit: String,
}

impl Feedback {
    /// Whether it is a note in a review that approves the pull request.
    pub fn in_approval(&self) -> bool {
        self.review == Some(ReviewState::Approved)
    }

    /// Whether its review asks for no change: one that approves, and one that was
    /// dismissed, which was an approval or a withdrawn request for changes.
    pub fn asks_nothing(&self) -> bool {
        self.in_approval() || self.review == Some(ReviewState::Dismissed)
    }

    /// The file and line it is on, in Markdown; `None` when it is not about a
    /// file.
    pub fn place(&self) -> Option<String> {
        let path = self.path.as_deref()?;
        Some(match (self.line, &self.outdated) {
            (Some(line), _) => format!("`{path}:{line}`"),
            (None, Some(old)) => {
                let first = old.start_line.map_or_else(String::new, |n| format!("{n}-"));
                let commit = old.commit.get(..7).unwrap_or(&old.commit);
                format!(
                    "`{path}:{first}{}` of commit `{commit}`, which changed since",
                    old.line
                )
            }
            (None, None) => format!("`{path}`"),
        })
    }
}

/// Where a CI run stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CiStatus {
    /// Its jobs are queued or running.
    Running,
    /// Every job ended.
    Completed,
    /// It waits for something that may take days, such as a person who
    /// approves a deployment.
    Held,
}

/// A CI run: the jobs one workflow started for a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CiRun {
    pub status: CiStatus,
    /// 1 for the first try, one more each time somebody runs it again.
    pub attempt: u64,
}

/// How the build a CI run makes stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildResult {
    /// Not over, or waiting for a person.
    Open,
    Passed,
    Failed,
}

/// The newest CI run of one workflow on a branch, for the branch itself and not
/// for a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Build {
    /// The id of the workflow, which stays when somebody renames it.
    pub workflow: u64,
    /// The workflow's name, such as `Nightly`.
    pub name: String,
    /// The id of the run; a later run has a higher one.
    pub id: u64,
    pub run: CiRun,
    pub result: BuildResult,
    pub commit: String,
    pub url: String,
    /// When the run started first, as an RFC 3339 time.
    pub created_at: String,
}

/// A failed job of a CI run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedJob {
    pub name: String,
    pub url: String,
    /// What it printed, as the forge keeps it.
    pub log: String,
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
    /// What decides that choice about the pull request; missing when it could
    /// not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub awaited_pr: Option<AwaitedPr>,
}

/// The pull request a ticket asks babysit or takeover for.
#[derive(Clone, Debug, Serialize)]
pub struct AwaitedPr {
    pub number: u64,
    pub url: String,
    pub author: String,
    /// Where its branch is.
    pub head_repo: String,
    pub babysit: Babysit,
}

/// Whether the daemon can push to a pull request's branch, as babysit does.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Babysit {
    Possible,
    /// It has no access, and the pull request allows no maintainer edits.
    NoEdits,
    /// It has no access, and maintainer edits are not what is missing.
    NoAccess,
    /// The pull request is closed.
    Closed,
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
    /// Open an issue in the tracker of `repo`. `body` is Markdown.
    async fn create_issue(&self, repo: &str, title: &str, _body: &str) -> Result<OpenedIssue> {
        anyhow::bail!("the tracker of {repo} cannot open the issue {title:?}")
    }
    /// All comments on the issue, oldest first.
    async fn all_comments(&self, _repo: &str, _number: u64) -> Result<Vec<IssueComment>> {
        Ok(Vec::new())
    }
    /// The account Amaru comments as, for a tracker it signs in to by itself
    /// ([`IssueProvider::account`]); `None` when it does not sign in. The
    /// default is for the trackers that are the forge's.
    async fn signed_in_as(&self, _repo: &str) -> Result<Option<String>> {
        Ok(None)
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
}

/// An issue that was just opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedIssue {
    /// How people name it: `owner/name#42` or a Jira key.
    pub name: String,
    pub url: String,
}

/// The most characters of an issue's title: Jira takes 255, GitHub 256.
pub const MAX_ISSUE_TITLE: usize = 255;

/// A comment on an issue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueComment {
    pub id: String,
    pub author: String,
    pub body: String,
    /// When it was made, as an RFC 3339 time.
    pub created_at: String,
    /// As in [`Feedback::author_is_bot`].
    pub author_is_bot: bool,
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

/// Someone as a commit names them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub email: String,
}

/// What the authenticated user may do with a repository it can see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rights {
    /// The forge names none, as for a token that belongs to an app and not to
    /// a user: only a call tells.
    Unknown,
    /// Read it, comment, react, and open a pull request from a fork.
    Read,
    /// Also label its issues and pull requests, and request reviews.
    Triage,
    /// Also push to it.
    Write,
}

impl Rights {
    /// Whether the account can push to the repository.
    pub fn push(self) -> bool {
        self == Self::Write
    }

    /// Whether the account is known not to be allowed to label items and to
    /// request reviews.
    pub fn below_triage(self) -> bool {
        self == Self::Read
    }

    /// Whether the account is known not to be allowed to write, as running CI
    /// again needs.
    pub const fn below_write(self) -> bool {
        matches!(self, Self::Read | Self::Triage)
    }
}

#[async_trait]
pub trait Forge: Send + Sync {
    /// Whether the authenticated user can push to `repo`.
    async fn can_push(&self, repo: &str) -> Result<bool> {
        Ok(self.repo_access(repo).await?.is_some_and(Rights::push))
    }
    /// What the authenticated user may do with `repo`: `None` when it cannot
    /// see it (it does not exist, or is private to it). The default sees
    /// every repository and pushes to all.
    async fn repo_access(&self, _repo: &str) -> Result<Option<Rights>> {
        Ok(Some(Rights::Write))
    }
    /// Look a repository up; fails when the user cannot see it.
    async fn repository(&self, repo: &str) -> Result<Repository> {
        anyhow::bail!("this forge cannot look up {repo}")
    }
    /// The login the forge acts as.
    async fn login(&self) -> Result<String> {
        anyhow::bail!("this forge cannot tell which account it acts as")
    }
    /// The file `path` on the default branch of `repo`, when it has at most
    /// `max` bytes; `None` when there is none, or the user cannot see it.
    async fn file(&self, repo: &str, path: &str, _max: u64) -> Result<Option<Vec<u8>>> {
        anyhow::bail!("this forge cannot read {path} of {repo}")
    }
    /// How commits name the account `login`; `None` when there is none.
    async fn identity(&self, login: &str) -> Result<Option<Identity>> {
        anyhow::bail!("this forge cannot look up the account {login}")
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
    async fn feedback(&self, repo: &str, pr: &PullRequest) -> Result<Received>;
    /// Look up a CI run of `repo`, named by [`Feedback::ci_run`].
    async fn ci_run(&self, repo: &str, run: u64) -> Result<CiRun> {
        anyhow::bail!("this forge cannot look up CI run {run} of {repo}")
    }
    /// Run the failed jobs of a completed CI run again.
    async fn rerun_failed_jobs(&self, repo: &str, run: u64) -> Result<()> {
        anyhow::bail!("this forge cannot repeat CI run {run} of {repo}")
    }
    /// The newest run of each workflow that builds `branch` of `repo`, passing
    /// over those that were cancelled or skipped.
    async fn builds(&self, repo: &str, branch: &str) -> Result<Vec<Build>> {
        anyhow::bail!("this forge cannot list the CI runs of {repo} on {branch}")
    }
    /// One CI run of a branch, by its id. `None` when it says nothing about the
    /// branch, as one that was cancelled.
    async fn build(&self, repo: &str, run: u64) -> Result<Option<Build>> {
        anyhow::bail!("this forge cannot read CI run {run} of {repo}")
    }
    /// The first `limit` failed jobs of the latest attempt of a CI run, with
    /// their logs. One request more for each.
    async fn failed_jobs(&self, repo: &str, run: u64, _limit: usize) -> Result<Vec<FailedJob>> {
        anyhow::bail!("this forge cannot read the jobs of CI run {run} of {repo}")
    }
    /// Open an issue in `repo` and give back its number. When this account has
    /// an open one with `mark` in its body it is that one: an earlier call may
    /// have come through without its answer. `body` has the mark too.
    async fn open_issue(
        &self,
        repo: &str,
        (title, _body): (&str, &str),
        _mark: &str,
    ) -> Result<u64> {
        anyhow::bail!("this forge cannot open the issue '{title}' in {repo}")
    }
    /// Close an issue of `repo` as completed.
    async fn close_issue(&self, repo: &str, number: u64) -> Result<()> {
        anyhow::bail!("this forge cannot close {repo}#{number}")
    }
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
    /// Replace the description of a pull request.
    async fn edit_pr_body(&self, repo: &str, pr: u64, _body: &str) -> Result<()> {
        anyhow::bail!("this forge cannot change the description of {repo}#{pr}")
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
    /// Claim an issue in `repo` for the installation that `claim` names: a
    /// ref whose commit has no parent and the tree of `base`'s head. GitHub
    /// creates a ref only when it is not there, so one installation wins.
    async fn create_claim(
        &self,
        repo: &str,
        base: &str,
        claim: &claim::Claim,
    ) -> Result<claim::Claimed> {
        let _ = (base, claim);
        anyhow::bail!("this forge cannot claim issues in {repo}")
    }
    /// The names of the claims in `repo`, such as `github-12`.
    async fn claims(&self, repo: &str) -> Result<Vec<String>> {
        anyhow::bail!("this forge cannot list the claims of {repo}")
    }
    /// The claim `name` in `repo`, read from its commit; `None` when there is
    /// none. A ref whose commit says nothing of a claim reads as one that no
    /// installation holds (an empty `installation`).
    async fn claim(&self, repo: &str, name: &str) -> Result<Option<claim::Claim>> {
        anyhow::bail!("this forge cannot read the claim {name} of {repo}")
    }
    /// Release the claim `name` in `repo`: true when it was deleted, false
    /// when it was gone already.
    async fn release_claim(&self, repo: &str, name: &str) -> Result<bool> {
        anyhow::bail!("this forge cannot release the claim {name} of {repo}")
    }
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
    /// The open pull requests of `repo`, drafts included.
    async fn open_pulls(&self, repo: &str) -> Result<Vec<Pull>> {
        anyhow::bail!("this forge cannot list the pull requests of {repo}")
    }
    /// The pull requests of `repo` that are over, merged or not, the last changed
    /// ones first. One request, so only so many of them.
    async fn closed_pulls(&self, repo: &str) -> Result<Vec<Pull>> {
        anyhow::bail!("this forge cannot list the closed pull requests of {repo}")
    }
    /// The commits of a pull request, at most [`MAX_PULL_COMMITS`].
    async fn pull_commits(&self, repo: &str, number: u64) -> Result<Vec<PullCommit>> {
        anyhow::bail!("this forge cannot list the commits of {repo}#{number}")
    }
    /// What people wrote about a pull request, and what it changes.
    async fn pull(&self, repo: &str, number: u64) -> Result<Pull> {
        anyhow::bail!("this forge cannot read {repo}#{number}")
    }
    /// Submit a review on a pull request. A forge refuses a verdict other than
    /// a comment from the account that opened it.
    /// It also refuses the whole review when one of its comments is on a line
    /// that the diff does not show.
    async fn submit_review(&self, repo: &str, pr: u64, _review: &NewReview) -> Result<()> {
        anyhow::bail!("this forge cannot review {repo}#{pr}")
    }
    /// Every review on a pull request, oldest first.
    async fn submitted_reviews(&self, repo: &str, pr: u64) -> Result<Vec<Submitted>> {
        anyhow::bail!("this forge cannot list the reviews of {repo}#{pr}")
    }
    /// When someone last asked `login` to review a pull request, as an RFC
    /// 3339 time. `None` when nobody did.
    async fn review_requested_at(
        &self,
        repo: &str,
        pr: u64,
        _login: &str,
    ) -> Result<Option<String>> {
        anyhow::bail!("this forge cannot list the review requests of {repo}#{pr}")
    }
    /// Close a pull request without merging it. It only closes: a caller
    /// that leaves a note posts it with [`Forge::comment_on_pr`] first and
    /// records that it did, so that a retry after a failed close does not
    /// post it twice. Closing a closed pull request changes nothing; a merged
    /// one cannot be closed (GitHub answers 422).
    async fn close_pr(&self, repo: &str, number: u64) -> Result<()> {
        anyhow::bail!("cannot close {repo}#{number}: not supported by this forge")
    }
    /// Bring `branch` of the fork `fork` up to the same branch of the
    /// repository it was forked from, so that a pull request from the fork
    /// does not show upstream's newer commits as its own. A branch that is
    /// already upstream's is left as it is. Fails with [`ForkDiverged`]
    /// whenever the fork's branch has commits upstream lacks, on every call
    /// until a person resets it: the branch is checked before anything is
    /// merged, so the answer does not depend on what an earlier call did.
    async fn sync_fork(&self, fork: &str, branch: &str) -> Result<()> {
        anyhow::bail!("cannot sync {branch} of {fork}: not supported by this forge")
    }
    /// Whether `repo` has its issues turned on.
    async fn issues_enabled(&self, repo: &str) -> Result<bool> {
        anyhow::bail!("cannot tell whether {repo} has issues: not supported by this forge")
    }
}

/// A fork sync could not make the fork's `branch` the same as upstream's,
/// because the branch has commits upstream lacks: its own, or a merge commit
/// from an earlier sync. Retrying does not help: a person must reset the
/// branch, so the lifecycle stops the ticket on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkDiverged {
    pub fork: String,
    pub branch: String,
}

impl ForkDiverged {
    pub fn error(fork: &str, branch: &str) -> anyhow::Error {
        Self {
            fork: fork.to_owned(),
            branch: branch.to_owned(),
        }
        .into()
    }
}

impl std::fmt::Display for ForkDiverged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { fork, branch } = self;
        write!(
            f,
            "cannot bring {branch} of the fork {fork} up to upstream: it has commits upstream does not have; reset it to upstream's {branch} by hand"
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
    async fn create_issue(&self, repo: &str, title: &str, body: &str) -> Result<OpenedIssue> {
        let (source, repo) = self.of(repo);
        source.create_issue(repo, title, body).await
    }
    async fn all_comments(&self, repo: &str, number: u64) -> Result<Vec<IssueComment>> {
        let (source, repo) = self.of(repo);
        source.all_comments(repo, number).await
    }
    async fn signed_in_as(&self, repo: &str) -> Result<Option<String>> {
        let (source, repo) = self.of(repo);
        source.signed_in_as(repo).await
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
}

/// What a new pull request contains.
#[derive(Clone, Debug)]
pub struct NewPullRequest {
    pub branch: String,
    pub base: String,
    pub title: String,
    pub body: String,
}

/// The issues and pull requests an issue's body says it depends on: "Depends
/// on" or "Blocked by" (also bold, and with a colon), then one reference or
/// more, as in `**Depends on:** #12, #13 and #14`, or a bulleted list of them. A
/// reference is `#12`, `owner/name#12`, a URL on `web`, or a Markdown link to
/// one. Only those to `repo`, the body's own repository, count.
pub fn body_dependencies(body: &str, repo: &str, web: &str) -> Vec<u64> {
    let lower = body.to_lowercase();
    let own = References::new(repo, web, &["issues", "pull"]);
    let mut found = Vec::new();
    for marker in ["depends on", "blocked by"] {
        for after in rests_after(&lower, marker) {
            for n in own.list(after) {
                if !found.contains(&n) {
                    found.push(n);
                }
            }
        }
    }
    found
}

/// Find issue numbers closed by a PR body: a closing keyword, also with a colon,
/// then `#12`, `owner/name#12` or the URL of an issue. As on GitHub, a keyword is
/// for one issue, and the URL of a pull request closes nothing.
/// Shares the keyword list and word-boundary rule with [`pr_addresses`], so the
/// two agree on what a closing keyword is (`hot-fix #5` is not one).
pub fn body_closes(body: &str, repo: &str, web: &str) -> Vec<u64> {
    let lower = body.to_lowercase();
    let own = References::new(repo, web, &["issues"]);
    let mut found = Vec::new();
    for after in after_closing_keywords(&lower) {
        if let Some((n, _)) = own.first(after)
            && !found.contains(&n)
        {
            found.push(n);
        }
    }
    found
}

/// How a lowercase text may refer to a number of one repository.
struct References {
    /// What comes before the number, such as `#`.
    before: Vec<String>,
}

impl References {
    /// `paths` are the parts of a URL that count: `issues`, `pull`.
    fn new(repo: &str, web: &str, paths: &[&str]) -> Self {
        let (repo, web) = (repo.to_lowercase(), web.to_lowercase());
        let mut before = vec!["#".to_owned(), format!("{repo}#")];
        before.extend(paths.iter().map(|path| format!("{web}/{repo}/{path}/")));
        Self { before }
    }

    /// The number `text` starts with a reference to, and the text after it.
    fn first<'a>(&self, text: &'a str) -> Option<(u64, &'a str)> {
        let rest = self.before.iter().find_map(|b| text.strip_prefix(b))?;
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        let (number, rest) = rest.split_at(end);
        // The rest of a URL, such as `/files` or `#issuecomment-9`.
        let tail = if rest.starts_with(['/', '#', '?']) {
            rest.find(|c: char| c.is_whitespace() || ",)>*".contains(c))
                .unwrap_or(rest.len())
        } else {
            0
        };
        Some((number.parse().ok()?, &rest[tail..]))
    }

    /// The first item of a list: a reference, or a Markdown link, which counts by
    /// its address and not by its text (`[#5](…)` may be another repository's).
    fn item<'a>(&self, text: &'a str) -> Option<(u64, &'a str)> {
        let text = text.trim_start_matches(['*', '_', '<']);
        let Some(link) = text.strip_prefix('[') else {
            let (n, rest) = self.first(text)?;
            return Some((n, rest.strip_prefix('>').unwrap_or(rest)));
        };
        let (address, rest) = link.split_once("](")?.1.split_once(')')?;
        Some((self.first(address)?.0, rest))
    }

    /// The numbers after a marker: on its line or, when that says nothing more,
    /// below it. A bulleted list goes on over blank lines and over what is
    /// indented below an item, and ends with its level: in a nested list, the
    /// next item of the outer one is not in it.
    fn list(&self, text: &str) -> Vec<u64> {
        let (line, below) = text.split_once('\n').unwrap_or((text, ""));
        let line = line.trim_start_matches(['*', '_', ':', ' ', '\t']);
        if !line.trim().is_empty() {
            return self.line(line);
        }
        let mut lines = below.lines().filter(|l| !l.trim().is_empty()).peekable();
        let Some(first) = lines.peek().copied() else {
            return Vec::new();
        };
        if bullet(first).is_none() {
            return self.line(first.trim_start());
        }
        let level = indent(first);
        lines
            .take_while(|l| indent(l) > level || (indent(l) == level && bullet(l).is_some()))
            .filter(|l| indent(l) == level)
            .filter_map(bullet)
            .flat_map(|line| self.line(line))
            .collect()
    }

    /// The numbers of the references `text` starts with, on one line. One that
    /// starts a new sentence part, as in "#1, #2 builds on this", is not in it.
    fn line(&self, text: &str) -> Vec<u64> {
        let line = text.lines().next().unwrap_or_default().trim_end();
        let mut found = Vec::new();
        let mut next = Some(line);
        while let Some((n, after)) = next.and_then(|text| self.item(text)) {
            let after = after.trim_start_matches([' ', '*', '_']);
            next = next_in_list(after);
            let ends = after.is_empty() || after.starts_with(['.', ';', ',', '(', ')']);
            if !found.is_empty() && !ends && next.is_none() {
                break;
            }
            found.push(n);
        }
        found
    }
}

/// How far a line is indented.
fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The text of a bulleted line, without a task's checkbox.
fn bullet(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let text = ["- ", "* ", "+ "]
        .iter()
        .find_map(|mark| line.strip_prefix(mark))?;
    let task = text
        .strip_prefix("[ ] ")
        .or_else(|| text.strip_prefix("[x] "));
    Some(task.unwrap_or(text).trim_start())
}

/// The text after the `,`, `and` or `&` that goes on with a list, if it does.
/// `text` starts after a reference, which a note in parentheses may follow.
fn next_in_list(text: &str) -> Option<&str> {
    let text = match text.strip_prefix('(').and_then(|t| t.split_once(')')) {
        Some((_, rest)) => rest.trim_start(),
        None => text,
    };
    let after_comma = text.strip_prefix(',').map(str::trim_start);
    let rest = after_comma.unwrap_or(text);
    rest.strip_prefix("and ")
        .or_else(|| rest.strip_prefix("& "))
        .map(str::trim_start)
        .or(after_comma)
}

/// `Closes: #12` closes as `Closes #12` does.
fn past_colon(after: &str) -> &str {
    after.strip_prefix(':').map_or(after, str::trim_start)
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
/// the text right after it. The keyword must start on a word boundary, so it is
/// not matched inside `hotfix` or `hot-fix`.
fn rests_after<'a>(body: &'a str, keyword: &str) -> impl Iterator<Item = &'a str> {
    let len = keyword.len();
    body.match_indices(keyword)
        .filter(move |(at, _)| *at == 0 || !is_word_byte(body.as_bytes()[at - 1]))
        .map(move |(at, _)| &body[at + len..])
}

/// As [`rests_after`], past the whitespace and the colon that may follow the
/// keyword.
fn spans_after<'a>(body: &'a str, keyword: &str) -> impl Iterator<Item = &'a str> {
    rests_after(body, keyword).map(|after| past_colon(after.trim_start()))
}

/// For each closing keyword standing on its own in `body` (already lowercase),
/// the text right after it, trimmed and past a colon.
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
    issue.link().named_in(&PullRequestText {
        title: &title.to_lowercase(),
        body: &body.to_lowercase(),
        repo: &repo.to_lowercase(),
        web: &web.to_lowercase(),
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
    fn external_prs_match_whatever_the_case_of_the_source_repository() {
        let repo = "Org/Lib".into();
        let issue = IssueRef::External { repo, number: 5 };
        let body = "Tests for org/lib#5";
        assert!(on_dotcom("", body, "org/lib-tests", &issue));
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
        assert_eq!(dependencies(body), [12, 7]);
        assert!(dependencies("see #3").is_empty());
    }

    const WEB: &str = "https://github.com";

    fn dependencies(body: &str) -> Vec<u64> {
        body_dependencies(body, "Me/App", WEB)
    }

    #[test]
    fn finds_dependencies_written_as_urls() {
        let on = |reference: &str| dependencies(&format!("Blocked by {reference}."));
        assert_eq!(on("https://github.com/me/app/issues/134"), [134]);
        assert_eq!(on("https://github.com/Me/App/pull/42"), [42]);
        assert_eq!(on("https://github.com/me/app/pull/42/files"), [42]);
        assert_eq!(
            on("<https://github.com/me/app/issues/5#issuecomment-9>"),
            [5]
        );
        assert_eq!(on("me/app#8"), [8]);
        for other in [
            "https://github.com/me/other/issues/134",
            "https://github.example.com/me/app/issues/134",
            "https://github.com/me/app/issues/new",
            "me/other#8",
            "you/me/app#8",
        ] {
            assert!(on(other).is_empty(), "{other}");
        }
    }

    #[test]
    fn finds_every_dependency_of_a_list() {
        assert_eq!(
            dependencies("**Depends on:** #12, #13 and #14."),
            [12, 13, 14]
        );
        assert_eq!(dependencies("**Depends on**: #12, and #13"), [12, 13]);
        assert_eq!(dependencies("Depends on: me/app#1 & #2 (see #3)"), [1, 2]);
        let links = "Depends on [#1](https://github.com/me/app/issues/1), \
                     [the parser](https://github.com/me/app/pull/2)";
        assert_eq!(dependencies(links), [1, 2]);
        let other = "Depends on [#5](https://github.com/other/lib/issues/5)";
        assert!(dependencies(other).is_empty());
        let urls = "Depends on https://github.com/me/app/pull/1/files, #2";
        assert_eq!(dependencies(urls), [1, 2]);
        assert_eq!(dependencies("Depends on #12 (parser) and #13"), [12, 13]);
        assert_eq!(dependencies("Depends on #1, #2 builds on this"), [1]);
        assert_eq!(dependencies("Depends on #1 and #2 will follow"), [1]);
        assert_eq!(dependencies("Depends on #1 before the release"), [1]);
        assert_eq!(dependencies("Depends on #1. #2 is unrelated"), [1]);
        assert_eq!(dependencies("Depends on #1 and closes #2"), [1]);
        assert_eq!(dependencies("Depends on #1,"), [1]);
        // GitHub's web form sends Windows line endings.
        assert_eq!(dependencies("Depends on #1, #2\r\nMore\r\n"), [1, 2]);
        assert!(dependencies("**Depends on:** M4-02.").is_empty());
    }

    #[test]
    fn finds_dependencies_below_their_heading() {
        assert_eq!(dependencies("**Depends on:**\n#12"), [12]);
        let bullets =
            "## Depends on\n\n- #12\n- [ ] #13 the parser\n- [x] #14\n\n- #15\n\nThen #16";
        assert_eq!(dependencies(bullets), [12, 13, 14, 15]);
        let wrapped = "Depends on:\n- #12\n  needs the parser, unlike #7\n- #13";
        assert_eq!(dependencies(wrapped), [12, 13]);
        assert_eq!(dependencies("Blocked by:\r\n- #12\r\n- #13\r\n"), [12, 13]);
        assert_eq!(dependencies("**Depends on:**\n\n* #12\n* #13"), [12, 13]);
        assert_eq!(dependencies("### Depends on\n* #12\n* #13"), [12, 13]);
        let nested = "- **Depends on:**\n  - #12\n- **Blocks:**\n  - #14";
        assert_eq!(dependencies(nested), [12]);
        let note = "Depends on:\n- #12\n  - #7 was split out of it\n- #13";
        assert_eq!(dependencies(note), [12, 13]);
        assert!(dependencies("- Depends on:\n- Blocks:\n  - #14").is_empty());
        // Only a marker with nothing after it starts a list.
        let italic = "*Depends on* #12\n- #13 is a follow-up";
        assert_eq!(dependencies(italic), [12]);
        // Text that is not a list of references is left alone.
        assert_eq!(dependencies("Depends on:\n- #1\nSee also:\n- #2"), [1]);
    }

    #[test]
    fn finds_dependencies_on_another_github() {
        let ghes = "https://github.example.com";
        let body = "Depends on https://github.example.com/me/app/issues/3";
        assert_eq!(body_dependencies(body, "me/app", ghes), [3]);
        assert!(dependencies(body).is_empty());
    }

    fn closes(body: &str) -> Vec<u64> {
        body_closes(body, "me/app", WEB)
    }

    #[test]
    fn finds_closed_issues_in_the_body() {
        assert_eq!(closes("Fixes #12 and closes #7"), [12, 7]);
        assert_eq!(closes("Resolves #5"), [5]);
        assert_eq!(closes("fix #3"), [3]);
        assert!(closes("see #3").is_empty());
        assert!(closes("depends on #3").is_empty());
        assert!(
            closes("prefix #3").is_empty(),
            "must not match inside words"
        );
        assert!(closes("hotfix #3").is_empty());
        assert_eq!(
            closes("Closes: https://github.com/me/app/issues/134"),
            [134]
        );
        assert_eq!(closes("Fixes me/app#4, #5"), [4], "one issue a keyword");
        assert!(closes("Closes https://github.com/me/app/pull/42").is_empty());
        assert!(closes("Closes me/other#4").is_empty());
        let addresses = |body: &str, issue| pr_addresses("", body, "me/app", &issue, WEB);
        assert!(addresses("Closes: #5", IssueRef::GitHub(5)));
        assert!(addresses("Closes: APP-1", IssueRef::Jira("APP-1".into())));
        for body in ["Closes: org/lib#5", "Tests for: org/lib#5"] {
            let issue = IssueRef::External {
                repo: "org/lib".into(),
                number: 5,
            };
            assert!(addresses(body, issue), "{body}");
        }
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
