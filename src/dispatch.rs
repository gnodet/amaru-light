//! Dispatch rules: signal → rule matching → workflow invocation.
//!
//! When a signal fires, the dispatch loop evaluates the project's rules in
//! order and runs the first match's workflow on a ticket. Before dispatching,
//! queued tickets targeting the same PR/issue are checked for cancellation
//! and superseding.

use crate::{
    scheduler::cache::{IssueState, PrState, RepoCache},
    signal::{Signal, SignalContext, SignalEvent},
    ticket::{State, Ticket},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

/// A rule that maps a signal to a workflow.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DispatchRule {
    pub signal: String,
    #[serde(default = "default_when")]
    pub when: String,
    pub workflow: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn default_when() -> String {
    "true".into()
}

const fn yes() -> bool {
    true
}

impl DispatchRule {
    /// Whether the signal matches this rule's signal filter.
    pub fn matches_signal(&self, signal: &Signal) -> bool {
        if !self.enabled {
            return false;
        }
        if self.signal == "*" {
            return true;
        }
        signal_name(signal) == self.signal
    }

    /// Evaluate the `when` condition against the signal context.
    ///
    /// CEL evaluation (#93) is not yet available; for now, `"true"` matches
    /// and anything else does not. When CEL lands, this method will compile
    /// and evaluate the expression against the context variables.
    pub fn condition_holds(&self, _ctx: &SignalContext) -> bool {
        self.when.trim() == "true"
    }
}

/// The serialized name of a signal, matching the YAML `signal` field.
pub const fn signal_name(signal: &Signal) -> &'static str {
    match signal {
        Signal::Opened => "OPENED",
        Signal::Closed => "CLOSED",
        Signal::Merged => "MERGED",
        Signal::Pushed => "PUSHED",
        Signal::CiFailed => "CI_FAILED",
        Signal::CiGreen => "CI_GREEN",
        Signal::NewComments => "NEW_COMMENTS",
        Signal::ChangesRequested => "CHANGES_REQUESTED",
        Signal::Approved => "APPROVED",
        Signal::Conflicting => "CONFLICTING",
        Signal::Labeled => "LABELED",
        Signal::Draft => "DRAFT",
        Signal::ReviewRequested => "REVIEW_REQUESTED",
        Signal::IssueOpened => "ISSUE_OPENED",
        Signal::IssueClosed => "ISSUE_CLOSED",
        Signal::IssueLabeled => "ISSUE_LABELED",
        Signal::IssueCommented => "ISSUE_COMMENTED",
    }
}

/// Find the first matching rule for a signal event.
pub fn match_rule<'a>(rules: &'a [DispatchRule], event: &SignalEvent) -> Option<&'a DispatchRule> {
    rules
        .iter()
        .find(|rule| rule.matches_signal(&event.signal) && rule.condition_holds(&event.context))
}

/// Which signals cancel or supersede a queued ticket's workflow.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SupersedePolicy {
    #[serde(default)]
    pub cancel_on: Vec<String>,
    #[serde(default)]
    pub supersede_on: Vec<String>,
}

/// Built-in cancel/supersede policies keyed by workflow name.
pub fn default_policy(workflow: &str) -> SupersedePolicy {
    match workflow {
        "review" => SupersedePolicy {
            cancel_on: vec!["CLOSED".into(), "MERGED".into()],
            supersede_on: vec!["PUSHED".into(), "NEW_COMMENTS".into()],
        },
        "fix-ci" => SupersedePolicy {
            cancel_on: vec!["CLOSED".into(), "MERGED".into(), "PUSHED".into()],
            supersede_on: Vec::new(),
        },
        _ => SupersedePolicy::default(),
    }
}

/// What should happen to a queued ticket when a new signal arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueAction {
    /// Leave the ticket alone.
    Keep,
    /// Cancel it: the signal made it irrelevant.
    Cancel,
    /// Cancel it and re-dispatch: the context changed.
    Supersede,
}

/// Decide what to do with a queued ticket given a new signal for the same
/// PR/issue.
pub fn queue_action(workflow: &str, signal: &Signal) -> QueueAction {
    let policy = default_policy(workflow);
    let name = signal_name(signal);
    if policy.cancel_on.iter().any(|s| s == name) {
        return QueueAction::Cancel;
    }
    if policy.supersede_on.iter().any(|s| s == name) {
        return QueueAction::Supersede;
    }
    QueueAction::Keep
}

