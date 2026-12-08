//! Polling open PRs and issues into the in-memory cache.

use super::{Scheduler, log};
use crate::{
    forge::{CheckRun, OpenPr, PrReview},
    scheduler::cache::{IssueState, PrState},
    signal,
};
use anyhow::Result;

impl Scheduler {
    /// Fetch open PRs for every configured project and update the cache.
    pub(super) async fn poll_prs(&self) -> Result<()> {
        let svc = self.svc();
        let projects = svc.settings.projects.clone();
        for project in &projects {
            if let Err(e) = self.poll_prs_for(&project.repo).await {
                log(&format!("{}: cannot list PRs: {e:#}", project.repo));
            }
        }
        Ok(())
    }

    async fn poll_prs_for(&self, repo: &str) -> Result<()> {
        let svc = self.svc();
        let open = svc.forge.open_prs(repo).await?;
        let Some(open) = open else {
            return Ok(());
        };
        let old = self.cache.prs(repo);
        let mut states = Vec::with_capacity(open.len());
        for pr in &open {
            let details = self.pr_details(repo, pr).await;
            states.push(details);
        }
        let mut events = signal::detect_pr_signals(repo, &old, &states);
        self.detect_disappeared(repo, &old, &states, &mut events)
            .await;
        self.cache.set_prs(repo, states);
        self.emit(events);
        Ok(())
    }

    async fn detect_disappeared(
        &self,
        repo: &str,
        old: &[PrState],
        new: &[PrState],
        events: &mut Vec<signal::SignalEvent>,
    ) {
        let svc = self.svc();
        for number in signal::disappeared_pr_numbers(old, new) {
            let Some(old_pr) = old.iter().find(|p| p.number == number) else {
                continue;
            };
            match svc.forge.pr(repo, number).await {
                Ok(pr) => {
                    events.push(signal::closed_or_merged(repo, old_pr, pr.merged));
                }
                Err(e) => {
                    log(&format!(
                        "{repo}#{number}: cannot determine merge state: {e:#}"
                    ));
                }
            }
        }
    }

    fn emit(&self, events: Vec<signal::SignalEvent>) {
        for event in events {
            let _ = self.signal_tx.send(event);
        }
    }

    async fn pr_details(&self, repo: &str, pr: &OpenPr) -> PrState {
        let previous_sha = self.cache.pr_head_sha(repo, pr.number);
        let changed = previous_sha.as_deref() != Some(&pr.head_sha);
        let (ci_status, failed_checks, approvals, review_state) = if changed {
            self.fetch_pr_details(repo, pr).await
        } else {
            self.carry_pr_details(repo, pr.number)
        };
        PrState {
            number: pr.number,
            title: pr.title.clone(),
            author: pr.author.clone(),
            labels: pr.labels.clone(),
            draft: pr.draft,
            head_sha: pr.head_sha.clone(),
            base_branch: pr.base_branch.clone(),
            ci_status,
            failed_checks,
            approvals,
            review_state,
            mergeable: pr.mergeable,
            additions: pr.additions,
            deletions: pr.deletions,
            created_at: pr.created_at.clone(),
        }
    }

    async fn fetch_pr_details(
        &self,
        repo: &str,
        pr: &OpenPr,
    ) -> (String, Vec<String>, u32, String) {
        let svc = self.svc();
        let ci = svc.forge.check_runs(repo, &pr.head_sha).await;
        let reviews = svc.forge.pr_reviews(repo, pr.number).await;
        let (ci_status, failed_checks) = match ci {
            Ok(runs) => ci_summary(&runs),
            Err(e) => {
                log(&format!("{repo}#{}: cannot fetch CI: {e:#}", pr.number));
                ("pending".to_owned(), Vec::new())
            }
        };
        let (approvals, review_state) = match reviews {
            Ok(revs) => review_summary(&revs),
            Err(e) => {
                log(&format!(
                    "{repo}#{}: cannot fetch reviews: {e:#}",
                    pr.number
                ));
                (0, "pending".to_owned())
            }
        };
        (ci_status, failed_checks, approvals, review_state)
    }

    fn carry_pr_details(&self, repo: &str, number: u64) -> (String, Vec<String>, u32, String) {
        let old = self.cache.prs(repo);
        let prev = old.iter().find(|p| p.number == number);
        match prev {
            Some(p) => (
                p.ci_status.clone(),
                p.failed_checks.clone(),
                p.approvals,
                p.review_state.clone(),
            ),
            None => ("pending".into(), Vec::new(), 0, "pending".into()),
        }
    }

