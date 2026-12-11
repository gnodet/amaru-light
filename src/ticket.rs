//! Tickets and their lifecycle states.

use crate::{contract::Reply, forge::Feedback};
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf};

/// Where a ticket is in its lifecycle.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum State {
    #[default]
    Queued,
    /// Waiting for something that resolves itself, such as an issue this
    /// one depends on getting a pull request; the daemon checks every poll.
    Waiting,
    Preparing,
    /// Analyzing the issue and commenting on it, instead of implementing.
    Analyzing,
    Implementing,
    Checking,
    SelfReview,
    Publishing,
    AwaitingReview,
    AddressingReview,
    Done,
    Blocked,
    Cancelled,
}

impl State {
    pub const ALL: [Self; 13] = [
        Self::Queued,
        Self::Waiting,
        Self::Preparing,
        Self::Analyzing,
        Self::Implementing,
        Self::Checking,
        Self::SelfReview,
        Self::Publishing,
        Self::AwaitingReview,
        Self::AddressingReview,
        Self::Done,
        Self::Blocked,
        Self::Cancelled,
    ];

    /// No further work will happen without a human.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }

    /// The daemon has work to do on the ticket: a job runs it, on a worker
    /// slot or not (see [`State::needs_worker`]).
    pub const fn needs_slot(self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::Preparing
                | Self::Analyzing
                | Self::Implementing
                | Self::Checking
                | Self::SelfReview
                | Self::Publishing
                | Self::AddressingReview
        )
    }

    /// The ticket takes a worker slot in this state. A slot is for an agent
    /// turn, so the checks run without one, local or remote: a long test run
    /// must not keep the agents of the other tickets waiting. A failed check
    /// takes one again for the agent's fix; see [`Ticket::needs_worker`].
    pub const fn needs_worker(self) -> bool {
        self.needs_slot() && !matches!(self, Self::Checking)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "QUEUED",
            Self::Waiting => "WAITING",
            Self::Preparing => "PREPARING",
            Self::Analyzing => "ANALYZING",
            Self::Implementing => "IMPLEMENTING",
            Self::Checking => "CHECKING",
            Self::SelfReview => "SELF_REVIEW",
            Self::Publishing => "PUBLISHING",
            Self::AwaitingReview => "AWAITING_REVIEW",
            Self::AddressingReview => "ADDRESSING_REVIEW",
            Self::Done => "DONE",
            Self::Blocked => "BLOCKED",
            Self::Cancelled => "CANCELLED",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == text)
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a ticket does with its issue.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Goal {
    /// Implement it and open a pull request.
    #[default]
    Implement,
    /// Analyze it and post the analysis as a comment.
    Analyze,
}

/// How a ticket entered the queue.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    #[default]
    Manual,
    Milestone,
    Autonomous,
    Adopted,
}

/// How an adopted pull request is handled.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AdoptMode {
    /// Push to the PR's head branch and shepherd the adopted PR itself
    /// to merge. Requires write access to the head repository.
    Babysit,
    /// Work on a bot-owned branch and open a new PR that supersedes
    /// the original.
    Takeover,
}

/// Where an agent session lives: see `Ticket::session_pin`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct SessionPin {
    pub runtime: String,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// The role text a profile's session started with: later turns of the
    /// session get it again, whatever was edited since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// The resources, each at its version, a profile's session started with.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<PinnedResource>,
}

/// A resource at the version a session uses.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct PinnedResource {
    pub id: String,
    pub version: i64,
}

