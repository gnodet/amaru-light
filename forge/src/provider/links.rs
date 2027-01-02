//! How a pull request names the issue it addresses, for each tracker.
//!
//! It is asked of the [`IssueRef`] and not of the project's
//! [`super::IssueProvider`]: a ticket keeps its issue when its project moves to
//! another tracker.

use crate::{IssueRef, after_closing_keywords, ends_number, spans_after, word_at_start};

/// What one pull request says, all in lower case.
pub(crate) struct PullRequestText<'a> {
    pub title: &'a str,
    pub body: &'a str,
    /// The repository it is opened on.
    pub repo: &'a str,
    /// The GitHub instance's address, which issue URLs start with.
    pub web: &'a str,
}

/// How pull requests name one issue.
pub(crate) trait IssueLink {
    /// Whether `pr` says that it addresses the issue.
    fn named_in(&self, pr: &PullRequestText<'_>) -> bool;

    /// What GitHub's search looks for, and where, to find the pull requests
    /// that may address the issue.
    fn search_terms(&self) -> String;
}

impl IssueRef {
    /// How pull requests name this issue.
    pub(crate) fn link(&self) -> Box<dyn IssueLink + '_> {
        match self {
            Self::GitHub(number) => Box::new(OwnLink(*number)),
            Self::External { repo, number } => Box::new(ExternalLink {
                from: repo,
                number: *number,
            }),
            Self::Fork { repo, number } => Box::new(ForkLink {
                fork: repo,
                number: *number,
            }),
            Self::Jira(key) => Box::new(JiraLink(key)),
        }
    }
}

/// A GitHub issue of the pull request's own repository: a closing keyword
/// followed by `#N`, `{repo}#N`, or the issue's URL. The same repository only,
/// so `other/repo#N` (another repository's issue) is not accepted.
struct OwnLink(u64);

impl IssueLink for OwnLink {
    fn named_in(&self, pr: &PullRequestText<'_>) -> bool {
        let (n, repo, web) = (self.0, pr.repo, pr.web);
        let refs = [
            format!("{repo}#{n}"),
            format!("{web}/{repo}/issues/{n}"),
            format!("#{n}"),
        ];
        after_closing_keywords(pr.body)
            .iter()
            .any(|after| refs.iter().any(|r| ends_number(after, r)))
    }

    fn search_terms(&self) -> String {
        format!("{} in:body", self.0)
    }
}

/// An issue of the project's fork, named as [`OwnLink`] names one by a pull
/// request inside the fork: always against the fork, whatever repository the
/// pull request was looked up on.
struct ForkLink<'a> {
    fork: &'a str,
    number: u64,
}

impl IssueLink for ForkLink<'_> {
    fn named_in(&self, pr: &PullRequestText<'_>) -> bool {
        let fork = self.fork.to_lowercase();
        let inside = PullRequestText { repo: &fork, ..*pr };
        OwnLink(self.number).named_in(&inside)
    }

    fn search_terms(&self) -> String {
        OwnLink(self.number).search_terms()
    }
}

/// A `tickets_from` issue or pull request of the source repository `from`: a
/// closing keyword or `Tests for`, followed by `{from}#N` or its URL.
struct ExternalLink<'a> {
    from: &'a str,
    number: u64,
}

impl IssueLink for ExternalLink<'_> {
    fn named_in(&self, pr: &PullRequestText<'_>) -> bool {
        let (from, n, web) = (self.from.to_lowercase(), self.number, pr.web);
        let refs = [
            format!("{from}#{n}"),
            format!("{web}/{from}/issues/{n}"),
            format!("{web}/{from}/pull/{n}"),
        ];
        let matches = |after: &str| refs.iter().any(|r| ends_number(after, r));
        after_closing_keywords(pr.body).iter().any(|a| matches(a))
            || spans_after(pr.body, "tests for").any(matches)
    }

    fn search_terms(&self) -> String {
        format!("{} in:body", self.number)
    }
}

/// A Jira issue: the title starts with the key (`APP-1:`, `APP-1 `, `[APP-1]`),
/// or a closing keyword is followed by the key, its Markdown link `[KEY](`, or a
/// browse URL ending in `/browse/KEY`.
struct JiraLink<'a>(&'a str);

impl IssueLink for JiraLink<'_> {
    fn named_in(&self, pr: &PullRequestText<'_>) -> bool {
        let key = self.0.to_lowercase();
        let bare = pr.title.trim_start();
        let bare = bare.strip_prefix('[').unwrap_or(bare);
        if word_at_start(bare, &key) {
            return true;
        }
        let md = format!("[{key}](");
        let browse = format!("/browse/{key}");
        after_closing_keywords(pr.body).iter().any(|after| {
            word_at_start(after, &key)
                || after.starts_with(&md)
                || after.split_once(&browse).is_some_and(|(_, rest)| {
                    !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-')
                })
        })
    }

    fn search_terms(&self) -> String {
        format!("{} in:title,body", self.0)
    }
}
