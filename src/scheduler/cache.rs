//! In-memory snapshots of open PRs and issues, keyed by repository.
//!
//! The scheduler updates these on every poll cycle; the web API layer
//! (Phase 3) will read them through the shared `RepoCache`.

use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

/// A pull request as the daemon sees it for change detection.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct PrState {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub labels: Vec<String>,
    pub draft: bool,
    pub head_sha: String,
    pub base_branch: String,
    pub ci_status: String,
    pub failed_checks: Vec<String>,
    pub approvals: u32,
    pub review_state: String,
    pub mergeable: Option<bool>,
    pub additions: u64,
    pub deletions: u64,
    pub created_at: String,
}

/// An issue as the daemon sees it for change detection.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct IssueState {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub milestone: Option<String>,
    pub created_at: String,
}

/// In-memory cache of the latest PR and issue snapshots, keyed by
/// `owner/repo`. Shared between the scheduler and the web API layer.
#[derive(Clone, Debug, Default)]
pub struct RepoCache {
    prs: Arc<RwLock<HashMap<String, Vec<PrState>>>>,
    issues: Arc<RwLock<HashMap<String, Vec<IssueState>>>>,
}

impl RepoCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the PR snapshot for `repo`.
    pub fn set_prs(&self, repo: &str, prs: Vec<PrState>) {
        if let Ok(mut map) = self.prs.write() {
            map.insert(repo.to_owned(), prs);
        }
    }

    /// The latest PR snapshot for `repo`, or an empty list.
    pub fn prs(&self, repo: &str) -> Vec<PrState> {
        self.prs
            .read()
            .ok()
            .and_then(|map| map.get(repo).cloned())
            .unwrap_or_default()
    }

    /// The previous `head_sha` for a PR, used to decide whether to fetch
    /// per-PR details.
    pub fn pr_head_sha(&self, repo: &str, number: u64) -> Option<String> {
        self.prs.read().ok().and_then(|map| {
            map.get(repo)
                .and_then(|prs| prs.iter().find(|p| p.number == number))
                .map(|p| p.head_sha.clone())
        })
    }

    /// Replace the issue snapshot for `repo`.
    pub fn set_issues(&self, repo: &str, issues: Vec<IssueState>) {
        if let Ok(mut map) = self.issues.write() {
            map.insert(repo.to_owned(), issues);
        }
    }

    /// The latest issue snapshot for `repo`, or an empty list.
    pub fn issues(&self, repo: &str) -> Vec<IssueState> {
        self.issues
            .read()
            .ok()
            .and_then(|map| map.get(repo).cloned())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_and_retrieves_prs() {
        let cache = RepoCache::new();
        assert!(cache.prs("me/app").is_empty());
        let pr = PrState {
            number: 1,
            title: "Fix it".into(),
            head_sha: "abc123".into(),
            ..PrState::default()
        };
        cache.set_prs("me/app", vec![pr.clone()]);
        assert_eq!(cache.prs("me/app"), vec![pr]);
        assert_eq!(cache.pr_head_sha("me/app", 1), Some("abc123".into()));
        assert_eq!(cache.pr_head_sha("me/app", 99), None);
    }

    #[test]
    fn stores_and_retrieves_issues() {
        let cache = RepoCache::new();
        assert!(cache.issues("me/app").is_empty());
        let issue = IssueState {
            number: 42,
            title: "Add feature".into(),
            author: "alice".into(),
            ..IssueState::default()
        };
        cache.set_issues("me/app", vec![issue.clone()]);
        assert_eq!(cache.issues("me/app"), vec![issue]);
    }

    #[test]
    fn replacing_a_snapshot_overwrites_the_previous_one() {
        let cache = RepoCache::new();
        let old = PrState {
            number: 1,
            head_sha: "old".into(),
            ..PrState::default()
        };
        cache.set_prs("me/app", vec![old]);
        let new = PrState {
            number: 2,
            head_sha: "new".into(),
            ..PrState::default()
        };
        cache.set_prs("me/app", vec![new.clone()]);
        assert_eq!(cache.prs("me/app"), vec![new]);
    }
}
