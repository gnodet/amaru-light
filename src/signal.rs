//! Signal types and change detection for PR and issue state transitions.
//!
//! Each poll cycle, the scheduler diffs the previous and current snapshots
//! of open PRs and issues.  Detected changes become `SignalEvent`s sent
//! to a `tokio::broadcast` channel that consumers (dispatch rules, SSE,
//! logging) subscribe to.

use crate::scheduler::cache::{IssueState, PrState};
use serde::{Deserialize, Serialize};

/// A change detected between poll cycles.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Signal {
    // -- PR signals --
    Opened,
    Closed,
    Merged,
    Pushed,
    CiFailed,
    CiGreen,
    NewComments,
    ChangesRequested,
    Approved,
    Conflicting,
    Labeled,
    Draft,
    ReviewRequested,
    // -- Issue signals --
    IssueOpened,
    IssueClosed,
    IssueLabeled,
    IssueCommented,
}

/// The state snapshot at the time a signal fired.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SignalContext {
    Pr(PrState),
    Issue(IssueState),
}

/// A signal emitted when state changes between poll cycles.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignalEvent {
    pub signal: Signal,
    pub repo: String,
    pub number: u64,
    pub timestamp: String,
    pub context: SignalContext,
}

fn pr_event(signal: Signal, repo: &str, pr: &PrState, timestamp: &str) -> SignalEvent {
    SignalEvent {
        signal,
        repo: repo.to_owned(),
        number: pr.number,
        timestamp: timestamp.to_owned(),
        context: SignalContext::Pr(pr.clone()),
    }
}

fn issue_event(signal: Signal, repo: &str, issue: &IssueState, timestamp: &str) -> SignalEvent {
    SignalEvent {
        signal,
        repo: repo.to_owned(),
        number: issue.number,
        timestamp: timestamp.to_owned(),
        context: SignalContext::Issue(issue.clone()),
    }
}

/// Detect signals for PRs that are in the new snapshot: opened PRs and
/// in-place state changes.  Does **not** detect `Merged` or `Closed` —
/// those require an async forge call for PRs that left the open list.
pub fn detect_pr_signals(repo: &str, old: &[PrState], new: &[PrState]) -> Vec<SignalEvent> {
    let now = crate::db::now();
    let mut events = Vec::new();
    for pr in new {
        match old.iter().find(|p| p.number == pr.number) {
            None => events.push(pr_event(Signal::Opened, repo, pr, &now)),
            Some(prev) => detect_pr_changes(&mut events, repo, prev, pr, &now),
        }
    }
    events
}

fn detect_pr_changes(
    events: &mut Vec<SignalEvent>,
    repo: &str,
    old: &PrState,
    new: &PrState,
    now: &str,
) {
    if old.head_sha != new.head_sha {
        events.push(pr_event(Signal::Pushed, repo, new, now));
    }
    if old.ci_status != "red" && new.ci_status == "red" {
        events.push(pr_event(Signal::CiFailed, repo, new, now));
    }
    if old.ci_status != "green" && new.ci_status == "green" {
        events.push(pr_event(Signal::CiGreen, repo, new, now));
    }
    if old.review_state != "changes_requested" && new.review_state == "changes_requested" {
        events.push(pr_event(Signal::ChangesRequested, repo, new, now));
    }
    if new.approvals > old.approvals {
        events.push(pr_event(Signal::Approved, repo, new, now));
    }
    if old.mergeable != Some(false) && new.mergeable == Some(false) {
        events.push(pr_event(Signal::Conflicting, repo, new, now));
    }
    if old.draft != new.draft {
        events.push(pr_event(Signal::Draft, repo, new, now));
    }
    for label in &new.labels {
        if !old.labels.contains(label) {
            events.push(pr_event(Signal::Labeled, repo, new, now));
        }
    }
}

/// PR numbers that were in the previous snapshot but are no longer open.
pub fn disappeared_pr_numbers(old: &[PrState], new: &[PrState]) -> Vec<u64> {
    old.iter()
        .filter(|p| !new.iter().any(|n| n.number == p.number))
        .map(|p| p.number)
        .collect()
}

/// Build a `Merged` or `Closed` signal for a PR that left the open list.
/// Uses the old `PrState` as context since the PR is no longer open.
pub fn closed_or_merged(repo: &str, old_pr: &PrState, merged: bool) -> SignalEvent {
    let signal = if merged {
        Signal::Merged
    } else {
        Signal::Closed
    };
    pr_event(signal, repo, old_pr, &crate::db::now())
}

