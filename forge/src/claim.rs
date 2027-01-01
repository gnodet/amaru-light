//! Claims: how installations that share a repository tell each other which
//! issue each one works on (`intake.shared_claims`).
//!
//! A claim is the ref `refs/amaru/claims/<name>` in the project's repository.
//! It points at a commit with no parent, on the tree of the base branch, whose
//! message says which installation holds it and since when. GitHub refuses to
//! create a ref that exists, so of two installations that claim one issue at
//! once, one wins and the other learns who holds it.

use crate::IssueRef;

/// Where the claims are, under `refs/`.
pub const PREFIX: &str = "refs/amaru/claims/";

/// The first line of a claim's commit message.
const SUBJECT: &str = "amaru claim";

/// One claim: the issue it is for, and who holds it since when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    /// The last part of the ref, such as `github-12` (see [`name`]).
    pub name: String,
    /// The id of the installation that holds it, which only that
    /// installation has.
    pub installation: String,
    /// What people call the installation, `<bot_login>@<host>`.
    pub holder: String,
    /// When it was claimed, as an RFC 3339 time.
    pub since: String,
}

impl Claim {
    /// The commit message that carries the claim.
    pub fn message(&self) -> String {
        format!(
            "{SUBJECT} {}\n\ninstallation: {}\nholder: {}\nsince: {}\n",
            self.name, self.installation, self.holder, self.since
        )
    }

    /// The claim `name` from its commit message; `None` when the message is
    /// not one that [`message`](Self::message) writes, as when a person made
    /// the ref by hand.
    pub fn parse(name: &str, message: &str) -> Option<Self> {
        let mut lines = message.lines();
        lines.next()?.strip_prefix(SUBJECT)?;
        let field = |key: &str| {
            message.lines().find_map(|line| {
                let value = line.strip_prefix(key)?.strip_prefix(':')?;
                Some(value.trim().to_owned())
            })
        };
        Some(Self {
            name: name.to_owned(),
            installation: field("installation").filter(|id| !id.is_empty())?,
            holder: field("holder").unwrap_or_default(),
            since: field("since").unwrap_or_default(),
        })
    }
}

/// What came of claiming an issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claimed {
    /// The claim is made: it is ours.
    Made,
    /// The ref exists already: whoever made it holds the issue (which may be
    /// this installation, before it restarted).
    Taken,
    /// The account may not create refs in the repository.
    NoAccess,
}

/// The name of the claim on `issue`. Each kind has its own prefix, so a Jira
/// issue and a GitHub issue with the same number do not share a claim.
pub fn name(issue: &IssueRef) -> String {
    match issue {
        IssueRef::GitHub(number) => format!("github-{number}"),
        IssueRef::Jira(key) => format!("jira-{}", key.to_uppercase()),
        IssueRef::External { repo, number } => {
            format!(
                "external-{}-{number}",
                repo.to_lowercase().replace('/', "-")
            )
        }
    }
}

/// The name of the claim on a pull request of the project's repository.
pub fn pull_request(number: u64) -> String {
    format!("pull_request-{number}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_of_issue_has_a_claim_of_its_own() {
        assert_eq!(name(&IssueRef::GitHub(12)), "github-12");
        assert_eq!(name(&IssueRef::Jira("app-12".into())), "jira-APP-12");
        let external = IssueRef::External {
            repo: "Other/Lib".into(),
            number: 12,
        };
        assert_eq!(name(&external), "external-other-lib-12");
        assert_eq!(pull_request(12), "pull_request-12");
    }

    #[test]
    fn a_claim_reads_back_from_its_message() {
        let claim = Claim {
            name: "github-12".into(),
            installation: "0123abcd".into(),
            holder: "amaru-bot@build-1".into(),
            since: "2027-01-01T10:00:00Z".into(),
        };
        assert_eq!(Claim::parse("github-12", &claim.message()), Some(claim));
        assert_eq!(Claim::parse("github-12", "made by hand"), None);
        let no_id = "amaru claim github-12\n\nholder: someone\n";
        assert_eq!(Claim::parse("github-12", no_id), None);
    }
}