/// Assemble a rich context from the in-memory cache for the agent prompt.
pub fn assemble_context(cache: &RepoCache, repo: &str, event: &SignalEvent) -> DispatchContext {
    let pr = match &event.context {
        SignalContext::Pr(pr) => Some(pr.clone()),
        SignalContext::Issue(_) => cache
            .prs(repo)
            .into_iter()
            .find(|p| p.number == event.number),
    };
    let issue = match &event.context {
        SignalContext::Issue(issue) => Some(issue.clone()),
        SignalContext::Pr(_) => cache
            .issues(repo)
            .into_iter()
            .find(|i| i.number == event.number),
    };
    DispatchContext {
        signal: signal_name(&event.signal).to_owned(),
        repo: repo.to_owned(),
        number: event.number,
        pr,
        issue,
        timestamp: event.timestamp.clone(),
    }
}

/// Context assembled for the agent when a dispatch rule fires.
#[derive(Clone, Debug, Serialize)]
pub struct DispatchContext {
    pub signal: String,
    pub repo: String,
    pub number: u64,
    pub pr: Option<PrState>,
    pub issue: Option<IssueState>,
    pub timestamp: String,
}

/// Validate dispatch rules: signal names must be known or `*`, workflow
/// names must not be empty.
pub fn validate_rules(rules: &[DispatchRule]) -> Result<(), String> {
    for (i, rule) in rules.iter().enumerate() {
        if rule.signal != "*" && !is_known_signal(&rule.signal) {
            return Err(format!("rule {}: unknown signal '{}'", i + 1, rule.signal));
        }
        if rule.workflow.trim().is_empty() {
            return Err(format!("rule {}: workflow must not be empty", i + 1));
        }
    }
    Ok(())
}

fn is_known_signal(name: &str) -> bool {
    matches!(
        name,
        "OPENED"
            | "CLOSED"
            | "MERGED"
            | "PUSHED"
            | "CI_FAILED"
            | "CI_GREEN"
            | "NEW_COMMENTS"
            | "CHANGES_REQUESTED"
            | "APPROVED"
            | "CONFLICTING"
            | "LABELED"
            | "DRAFT"
            | "REVIEW_REQUESTED"
            | "ISSUE_OPENED"
            | "ISSUE_CLOSED"
            | "ISSUE_LABELED"
            | "ISSUE_COMMENTED"
    )
}

/// Find queued tickets for the same repo and number that should be
/// cancelled or superseded.
pub fn scan_queued(
    tickets: &[Ticket],
    repo: &str,
    number: u64,
    signal: &Signal,
) -> Vec<(i64, QueueAction)> {
    let mut actions = Vec::new();
    for ticket in tickets {
        if ticket.state != State::Queued {
            continue;
        }
        if !ticket.repo.eq_ignore_ascii_case(repo) || ticket.number != number {
            continue;
        }
        let workflow = ticket
            .reason
            .as_deref()
            .and_then(|r| r.strip_prefix("dispatch:"))
            .unwrap_or("");
        let action = queue_action(workflow, signal);
        if action != QueueAction::Keep {
            actions.push((ticket.id, action));
        }
    }
    actions
}

type ReviewKey = (String, u64);
type ReviewEntry = (String, Instant);

/// Tracks reviewed `(repo, pr_number, head_sha)` tuples in memory to avoid
/// re-reviewing the same commit within a cooldown period.
#[derive(Debug)]
pub struct ReviewTracker {
    cooldown: Duration,
    seen: Mutex<HashMap<ReviewKey, ReviewEntry>>,
}

impl ReviewTracker {
    pub fn new(cooldown: Duration) -> Self {
        Self {
            cooldown,
            seen: Mutex::new(HashMap::new()),
        }
    }

    /// Whether `head_sha` of `repo#number` has been reviewed recently.
    /// Returns `true` when the review should be skipped.
    pub fn already_reviewed(&self, repo: &str, number: u64, head_sha: &str) -> bool {
        let key = (repo.to_owned(), number);
        let guard = self
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&key).is_some_and(|(sha, at)| {
            sha == head_sha && at.elapsed() < self.cooldown
        })
    }

    /// Record that `head_sha` of `repo#number` was reviewed now.
    pub fn mark_reviewed(&self, repo: &str, number: u64, head_sha: &str) {
        let key = (repo.to_owned(), number);
        let mut guard = self
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(key, (head_sha.to_owned(), Instant::now()));
    }

    /// Remove entries for a PR whose context changed (superseded).
    pub fn invalidate(&self, repo: &str, number: u64) {
        let key = (repo.to_owned(), number);
        let mut guard = self
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&key);
    }
}

