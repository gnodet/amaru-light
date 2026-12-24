//! Project checks run in a ticket's worktree.

use crate::{
    process::{Cancel, Exit},
    settings::CheckSettings,
    site::{self, Site},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The first check that failed.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Failure {
    pub name: String,
    pub command: String,
    pub exit: String,
    /// The end of the combined output.
    pub output: String,
}

impl Failure {
    /// Whether the check ran into its limit, which says nothing about the
    /// change: it is never given to the agent as a failure to fix.
    pub fn timed_out(&self) -> bool {
        self.exit == format!("{:?}", Exit::TimedOut)
    }

    /// Whether it is `check` that failed. Several checks can have one name.
    pub fn is_of(&self, check: &CheckSettings) -> bool {
        self.name == check.name && self.command == check.run
    }
}

/// How far the checks of one commit got. The ticket keeps it, so a review
/// round that ends without a commit does not run them again, and a daemon
/// restarted in the middle of them goes on where they were: the checks that passed on the commit do not run again, and a
/// failure the agent was fixing goes back to the agent.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Progress {
    /// The commit the checks ran on.
    pub commit: String,
    /// The checks that passed on it.
    #[serde(default)]
    pub passed: Vec<Passed>,
    /// The check that failed on it, while the agent has not finished a turn
    /// to fix it.
    #[serde(default)]
    pub failure: Option<Failure>,
}

/// A check that passed, named as the project file had it then: a check
/// whose command changed since runs again.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Passed {
    pub name: String,
    pub command: String,
}

impl Progress {
    pub fn new(commit: &str) -> Self {
        Self {
            commit: commit.to_owned(),
            ..Self::default()
        }
    }

    /// Whether `check` passed on the commit.
    pub fn has_passed(&self, check: &CheckSettings) -> bool {
        self.passed
            .iter()
            .any(|p| p.name == check.name && p.command == check.run)
    }

    pub fn pass(&mut self, check: &CheckSettings) {
        if !self.has_passed(check) {
            self.passed.push(Passed {
                name: check.name.clone(),
                command: check.run.clone(),
            });
        }
    }

    /// The failure the agent was fixing, when it is still one of `checks`. An
    /// older version also recorded timeouts here: those checks run again.
    pub fn unfixed(&self, checks: &[CheckSettings]) -> Option<&Failure> {
        self.failure
            .as_ref()
            .filter(|f| !f.timed_out() && checks.iter().any(|c| f.is_of(c)))
    }
}

/// Run one check; its failure, if it fails.
pub async fn run_one(
    site: &dyn Site,
    check: &CheckSettings,
    worktree: &Path,
    cancel: Option<Cancel>,
) -> Result<Option<Failure>> {
    let (exit, output) = site::shell(
        site,
        &check.run,
        worktree.to_path_buf(),
        check.timeout.0,
        cancel,
    )
    .await?;
    if exit == Exit::Cancelled {
        anyhow::bail!("cancelled");
    }
    if exit == Exit::Code(0) {
        return Ok(None);
    }
    Ok(Some(Failure {
        name: check.name.clone(),
        command: check.run.clone(),
        exit: format!("{exit:?}"),
        output,
    }))
}

/// Run every check in order and stop at the first failure.
pub async fn run(
    site: &dyn Site,
    checks: &[CheckSettings],
    worktree: &Path,
    cancel: Option<Cancel>,
) -> Result<Option<Failure>> {
    for check in checks {
        if let Some(failure) = run_one(site, check, worktree, cancel.clone()).await? {
            return Ok(Some(failure));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{settings::Span, site::LocalSite};

    fn check(name: &str, run: &str) -> CheckSettings {
        CheckSettings {
            name: name.into(),
            run: run.into(),
            timeout: Span::secs(10),
            remote: false,
        }
    }

    #[tokio::test]
    async fn reports_a_failure_with_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let ok = check("ok", "true");
        assert!(
            run_one(&LocalSite, &ok, dir.path(), None)
                .await
                .unwrap()
                .is_none()
        );
        let tests = check("tests", "echo 2 failed; exit 1");
        let failure = run_one(&LocalSite, &tests, dir.path(), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failure.name, "tests");
        assert_eq!(failure.output, "2 failed\n");
        assert!(!failure.timed_out());
    }

    #[tokio::test]
    async fn tells_a_timeout_from_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let slow = CheckSettings {
            timeout: Span::secs(1),
            ..check("slow", "echo building; sleep 30")
        };
        let failure = run_one(&LocalSite, &slow, dir.path(), None)
            .await
            .unwrap()
            .unwrap();
        assert!(failure.timed_out(), "{failure:?}");
        assert_eq!(failure.output, "building\n");
        // One recorded by an older version is not the agent's to fix.
        let mut progress = Progress::new("abc");
        progress.failure = Some(failure);
        assert!(progress.unfixed(&[slow]).is_none());
    }

    #[test]
    fn remembers_checks_by_name_and_command() {
        let mut progress = Progress::new("abc");
        let build = check("build", "make");
        progress.pass(&build);
        progress.pass(&build);
        assert_eq!(progress.passed.len(), 1);
        assert!(progress.has_passed(&build));
        assert!(!progress.has_passed(&check("build", "make all")));
        progress.failure = Some(Failure {
            name: "tests".into(),
            command: "make test".into(),
            ..Failure::default()
        });
        assert!(progress.unfixed(&[check("tests", "make test")]).is_some());
        assert!(progress.unfixed(&[check("tests", "make check")]).is_none());
    }
}
