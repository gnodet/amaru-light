//! Which issue a ticket works on, and the tracker that knows it.

use serde::{Deserialize, Serialize};

/// What a ticket's `number` names, fixed when the ticket is claimed. The
/// store keeps it in its own column too: an unfinished ticket is unique per
/// repository, kind and number. Both hold it as [`Kind::name`].
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(try_from = "String", into = "String")]
pub enum Kind {
    /// An issue of the project's own repository.
    #[default]
    GitHub,
    /// A Jira issue; the ticket's `key` holds its key.
    Jira,
    /// An issue or pull request of another repository, the project's
    /// `tickets_from`, that the project tests or implements.
    External(String),
    /// An issue of the project's fork, `owner/name` (`intake.fork_issues`):
    /// worked on the fork first, and promoted upstream with an upstream
    /// issue of its own.
    Fork(String),
    /// A pull request of the project's repository, adopted.
    PullRequest,
    /// A merged pull request of the project's repository, to put on this branch
    /// too. The branch is part of the kind, so that each has a ticket of its own.
    Backport(String),
    /// A failed CI run of the project's base branch, by the id of the run.
    Build,
    /// A discussion: a conversation driven by the Discuss workflow. Its
    /// `number` comes from its own `kind = 'discussion'` namespace and names
    /// no tracker item, so it never stands for an issue or pull request, and
    /// the kind keeps it apart from the issue that shares its number.
    Discussion,
}

impl Kind {
    /// How the store names it: `github`, `jira`, `pull_request`, `build`, `discussion`,
    /// `backport:<branch>`, whose case counts as it does in Git, or
    /// `external:owner/name` and `fork:owner/name` in lower case, so that the
    /// issues of another repository are other items: fork `#12` and upstream
    /// `#12` are two tickets.
    pub fn name(&self) -> String {
        match self {
            Self::GitHub => "github".into(),
            Self::Jira => "jira".into(),
            Self::External(repo) => format!("external:{}", repo.to_lowercase()),
            Self::Fork(repo) => format!("fork:{}", repo.to_lowercase()),
            Self::PullRequest => "pull_request".into(),
            Self::Backport(branch) => format!("backport:{branch}"),
            Self::Build => "build".into(),
            Self::Discussion => "discussion".into(),
        }
    }

    /// Whether the item stays open after the ticket's pull request merges,
    /// so that only a finished ticket tells it was done: the pull request
    /// closes only a GitHub issue of its own repository, and a fork issue's
    /// upstream pull request fixes the upstream issue, not the fork's. The pull
    /// request that is backported stays merged.
    pub const fn stays_open(&self) -> bool {
        matches!(
            self,
            Self::Jira | Self::External(_) | Self::Fork(_) | Self::Backport(_)
        )
    }
}

impl From<Kind> for String {
    fn from(kind: Kind) -> Self {
        kind.name()
    }
}

impl TryFrom<String> for Kind {
    type Error = String;

    fn try_from(name: String) -> Result<Self, String> {
        match name.as_str() {
            "github" => Ok(Self::GitHub),
            "jira" => Ok(Self::Jira),
            "pull_request" => Ok(Self::PullRequest),
            "build" => Ok(Self::Build),
            "discussion" => Ok(Self::Discussion),
            _ => match name.split_once(':') {
                Some(("external", repo)) if !repo.is_empty() => Ok(Self::External(repo.to_owned())),
                Some(("fork", repo)) if !repo.is_empty() => Ok(Self::Fork(repo.to_owned())),
                Some(("backport", branch)) if !branch.is_empty() => {
                    Ok(Self::Backport(branch.to_owned()))
                }
                _ => Err(format!("unknown ticket kind {name:?}")),
            },
        }
    }
}

/// An issue, wherever it lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueRef {
    /// An issue of the ticket's repository.
    GitHub(u64),
    /// A Jira issue, by key.
    Jira(String),
    /// An issue or pull request of another GitHub repository.
    External { repo: String, number: u64 },
    /// An issue of the project's fork.
    Fork { repo: String, number: u64 },
}

impl IssueRef {
    /// The repository whose pull requests address the issue: the fork's own
    /// for a fork issue, else `repo`, the project's.
    pub fn pr_repo<'a>(&'a self, repo: &'a str) -> &'a str {
        match self {
            Self::Fork { repo, .. } => repo,
            _ => repo,
        }
    }
}