/// One issue being worked on: a GitHub issue of `repo`, or a Jira issue of
/// the project that `repo` belongs to.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Ticket {
    pub id: i64,
    pub repo: String,
    pub number: u64,
    /// The Jira key, such as `CAMEL-12345`, when the issue lives in Jira.
    #[serde(default)]
    pub key: Option<String>,
    pub title: String,
    /// The issue body when the ticket was prepared.
    #[serde(default)]
    pub body: String,
    pub origin: Origin,
    /// What the ticket does with its issue.
    #[serde(default)]
    pub goal: Goal,
    pub state: State,
    /// Why the ticket is blocked, or what it waits for.
    pub reason: Option<String>,
    pub branch: Option<String>,
    /// The branch this ticket's branch starts from and targets.
    pub base: Option<String>,
    /// The repository to push to when it differs from the project's fork,
    /// for example when adopting a fork PR with maintainer edits allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_to: Option<String>,
    /// The branch name on the remote for an adopted PR: the daemon pushes
    /// to this branch so the existing pull request receives the work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_ref: Option<String>,
    /// Another ticket's issue number when this branch is stacked on it.
    pub stacked_on: Option<u64>,
    pub worktree: Option<PathBuf>,
    /// The agent CLI session, resumed for every later step.
    pub session_id: Option<String>,
    /// The agent whose session `session_id` is. Empty for a session started
    /// before tickets could change agents: it is the project's configured one.
    #[serde(default)]
    pub session_agent: Option<String>,
    /// The runtime, account and model the session started with. A profile
    /// edited later does not move a session to another account, where the
    /// CLI could not find it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_pin: Option<Box<SessionPin>>,
    pub pr_number: Option<u64>,
    /// How an adopted PR is handled. Set only when `origin` is `Adopted`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopt_mode: Option<AdoptMode>,
    pub fix_rounds: u32,
    pub review_rounds: u32,
    /// Feedback handled so far: review and comment ids.
    pub handled_feedback: Vec<String>,
    /// Feedback the daemon reacted to, or tried to, so it reacts only once.
    #[serde(default)]
    pub reacted_feedback: Vec<String>,
    /// Feedback IDs from the last addressing transition that did not complete.
    /// When the same IDs are still pending, `poll_review` skips the
    /// transition to avoid flapping between AWAITING_REVIEW and
    /// ADDRESSING_REVIEW.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addressing_feedback: Vec<String>,
    /// When the ticket became blocked, as an RFC 3339 time.
    pub blocked_at: Option<String>,
    /// The state to return to when a human unblocks the ticket.
    #[serde(default)]
    pub blocked_from: Option<State>,
    /// The agent's latest summary of its work.
    #[serde(default)]
    pub summary: Option<String>,
    /// Whether the agent claims every requirement of the issue is met.
    #[serde(default)]
    pub complete: bool,
    /// Choices the agent made where the issue was silent, for the reviewer.
    #[serde(default)]
    pub assumptions: Vec<String>,
    #[serde(default)]
    pub self_reviewed: bool,
    /// Labels the daemon managed to add to the issue. Removing the blocked
    /// label resumes the ticket only when it is listed here.
    #[serde(default)]
    pub labels: Vec<String>,
    /// The fingerprint of the text the guard stopped the ticket on. A human
    /// who unblocks the ticket lets that text through.
    #[serde(default)]
    pub guard_rejected: Option<String>,
    /// Fingerprints of texts a human let through after the guard stopped them.
    #[serde(default)]
    pub guard_allowed: Vec<String>,
    /// The review round under way: the feedback being addressed and the
    /// agent's replies, kept until the change is pushed and answered.
    #[serde(default)]
    pub review: Option<ReviewRound>,
    /// The commit the branch had on `origin` when the agent last got it to
    /// change, while the daemon has not pushed since. A branch the agent
    /// rewrote, as by a rebase, replaces the one on `origin` only while
    /// `origin` is still there.
    #[serde(default)]
    pub lease: Option<String>,
    /// Who skipped the checks of the change being published, if anyone:
    /// the operator, from the `web` or the `command line`.
    #[serde(default)]
    pub checks_skipped_by: Option<String>,
    /// Turns the agent was given to rebase the branch onto a base that
    /// moved, since the branch was last pushed.
    #[serde(default)]
    pub rebase_turns: u32,
    /// Checks that failed once and passed when run again, since the branch
    /// was last published.
    #[serde(default)]
    pub flaky_checks: Vec<String>,
    /// The agent that gave a second opinion on checks the ticket's agent
    /// could not fix, since the fix budget was last reset.
    #[serde(default)]
    pub second_opinion: Option<String>,
    /// How far the checks of the branch's commit got, while they run: a
    /// restarted daemon resumes them rather than running them all again.
    #[serde(default)]
    pub checks: Option<Box<crate::checks::Progress>>,
    /// What belongs to the change and what does not; boxed, as every step
    /// moves the ticket around.
    #[serde(default)]
    pub scope: Box<Scope>,
}

