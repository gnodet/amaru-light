//! Where tickets come from and where pull requests go.
//!
//! `TicketSource` and `Forge` are separate so a ticket from one system (for
//! example Jira) can still end as a pull request on another (GitHub).

pub mod github;
pub mod jira;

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
    /// Who opened the issue: `user.login` on GitHub, `reporter.name` on Jira.
    #[serde(default)]
    pub author: String,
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
    pub head_sha: String,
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
    pub body: String,
    pub path: Option<String>,
    pub line: Option<u64>,
    /// GitHub's global id of the review or comment, used to react to it.
    #[serde(default)]
    pub node_id: Option<String>,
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
    /// Issue numbers this PR closes (`Fixes #N`, `Closes #N`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub closes: Vec<u64>,
    /// Open PR numbers that reference this issue with a closing keyword.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub existing_prs: Vec<u64>,
    /// Whether the daemon can adopt at least one of `existing_prs`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub can_adopt: bool,
    /// True when the PR author is not the account the daemon pushes as.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub external: bool,
    /// Whether repo maintainers can push to the PR's head branch.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub maintainer_can_modify: bool,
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
    /// Comments on the issue made after `since`, an RFC 3339 time, oldest
    /// first. A tracker that cannot tell who wrote a comment returns none.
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

#[async_trait]
pub trait Forge: Send + Sync {
    /// Whether the authenticated user can push to `repo`.
    async fn can_push(&self, _repo: &str) -> bool {
        true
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
    /// Put an emoji on a review or comment. Reacting twice with the same
    /// emoji leaves one reaction.
    async fn react(&self, to: &Feedback, reaction: Reaction) -> Result<()>;
    /// Open pull requests whose body references `issue_number` with a
    /// closing keyword (`Fixes #N`, `Closes #N`, …).
    async fn prs_for_issue(&self, repo: &str, issue_number: u64) -> Result<Vec<PullRequest>> {
        let _ = (repo, issue_number);
        Ok(Vec::new())
    }

    /// All open pull requests for the repository. Returns `None` when the
    /// response has not changed since the last call (ETag 304).
    async fn open_prs(&self, _repo: &str) -> Result<Option<Vec<OpenPr>>> {
        Ok(Some(Vec::new()))
    }

    /// CI check runs for a commit, used to build the PR's ci_status.
    async fn check_runs(&self, _repo: &str, _sha: &str) -> Result<Vec<CheckRun>> {
        Ok(Vec::new())
    }

    /// Reviews on a pull request, used to count approvals and determine
    /// the review state.
    async fn pr_reviews(&self, _repo: &str, _number: u64) -> Result<Vec<PrReview>> {
        Ok(Vec::new())
    }

    /// Submit a formal review on a pull request.
    async fn submit_review(
        &self,
        _repo: &str,
        _number: u64,
        _review: &ReviewSubmission,
    ) -> Result<()> {
        Ok(())
    }
}

/// A pull request from the list endpoint, before per-PR details.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct OpenPr {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub labels: Vec<String>,
    pub draft: bool,
    pub head_sha: String,
    pub base_branch: String,
    pub mergeable: Option<bool>,
    pub additions: u64,
    pub deletions: u64,
    pub created_at: String,
}

/// One check run from the commit status.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckRun {
    pub name: String,
    pub conclusion: Option<String>,
}

/// One review on a pull request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrReview {
    pub state: String,
    pub author: String,
}

/// A formal review to submit on a pull request.
#[derive(Clone, Debug, Serialize)]
pub struct ReviewSubmission {
    /// `APPROVE`, `COMMENT`, or `REQUEST_CHANGES`.
    pub event: String,
    pub body: String,
    pub comments: Vec<ReviewComment>,
}

/// An inline comment on a specific file and line in the diff.
#[derive(Clone, Debug, Serialize)]
pub struct ReviewComment {
    pub path: String,
    pub line: u64,
    pub body: String,
}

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
pub fn body_closes(body: &str) -> Vec<u64> {
    let lower = body.to_lowercase();
    let mut found = Vec::new();
    for keyword in [
        "fixes", "fixed", "fix", "closes", "closed", "close", "resolves", "resolved", "resolve",
    ] {
        for (at, _) in lower.match_indices(keyword) {
            if at > 0 && lower.as_bytes()[at - 1].is_ascii_alphanumeric() {
                continue;
            }
            let after = lower[at + keyword.len()..].trim_start();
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

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn review_submission_serializes_to_json() {
        let review = ReviewSubmission {
            event: "APPROVE".into(),
            body: "Looks good".into(),
            comments: vec![ReviewComment {
                path: "src/main.rs".into(),
                line: 42,
                body: "Nit: rename this".into(),
            }],
        };
        let json = serde_json::to_value(&review).unwrap();
        assert_eq!(json["event"], "APPROVE");
        assert_eq!(json["comments"][0]["path"], "src/main.rs");
        assert_eq!(json["comments"][0]["line"], 42);
    }
}