/// Detect signals for issues by comparing old and new snapshots.
pub fn detect_issue_signals(
    repo: &str,
    old: &[IssueState],
    new: &[IssueState],
) -> Vec<SignalEvent> {
    let now = crate::db::now();
    let mut events = Vec::new();
    for issue in new {
        match old.iter().find(|i| i.number == issue.number) {
            None => events.push(issue_event(Signal::IssueOpened, repo, issue, &now)),
            Some(prev) => {
                for label in &issue.labels {
                    if !prev.labels.contains(label) {
                        events.push(issue_event(Signal::IssueLabeled, repo, issue, &now));
                    }
                }
            }
        }
    }
    for issue in old {
        if !new.iter().any(|n| n.number == issue.number) {
            events.push(issue_event(Signal::IssueClosed, repo, issue, &now));
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(number: u64) -> PrState {
        PrState {
            number,
            title: format!("PR #{number}"),
            head_sha: format!("sha-{number}"),
            ci_status: "pending".into(),
            review_state: "pending".into(),
            ..PrState::default()
        }
    }

    fn issue(number: u64) -> IssueState {
        IssueState {
            number,
            title: format!("Issue #{number}"),
            ..IssueState::default()
        }
    }

    fn signals(events: &[SignalEvent]) -> Vec<(Signal, u64)> {
        events
            .iter()
            .map(|e| (e.signal.clone(), e.number))
            .collect()
    }

    #[test]
    fn new_pr_emits_opened() {
        let old = vec![];
        let new = vec![pr(1)];
        let events = detect_pr_signals("r", &old, &new);
        assert_eq!(signals(&events), [(Signal::Opened, 1)]);
    }

    #[test]
    fn unchanged_pr_emits_nothing() {
        let p = pr(1);
        let events = detect_pr_signals("r", std::slice::from_ref(&p), std::slice::from_ref(&p));
        assert!(events.is_empty());
    }

    #[test]
    fn head_sha_change_emits_pushed() {
        let old = vec![pr(1)];
        let new = vec![PrState {
            head_sha: "new-sha".into(),
            ..pr(1)
        }];
        let events = detect_pr_signals("r", &old, &new);
        assert_eq!(signals(&events), [(Signal::Pushed, 1)]);
    }

    #[test]
    fn ci_status_to_red_emits_ci_failed() {
        let old = vec![pr(1)];
        let new = vec![PrState {
            ci_status: "red".into(),
            ..pr(1)
        }];
        let events = detect_pr_signals("r", &old, &new);
        assert_eq!(signals(&events), [(Signal::CiFailed, 1)]);
    }

    #[test]
    fn ci_status_to_green_emits_ci_green() {
        let old = vec![pr(1)];
        let new = vec![PrState {
            ci_status: "green".into(),
            ..pr(1)
        }];
        let events = detect_pr_signals("r", &old, &new);
        assert_eq!(signals(&events), [(Signal::CiGreen, 1)]);
    }

    #[test]
    fn ci_staying_red_does_not_re_emit() {
        let old = vec![PrState {
            ci_status: "red".into(),
            ..pr(1)
        }];
        let new = old.clone();
        let events = detect_pr_signals("r", &old, &new);
        assert!(events.is_empty());
    }

    #[test]
    fn review_state_to_changes_requested() {
        let old = vec![pr(1)];
        let new = vec![PrState {
            review_state: "changes_requested".into(),
            ..pr(1)
        }];
        let events = detect_pr_signals("r", &old, &new);
        assert_eq!(signals(&events), [(Signal::ChangesRequested, 1)]);
    }

    #[test]
    fn approvals_increased_emits_approved() {
        let old = vec![pr(1)];
        let new = vec![PrState {
            approvals: 1,
            ..pr(1)
        }];
        let events = detect_pr_signals("r", &old, &new);
        assert_eq!(signals(&events), [(Signal::Approved, 1)]);
    }

    #[test]
    fn approvals_unchanged_does_not_emit() {
        let old = vec![PrState {
            approvals: 2,
            ..pr(1)
        }];
        let new = old.clone();
        let events = detect_pr_signals("r", &old, &new);
        assert!(events.is_empty());
    }

    #[test]
    fn mergeable_to_false_emits_conflicting() {
        let old = vec![PrState {
            mergeable: Some(true),
            ..pr(1)
        }];
        let new = vec![PrState {
            mergeable: Some(false),
            ..pr(1)
        }];
        let events = detect_pr_signals("r", &old, &new);
        assert_eq!(signals(&events), [(Signal::Conflicting, 1)]);
    }

    #[test]
    fn mergeable_none_to_false_emits_conflicting() {
        let old = vec![pr(1)];
        let new = vec![PrState {
            mergeable: Some(false),
            ..pr(1)
        }];
        let events = detect_pr_signals("r", &old, &new);
        assert_eq!(signals(&events), [(Signal::Conflicting, 1)]);
    }

    #[test]
    fn mergeable_staying_false_does_not_re_emit() {
        let old = vec![PrState {
            mergeable: Some(false),
            ..pr(1)
        }];
        let new = old.clone();
        let events = detect_pr_signals("r", &old, &new);
        assert!(events.is_empty());
    }

    #[test]
    fn draft_change_emits_draft() {
        let old = vec![pr(1)];
        let new = vec![PrState {
            draft: true,
            ..pr(1)
        }];
        let events = detect_pr_signals("r", &old, &new);
        assert_eq!(signals(&events), [(Signal::Draft, 1)]);
    }

    #[test]
    fn new_labels_emit_labeled_per_label() {
        let old = vec![PrState {
            labels: vec!["bug".into()],
            ..pr(1)
        }];
        let new = vec![PrState {
            labels: vec!["bug".into(), "backport/3.x".into(), "urgent".into()],
            ..pr(1)
        }];
        let events = detect_pr_signals("r", &old, &new);
        assert_eq!(
            signals(&events),
            [(Signal::Labeled, 1), (Signal::Labeled, 1)]
        );
    }

    #[test]
    fn disappeared_pr_numbers_finds_gone_prs() {
        let old = vec![pr(1), pr(2), pr(3)];
        let new = vec![pr(2)];
        assert_eq!(disappeared_pr_numbers(&old, &new), [1, 3]);
    }

    #[test]
    fn disappeared_pr_numbers_none_gone() {
        let old = vec![pr(1), pr(2)];
        let new = vec![pr(1), pr(2)];
        assert!(disappeared_pr_numbers(&old, &new).is_empty());
    }

    #[test]
    fn closed_or_merged_produces_merged_signal() {
        let p = pr(1);
        let event = closed_or_merged("r", &p, true);
        assert_eq!(event.signal, Signal::Merged);
        assert_eq!(event.number, 1);
        assert_eq!(event.repo, "r");
    }

    #[test]
    fn closed_or_merged_produces_closed_signal() {
        let p = pr(1);
        let event = closed_or_merged("r", &p, false);
        assert_eq!(event.signal, Signal::Closed);
    }

    #[test]
    fn new_issue_emits_issue_opened() {
        let old = vec![];
        let new = vec![issue(1)];
        let events = detect_issue_signals("r", &old, &new);
        assert_eq!(signals(&events), [(Signal::IssueOpened, 1)]);
    }

    #[test]
    fn disappeared_issue_emits_issue_closed() {
        let old = vec![issue(1)];
        let new = vec![];
        let events = detect_issue_signals("r", &old, &new);
        assert_eq!(signals(&events), [(Signal::IssueClosed, 1)]);
    }

    #[test]
    fn new_issue_label_emits_issue_labeled() {
        let old = vec![issue(1)];
        let new = vec![IssueState {
            labels: vec!["enhancement".into()],
            ..issue(1)
        }];
        let events = detect_issue_signals("r", &old, &new);
        assert_eq!(signals(&events), [(Signal::IssueLabeled, 1)]);
    }

    #[test]
    fn unchanged_issue_emits_nothing() {
        let i = issue(1);
        let events = detect_issue_signals("r", std::slice::from_ref(&i), std::slice::from_ref(&i));
        assert!(events.is_empty());
    }

    #[test]
    fn multiple_changes_emit_multiple_signals() {
        let old = vec![pr(1)];
        let new = vec![PrState {
            head_sha: "new-sha".into(),
            ci_status: "red".into(),
            draft: true,
            ..pr(1)
        }];
        let events = detect_pr_signals("r", &old, &new);
        let sigs: Vec<Signal> = events.iter().map(|e| e.signal.clone()).collect();
        assert!(sigs.contains(&Signal::Pushed));
        assert!(sigs.contains(&Signal::CiFailed));
        assert!(sigs.contains(&Signal::Draft));
        assert_eq!(sigs.len(), 3);
    }

    #[test]
    fn context_carries_the_pr_state() {
        let new_pr = PrState {
            ci_status: "green".into(),
            ..pr(1)
        };
        let events = detect_pr_signals("r", &[pr(1)], std::slice::from_ref(&new_pr));
        assert_eq!(events.len(), 1);
        let SignalContext::Pr(ref p) = events[0].context else {
            unreachable!("expected Pr context");
        };
        assert_eq!(p, &new_pr);
    }

    #[test]
    fn context_carries_the_issue_state() {
        let new_issue = IssueState {
            labels: vec!["bug".into()],
            ..issue(1)
        };
        let events = detect_issue_signals("r", &[issue(1)], std::slice::from_ref(&new_issue));
        assert_eq!(events.len(), 1);
        let SignalContext::Issue(ref i) = events[0].context else {
            unreachable!("expected Issue context");
        };
        assert_eq!(i.number, new_issue.number);
    }

    #[test]
    fn signal_serializes_to_screaming_snake_case() {
        let json = serde_json::to_string(&Signal::CiFailed).unwrap();
        assert_eq!(json, "\"CI_FAILED\"");
        let json = serde_json::to_string(&Signal::IssueOpened).unwrap();
        assert_eq!(json, "\"ISSUE_OPENED\"");
    }
}