    /// Build issue state from the issues `claim_new` already fetched and
    /// store them in the cache.
    pub(super) fn cache_issues(&self, repo: &str, issues: &[crate::forge::Issue]) {
        let old = self.cache.issues(repo);
        let states: Vec<IssueState> = issues
            .iter()
            .filter(|i| i.open)
            .map(|i| IssueState {
                number: i.number,
                title: i.title.clone(),
                author: i.author.clone(),
                labels: i.labels.clone(),
                assignee: i.assignees.first().cloned(),
                milestone: i.milestone.clone(),
                created_at: i.created_at.clone(),
            })
            .collect();
        let events = signal::detect_issue_signals(repo, &old, &states);
        self.cache.set_issues(repo, states);
        self.emit(events);
    }
}

fn ci_summary(runs: &[CheckRun]) -> (String, Vec<String>) {
    if runs.is_empty() {
        return ("pending".to_owned(), Vec::new());
    }
    let mut failed = Vec::new();
    let mut all_passed = true;
    for run in runs {
        match run.conclusion.as_deref() {
            Some("success" | "skipped" | "neutral") => {}
            Some("failure" | "timed_out") => {
                all_passed = false;
                failed.push(run.name.clone());
            }
            _ => {
                all_passed = false;
            }
        }
    }
    if all_passed {
        ("green".to_owned(), Vec::new())
    } else if failed.is_empty() {
        ("pending".to_owned(), Vec::new())
    } else {
        ("red".to_owned(), failed)
    }
}

fn review_summary(reviews: &[PrReview]) -> (u32, String) {
    let mut approvals: u32 = 0;
    let mut changes_requested = false;
    let mut seen = std::collections::HashMap::new();
    for review in reviews {
        seen.insert(review.author.clone(), review.state.clone());
    }
    for state in seen.values() {
        match state.as_str() {
            "APPROVED" => approvals = approvals.saturating_add(1),
            "CHANGES_REQUESTED" => changes_requested = true,
            _ => {}
        }
    }
    let state = if changes_requested {
        "changes_requested"
    } else if approvals > 0 {
        "approved"
    } else {
        "pending"
    };
    (approvals, state.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ci_all_green() {
        let runs = vec![
            CheckRun {
                name: "build".into(),
                conclusion: Some("success".into()),
            },
            CheckRun {
                name: "lint".into(),
                conclusion: Some("success".into()),
            },
        ];
        let (status, failed) = ci_summary(&runs);
        assert_eq!(status, "green");
        assert!(failed.is_empty());
    }

    #[test]
    fn ci_with_failure() {
        let runs = vec![
            CheckRun {
                name: "build".into(),
                conclusion: Some("success".into()),
            },
            CheckRun {
                name: "tests".into(),
                conclusion: Some("failure".into()),
            },
        ];
        let (status, failed) = ci_summary(&runs);
        assert_eq!(status, "red");
        assert_eq!(failed, ["tests"]);
    }

    #[test]
    fn ci_pending_when_in_progress() {
        let runs = vec![CheckRun {
            name: "build".into(),
            conclusion: None,
        }];
        let (status, failed) = ci_summary(&runs);
        assert_eq!(status, "pending");
        assert!(failed.is_empty());
    }

    #[test]
    fn ci_empty_is_pending() {
        let (status, failed) = ci_summary(&[]);
        assert_eq!(status, "pending");
        assert!(failed.is_empty());
    }

    #[test]
    fn review_approved() {
        let reviews = vec![PrReview {
            state: "APPROVED".into(),
            author: "alice".into(),
        }];
        let (approvals, state) = review_summary(&reviews);
        assert_eq!(approvals, 1);
        assert_eq!(state, "approved");
    }

    #[test]
    fn review_changes_requested_wins() {
        let reviews = vec![
            PrReview {
                state: "APPROVED".into(),
                author: "alice".into(),
            },
            PrReview {
                state: "CHANGES_REQUESTED".into(),
                author: "bob".into(),
            },
        ];
        let (approvals, state) = review_summary(&reviews);
        assert_eq!(approvals, 1);
        assert_eq!(state, "changes_requested");
    }

    #[test]
    fn review_latest_per_author_wins() {
        let reviews = vec![
            PrReview {
                state: "CHANGES_REQUESTED".into(),
                author: "alice".into(),
            },
            PrReview {
                state: "APPROVED".into(),
                author: "alice".into(),
            },
        ];
        let (approvals, state) = review_summary(&reviews);
        assert_eq!(approvals, 1);
        assert_eq!(state, "approved");
    }

    #[test]
    fn review_no_reviews_is_pending() {
        let (approvals, state) = review_summary(&[]);
        assert_eq!(approvals, 0);
        assert_eq!(state, "pending");
    }
}