/// The files of a ticket's change, as the agent reported them.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Scope {
    /// Files the agent said belong to the change: the files its pull
    /// request may add, change or delete.
    #[serde(default)]
    pub files: Vec<String>,
    /// Files the agent or Amaru left out of the change as unrelated, such
    /// as build output or scratch notes, so they are not asked about again.
    #[serde(default)]
    pub unrelated: Vec<String>,
    /// Turns the agent was given to keep unrelated files out of the branch,
    /// since the branch was last pushed.
    #[serde(default)]
    pub turns: u32,
}

/// Review feedback the agent is addressing, until it is pushed and answered.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReviewRound {
    pub feedback: Vec<Feedback>,
    /// The agent's answers to review threads, by feedback id.
    #[serde(default)]
    pub replies: Vec<Reply>,
    /// Choices the agent made in this round, for the reviewer.
    #[serde(default)]
    pub assumptions: Vec<String>,
}

impl Ticket {
    /// Whether the ticket takes a worker slot now: as its state says, and
    /// also while it checks but a failed check waits for the agent to fix it.
    pub fn needs_worker(&self) -> bool {
        self.state.needs_worker() || (self.state == State::Checking && self.fixing_checks())
    }

    /// Whether a check failed on the branch's commit and the agent has not
    /// finished a turn to fix it yet.
    pub fn fixing_checks(&self) -> bool {
        self.checks.as_ref().is_some_and(|c| c.failure.is_some())
    }

    pub fn new(id: i64, repo: String, number: u64, title: String, origin: Origin) -> Self {
        Self {
            id,
            repo,
            number,
            title,
            origin,
            ..Self::default()
        }
    }

    /// The git ref the ticket branch starts from and is compared with.
    pub fn base_ref(&self) -> Option<String> {
        let base = self.base.as_deref()?;
        Some(if self.stacked_on.is_some() {
            base.to_owned()
        } else {
            format!("upstream/{base}")
        })
    }

    /// `owner/name#42` or the Jira key, for logs and comments.
    pub fn reference(&self) -> String {
        self.key
            .clone()
            .unwrap_or_else(|| format!("{}#{}", self.repo, self.number))
    }

    /// What branch names and pull request titles start with: the issue
    /// number, or the Jira key.
    pub fn label(&self) -> String {
        self.key.clone().unwrap_or_else(|| self.number.to_string())
    }
}

/// A branch-friendly form of an issue title.
pub fn slug(title: &str) -> String {
    let words: Vec<String> = title
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    let mut slug = String::new();
    for word in words {
        if slug.len() + word.len() > 40 {
            break;
        }
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(&word);
    }
    if slug.is_empty() { "work".into() } else { slug }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_base_refs() {
        assert_eq!(
            slug("Fix: the *Safari* export button!"),
            "fix-the-safari-export-button"
        );
        assert_eq!(slug("???"), "work");
        let mut t = Ticket::new(1, "me/a".into(), 1, "t".into(), Origin::Manual);
        t.base = Some("main".into());
        assert_eq!(t.base_ref().as_deref(), Some("upstream/main"));
        t.stacked_on = Some(3);
        t.base = Some("amaru/3-x".into());
        assert_eq!(t.base_ref().as_deref(), Some("amaru/3-x"));
    }

    #[test]
    fn states_round_trip() {
        for state in State::ALL {
            assert_eq!(State::parse(state.as_str()), Some(state));
            let json = serde_json::to_string(&state).unwrap();
            assert_eq!(json, format!("\"{state}\""));
        }
    }

    #[test]
    fn awaiting_review_frees_the_slot() {
        assert!(!State::AwaitingReview.needs_slot());
        assert!(!State::Blocked.needs_slot());
        assert!(!State::Waiting.needs_slot());
        assert!(!State::Waiting.is_terminal());
        assert!(State::Implementing.needs_slot());
        assert!(State::Done.is_terminal());
        assert!(!State::Blocked.is_terminal());
    }

    #[test]
    fn checks_free_the_slot_until_the_agent_fixes_one() {
        assert!(State::Checking.needs_slot());
        assert!(!State::Checking.needs_worker());
        assert!(State::Implementing.needs_worker());
        assert!(!State::AwaitingReview.needs_worker());
        let mut ticket = Ticket {
            state: State::Checking,
            ..Ticket::default()
        };
        assert!(!ticket.needs_worker());
        let mut progress = crate::checks::Progress::new("abc");
        progress.failure = Some(crate::checks::Failure::default());
        ticket.checks = Some(Box::new(progress));
        assert!(ticket.needs_worker());
    }
}