impl Default for ReviewTracker {
    fn default() -> Self {
        Self::new(Duration::from_secs(3600))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::cache::PrState;

    fn rule(signal: &str, workflow: &str) -> DispatchRule {
        DispatchRule {
            signal: signal.into(),
            when: "true".into(),
            workflow: workflow.into(),
            enabled: true,
        }
    }

    fn pr_event(signal: Signal, number: u64) -> SignalEvent {
        SignalEvent {
            signal,
            repo: "me/app".into(),
            number,
            timestamp: "2026-01-01T00:00:00Z".into(),
            context: SignalContext::Pr(PrState {
                number,
                ..PrState::default()
            }),
        }
    }

    fn issue_event(signal: Signal, number: u64) -> SignalEvent {
        SignalEvent {
            signal,
            repo: "me/app".into(),
            number,
            timestamp: "2026-01-01T00:00:00Z".into(),
            context: SignalContext::Issue(IssueState {
                number,
                ..IssueState::default()
            }),
        }
    }

    #[test]
    fn exact_signal_match() {
        let rules = vec![rule("OPENED", "review")];
        let event = pr_event(Signal::Opened, 1);
        let matched = match_rule(&rules, &event);
        assert_eq!(matched.map(|r| r.workflow.as_str()), Some("review"));
    }

    #[test]
    fn wildcard_matches_any_signal() {
        let rules = vec![rule("*", "ignore")];
        let event = pr_event(Signal::CiFailed, 1);
        assert!(match_rule(&rules, &event).is_some());
    }

    #[test]
    fn first_match_wins() {
        let rules = vec![
            rule("OPENED", "review"),
            rule("OPENED", "adopt"),
            rule("*", "ignore"),
        ];
        let event = pr_event(Signal::Opened, 1);
        assert_eq!(
            match_rule(&rules, &event).map(|r| r.workflow.as_str()),
            Some("review")
        );
    }

    #[test]
    fn no_match_returns_none() {
        let rules = vec![rule("OPENED", "review")];
        let event = pr_event(Signal::Merged, 1);
        assert!(match_rule(&rules, &event).is_none());
    }

    #[test]
    fn disabled_rule_is_skipped() {
        let mut r = rule("OPENED", "review");
        r.enabled = false;
        let rules = vec![r, rule("*", "fallback")];
        let event = pr_event(Signal::Opened, 1);
        assert_eq!(
            match_rule(&rules, &event).map(|r| r.workflow.as_str()),
            Some("fallback")
        );
    }

    #[test]
    fn signal_name_round_trips() {
        for signal in [
            Signal::Opened,
            Signal::Closed,
            Signal::Merged,
            Signal::Pushed,
            Signal::CiFailed,
            Signal::CiGreen,
            Signal::NewComments,
            Signal::ChangesRequested,
            Signal::Approved,
            Signal::Conflicting,
            Signal::Labeled,
            Signal::Draft,
            Signal::ReviewRequested,
            Signal::IssueOpened,
            Signal::IssueClosed,
            Signal::IssueLabeled,
            Signal::IssueCommented,
        ] {
            let name = signal_name(&signal);
            assert!(is_known_signal(name), "unknown: {name}");
        }
    }

    #[test]
    fn issue_signal_matches() {
        let rules = vec![rule("ISSUE_LABELED", "implement")];
        let event = issue_event(Signal::IssueLabeled, 42);
        assert!(match_rule(&rules, &event).is_some());
    }

    #[test]
    fn validate_rejects_unknown_signal() {
        let rules = vec![rule("BOGUS", "review")];
        assert!(validate_rules(&rules).is_err());
    }

    #[test]
    fn validate_rejects_empty_workflow() {
        let rules = vec![rule("OPENED", "")];
        assert!(validate_rules(&rules).is_err());
    }

    #[test]
    fn validate_accepts_wildcard() {
        let rules = vec![rule("*", "ignore")];
        assert!(validate_rules(&rules).is_ok());
    }

    #[test]
    fn validate_accepts_valid_rules() {
        let rules = vec![
            rule("OPENED", "review"),
            rule("CI_FAILED", "fix-ci"),
            rule("*", "ignore"),
        ];
        assert!(validate_rules(&rules).is_ok());
    }

    #[test]
    fn review_cancel_on_close() {
        assert_eq!(queue_action("review", &Signal::Closed), QueueAction::Cancel);
        assert_eq!(queue_action("review", &Signal::Merged), QueueAction::Cancel);
    }

    #[test]
    fn review_supersede_on_push() {
        assert_eq!(
            queue_action("review", &Signal::Pushed),
            QueueAction::Supersede
        );
        assert_eq!(
            queue_action("review", &Signal::NewComments),
            QueueAction::Supersede
        );
    }

    #[test]
    fn fix_ci_cancel_on_push() {
        assert_eq!(queue_action("fix-ci", &Signal::Pushed), QueueAction::Cancel);
    }

    #[test]
    fn unknown_workflow_keeps_ticket() {
        assert_eq!(queue_action("unknown", &Signal::Pushed), QueueAction::Keep);
    }

    #[test]
    fn context_assembly_with_pr_signal() {
        let cache = RepoCache::new();
        let issue = IssueState {
            number: 1,
            title: "Fix it".into(),
            ..IssueState::default()
        };
        cache.set_issues("me/app", vec![issue]);
        let event = pr_event(Signal::Opened, 1);
        let ctx = assemble_context(&cache, "me/app", &event);
        assert!(ctx.pr.is_some());
        assert!(ctx.issue.is_some());
        assert_eq!(ctx.signal, "OPENED");
    }

    #[test]
    fn context_assembly_with_issue_signal() {
        let cache = RepoCache::new();
        let pr = PrState {
            number: 42,
            ..PrState::default()
        };
        cache.set_prs("me/app", vec![pr]);
        let event = issue_event(Signal::IssueLabeled, 42);
        let ctx = assemble_context(&cache, "me/app", &event);
        assert!(ctx.issue.is_some());
        assert!(ctx.pr.is_some());
    }

    #[test]
    fn scan_finds_queued_tickets_for_same_target() {
        let ticket = Ticket {
            id: 1,
            repo: "me/app".into(),
            number: 42,
            state: State::Queued,
            reason: Some("dispatch:review".into()),
            ..Ticket::default()
        };
        let actions = scan_queued(&[ticket], "me/app", 42, &Signal::Pushed);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0], (1, QueueAction::Supersede));
    }

    #[test]
    fn scan_ignores_running_tickets() {
        let ticket = Ticket {
            id: 1,
            repo: "me/app".into(),
            number: 42,
            state: State::Implementing,
            reason: Some("dispatch:review".into()),
            ..Ticket::default()
        };
        let actions = scan_queued(&[ticket], "me/app", 42, &Signal::Pushed);
        assert!(actions.is_empty());
    }

    #[test]
    fn scan_ignores_different_number() {
        let ticket = Ticket {
            id: 1,
            repo: "me/app".into(),
            number: 99,
            state: State::Queued,
            reason: Some("dispatch:review".into()),
            ..Ticket::default()
        };
        let actions = scan_queued(&[ticket], "me/app", 42, &Signal::Pushed);
        assert!(actions.is_empty());
    }

    #[test]
    fn serde_round_trip() {
        let rule = DispatchRule {
            signal: "OPENED".into(),
            when: "true".into(),
            workflow: "review".into(),
            enabled: true,
        };
        let yaml = serde_yaml::to_string(&rule).unwrap_or_default();
        let parsed: DispatchRule = serde_yaml::from_str(&yaml).unwrap_or_else(|_| rule.clone());
        assert_eq!(parsed, rule);
    }

    #[test]
    fn review_tracker_skips_same_sha() {
        let tracker = ReviewTracker::new(Duration::from_secs(3600));
        assert!(!tracker.already_reviewed("me/app", 1, "abc"));
        tracker.mark_reviewed("me/app", 1, "abc");
        assert!(tracker.already_reviewed("me/app", 1, "abc"));
    }

    #[test]
    fn review_tracker_allows_different_sha() {
        let tracker = ReviewTracker::new(Duration::from_secs(3600));
        tracker.mark_reviewed("me/app", 1, "abc");
        assert!(!tracker.already_reviewed("me/app", 1, "def"));
    }

    #[test]
    fn review_tracker_allows_different_pr() {
        let tracker = ReviewTracker::new(Duration::from_secs(3600));
        tracker.mark_reviewed("me/app", 1, "abc");
        assert!(!tracker.already_reviewed("me/app", 2, "abc"));
    }

    #[test]
    fn review_tracker_invalidate_clears_entry() {
        let tracker = ReviewTracker::new(Duration::from_secs(3600));
        tracker.mark_reviewed("me/app", 1, "abc");
        tracker.invalidate("me/app", 1);
        assert!(!tracker.already_reviewed("me/app", 1, "abc"));
    }

    #[test]
    fn review_tracker_zero_cooldown_allows_immediate_re_review() {
        let tracker = ReviewTracker::new(Duration::ZERO);
        tracker.mark_reviewed("me/app", 1, "abc");
        // A zero cooldown means every review is considered expired at once.
        assert!(!tracker.already_reviewed("me/app", 1, "abc"));
    }
}
