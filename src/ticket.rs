//! Tickets and their lifecycle states.

use crate::{
    contract::Reply,
    forge::{Feedback, IssueProvider},
    settings::{Level, ProjectSettings, ReviewBy},
};
pub use amaru_forge::{IssueRef, Kind};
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
    /// Triaging the effort and, when it is wanted, writing a plan before the
    /// implementation starts.
    Planning,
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
    pub const ALL: [Self; 14] = [
        Self::Queued,
        Self::Waiting,
        Self::Preparing,
        Self::Analyzing,
        Self::Planning,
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
    /// slot or not (see [`State::needs_worker`] and
    /// [`ProjectSettings::ticket_uses_worker`]).
    pub const fn needs_slot(self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::Preparing
                | Self::Analyzing
                | Self::Planning
                | Self::Implementing
                | Self::Checking
                | Self::SelfReview
                | Self::Publishing
                | Self::AddressingReview
        )
    }

    /// The ticket takes a worker slot in this state, whatever its project.
    /// `CHECKING` is left out because it depends on the project: it takes a
    /// slot when a local check runs, so that a heavy build cannot run once
    /// per ticket at the same time, but not when every check is remote,
    /// since waiting on CI costs this machine nothing; a failed check takes
    /// one for the agent's fix either way. See
    /// [`ProjectSettings::ticket_uses_worker`].
    pub const fn needs_worker(self) -> bool {
        self.needs_slot() && !matches!(self, Self::Checking)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "QUEUED",
            Self::Waiting => "WAITING",
            Self::Preparing => "PREPARING",
            Self::Analyzing => "ANALYZING",
            Self::Planning => "PLANNING",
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

/// What a ticket does with its issue or pull request.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Goal {
    /// Implement it and open a pull request.
    #[default]
    Implement,
    /// Analyze it and post the analysis as a comment.
    Analyze,
    /// Review the pull request it is, and post the review there.
    Review,
    /// Put the change of the merged pull request it is on another branch too, and
    /// open a pull request there.
    Backport,
}

impl Goal {
    /// How the ticket JSON names it (the tag of [`TicketData`]), for messages
    /// and event payloads.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Implement => "implement",
            Self::Analyze => "analyze",
            Self::Review => "review",
            Self::Backport => "backport",
        }
    }

    /// Whether the ticket has a branch of its own and an agent that answers for
    /// the code on it.
    pub const fn writes_code(self) -> bool {
        matches!(self, Self::Implement | Self::Backport)
    }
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

/// Whose move a ticket is: see [`Ticket::waiting_on`]. Computed for the
/// page, never stored.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WaitingOn {
    /// The user: a request of its workflow run is open, or its pull request
    /// waits for their review (inside the fork, or in a project whose
    /// `review.by` is `me`).
    You,
    /// Someone else reviews its pull request.
    Others,
}

impl WaitingOn {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::You => "you",
            Self::Others => "others",
        }
    }
}

/// What a ticket's kind says in a project: the kind its dependencies have,
/// and how its issues are named and reached. A fork issue's are on the fork;
/// every other ticket's go through the project's tracker.
pub trait KindIn {
    /// The kind of the issues a ticket of this kind depends on and stacks
    /// on: a fork issue's `Depends on #N` names another fork issue, every
    /// other ticket's names an issue of the project's tracker.
    fn siblings(&self, project: &ProjectSettings) -> Kind;

    /// The issue `number` of this kind, as its tracker knows it: see
    /// [`ProjectSettings::issue_ref`] for the project's own.
    fn issue_ref(&self, project: &ProjectSettings, number: u64) -> IssueRef;

    /// How people name the issue `number` of this kind: see
    /// [`ProjectSettings::issue_name`] for the project's own.
    fn issue_name(&self, project: &ProjectSettings, number: u64) -> String;
}

impl KindIn for Kind {
    fn siblings(&self, project: &ProjectSettings) -> Kind {
        match self {
            Self::Fork(_) => self.clone(),
            _ => project.provider().kind(),
        }
    }

    fn issue_ref(&self, project: &ProjectSettings, number: u64) -> IssueRef {
        match self {
            Self::Fork(repo) => IssueRef::Fork {
                repo: repo.clone(),
                number,
            },
            _ => project.issue_ref(number),
        }
    }

    fn issue_name(&self, project: &ProjectSettings, number: u64) -> String {
        match self {
            Self::Fork(repo) => format!("{repo}#{number}"),
            _ => project.issue_name(number),
        }
    }
}

/// What a ticket works on, with the identifier its tracker knows it by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    Issue(IssueRef),
    /// A pull request of the ticket's repository.
    PullRequest(u64),
    /// A merged pull request of the ticket's repository, and the branch to put it
    /// on.
    Backport {
        number: u64,
        onto: String,
    },
    /// A failed CI run that no issue reports.
    Build {
        run: u64,
        url: String,
    },
    /// A discussion, by its number in the discussions of the ticket's
    /// repository: no forge item has that number, so it has no link.
    Discussion(u64),
}

impl Subject {
    /// How logs and the page name it: `owner/name#42`, or the Jira key.
    /// `repo` is the ticket's repository.
    pub fn display(&self, repo: &str) -> String {
        match self {
            Self::Issue(IssueRef::GitHub(n)) | Self::PullRequest(n) => format!("{repo}#{n}"),
            Self::Issue(IssueRef::Jira(key)) => key.clone(),
            Self::Issue(IssueRef::External { repo, number } | IssueRef::Fork { repo, number }) => {
                format!("{repo}#{number}")
            }
            Self::Backport { number, onto } => format!("{repo}#{number} (backport to {onto})"),
            Self::Build { run, .. } => format!("{repo} CI run {run}"),
            Self::Discussion(n) => format!("{repo} ~ {n}"),
        }
    }

    /// How prompts and pull requests name it from inside the ticket's
    /// repository: `#42`, the Jira key, or `owner/name#42`.
    pub fn short(&self) -> String {
        match self {
            Self::Issue(IssueRef::GitHub(n))
            | Self::PullRequest(n)
            | Self::Backport { number: n, .. } => format!("#{n}"),
            Self::Issue(IssueRef::Jira(key)) => key.clone(),
            Self::Issue(IssueRef::External { repo, number } | IssueRef::Fork { repo, number }) => {
                format!("{repo}#{number}")
            }
            Self::Build { run, .. } => format!("CI run {run}"),
            Self::Discussion(n) => format!("~{n}"),
        }
    }

    /// What prompts call the work, before the repository's name: `issue #42`,
    /// `failed CI run 1234`, or `discussion ~3`.
    pub fn noun(&self) -> String {
        match self {
            Self::Backport { number, onto } => {
                format!("the backport of pull request #{number} to `{onto}`")
            }
            Self::PullRequest(n) => format!("pull request #{n}"),
            Self::Build { run, .. } => format!("failed CI run {run}"),
            Self::Discussion(n) => format!("discussion ~{n}"),
            _ => format!("issue {}", self.short()),
        }
    }

    /// Its web page, on the GitHub instance at `web` (`https://github.com`).
    /// An issue with a key has one only when the project's `provider` knows
    /// where: not when the project left that tracker.
    pub fn link(
        &self,
        repo: &str,
        provider: Option<&dyn IssueProvider>,
        web: &str,
    ) -> Option<String> {
        Some(match self {
            Self::Issue(IssueRef::GitHub(n)) => format!("{web}/{repo}/issues/{n}"),
            Self::PullRequest(n) | Self::Backport { number: n, .. } => {
                format!("{web}/{repo}/pull/{n}")
            }
            Self::Issue(IssueRef::Jira(key)) => provider?.page(key)?,
            Self::Issue(IssueRef::External { repo, number } | IssueRef::Fork { repo, number }) => {
                format!("{web}/{repo}/issues/{number}")
            }
            Self::Build { url, .. } => url.clone(),
            Self::Discussion(_) => return None,
        })
    }

    /// How a pull request body links it: [`Subject::short`], as a Markdown
    /// link for what GitHub does not link by itself: a Jira key or a CI run. A
    /// backport says to where.
    pub fn markdown(&self, provider: Option<&dyn IssueProvider>) -> String {
        match self {
            Self::Issue(IssueRef::Jira(key)) => provider
                .and_then(|p| p.page(key))
                .map_or_else(|| key.clone(), |page| format!("[{key}]({page})")),
            Self::Backport { number, onto } => format!("#{number} to `{onto}`"),
            Self::Build { url, .. } => format!("[{}]({url})", self.short()),
            _ => self.short(),
        }
    }

    /// The Jira key: commit subjects and pull request titles start with it.
    fn jira_key(&self) -> Option<&str> {
        match self {
            Self::Issue(IssueRef::Jira(key)) => Some(key),
            _ => None,
        }
    }

    /// The title of its pull request, from its own `title`: a Jira issue's
    /// starts with its key, as projects such as Apache Camel require, and that of
    /// a backport with the branch, which tells it from the pull request it repeats.
    pub fn pr_title(&self, title: &str) -> String {
        if let Self::Backport { onto, .. } = self {
            return format!("[{onto}] {title}");
        }
        match self.jira_key() {
            Some(key) if !title.starts_with(key) => format!("{key}: {title}"),
            _ => title.to_owned(),
        }
    }

    /// What its tracker asks of commit messages, for prompts.
    pub fn commit_rule(&self) -> Option<String> {
        self.jira_key().map(|key| {
            format!(
                "The issue is {key} in Jira. Start the subject of every commit message with `{key}: `, as the project requires."
            )
        })
    }

    /// Whether the ticket takes over its issue's title and body on every turn
    /// that prepares the issue's context, as Jira's do. That also replaces the
    /// body that an older version of Amaru stored, which held the comments.
    pub fn follows_issue_text(&self) -> bool {
        self.jira_key().is_some()
    }

    /// The other repository whose issue or pull request the ticket works on,
    /// for a `tickets_from` project: the project tests it or implements it.
    pub fn external_repo(&self) -> Option<&str> {
        match self {
            Self::Issue(IssueRef::External { repo, .. }) => Some(repo),
            _ => None,
        }
    }

    /// The word a pull request body puts before the link; `tests` when the
    /// pull request holds the tests for another repository's item. `Closes`
    /// closes a GitHub issue on merge, of the same repository or, as
    /// `owner/name#N`, of another one; the others close nothing. A fork
    /// issue's pull requests never use it: the fork pull request says
    /// `Refs`, the upstream one fixes the upstream issue.
    pub const fn closing_word(&self, complete: bool, tests: bool) -> &'static str {
        match (self, complete) {
            (Self::Issue(IssueRef::External { .. }), _) if tests => "Tests for",
            (Self::Issue(IssueRef::GitHub(_) | IssueRef::External { .. }), true) => "Closes",
            (Self::Issue(IssueRef::Jira(_)) | Self::Build { .. }, true) => "Fixes",
            (Self::Backport { .. }, _) => "Backport of",
            _ => "Part of",
        }
    }
}

/// The failed build of a ticket that is about one ([`Kind::Build`]).
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct BuildData {
    /// The id and the name of its CI workflow.
    pub workflow: u64,
    pub name: String,
    pub commit: String,
    /// The page of the CI run.
    pub url: String,
    /// The issue that reports it, once the ticket's workflow opened one.
    #[serde(default)]
    pub issue: Option<u64>,
    /// It passed after all, on its second try or in a newer run.
    #[serde(default)]
    pub passed: bool,
    /// The base branch moved on to the commit whose logs the ticket has: the
    /// worktree follows before an agent reads them.
    #[serde(default)]
    pub moved: bool,
}

/// A pull request, with the repository it is in: see [`Ticket::pr`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrRef {
    pub repo: String,
    pub number: u64,
}

/// The issue or pull request a ticket is about on the forge, with the
/// repository to call for it: see [`Ticket::forge_item`]. For a Jira or a
/// `tickets_from` ticket the repository is the project's, and the ticket
/// source (`Trackers`) sends the call to the tracker that holds the item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgeItem {
    pub repo: String,
    pub number: u64,
    /// The item is a pull request ([`Ticket::on_pull`]), which is on GitHub
    /// whatever tracker holds the project's issues (`Services::items`).
    pub pull: bool,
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

/// Who decided a ticket's effort level.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EffortSource {
    /// The project's default, with nothing else set.
    #[default]
    Default,
    /// A person, at claim or from the web page. Their level is final.
    User,
    /// The triage agent (#29).
    Triage,
    /// A rule, such as a risky path (#30).
    Rules,
    /// A ticket that raised its own effort after struggling (#31).
    Escalated,
}

/// A ticket's effort level and why it has it.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Effort {
    pub level: Level,
    /// Whether the ticket plans before implementing; `None` until assessed (#29).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_needed: Option<bool>,
    #[serde(default)]
    pub source: EffortSource,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    /// The levels the ticket already left behind as it escalated (#31).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub escalations: Vec<Level>,
    /// What the adaptive self review decided about the change (#30): the level
    /// it reviewed at, its reasons, and whether it skipped the review as
    /// trivial. `None` until the review step assesses the diff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewEffort>,
}

/// What the adaptive self review (#30) made of the actual change: the level it
/// reviewed at (or would have), the reasons behind it, and whether it skipped
/// the review as a trivial change.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReviewEffort {
    pub level: Level,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
}

/// A branch name a ticket rarely holds (`Ticket::retarget_pending`), kept
/// boxed there: every future that holds a ticket pays for its size. Stored as
/// a plain string.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct BranchName(pub String);

impl BranchName {
    /// The branch, boxed for a ticket field.
    pub fn boxed(name: impl Into<String>) -> Box<Self> {
        Box::new(Self(name.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The merged branch a ticket still owes the forge a delete for
/// (`Ticket::branch_to_delete`). Boxed there, like [`BranchName`].
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct BranchToDelete {
    pub branch: String,
    /// The head commit of the pull request when it merged. The branch is
    /// deleted only while it still points there: a commit that landed on it
    /// since (a stacked pull request merged into it, a push during the wait)
    /// is not in the base, and deleting the branch would lose it.
    pub head: String,
    /// The delete attempts that failed so far; see `branch::MAX_ATTEMPTS`.
    #[serde(default)]
    pub failures: u8,
}

/// Goal-specific payload, stored as the `data` sub-key in the ticket JSON.
/// It keeps the fields that only one goal uses out of the flat [`Ticket`]
/// struct, and leaves room for a later goal to add its own variant without
/// crowding the flat struct.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "goal", rename_all = "snake_case")]
pub enum TicketData {
    /// Boxed: a ticket on the stack, or in a future, pays for its size.
    Implement(Box<ImplementationData>),
    Analyze,
    /// Boxed as `Implement` is.
    Review(Box<ReviewData>),
    Backport,
}

impl Default for TicketData {
    fn default() -> Self {
        Self::Implement(Box::default())
    }
}

/// Fields that only a `Goal::Implement` ticket uses.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ImplementationData {
    /// The summary of the whole change, which the pull request's description
    /// shows: from the last turn that described the change (an implement turn,
    /// a review round, guidance, a workflow step that changed the branch), and
    /// not from one that only fixed the checks. `None` on tickets from before
    /// it was kept, which show `Ticket::summary`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub described: Option<String>,
    /// How an adopted PR is handled: chosen by a person when they claim,
    /// or when the ticket asks them to (`awaiting_mode`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopt_mode: Option<AdoptMode>,
    /// The pull request a person must choose babysit or takeover for
    /// before the ticket can go on. The ticket is blocked meanwhile, and
    /// claiming it again with a mode settles the choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaiting_mode: Option<u64>,
    /// The pull request that `awaiting_mode` named when a person chose
    /// `adopt_mode`: the choice holds for no other one. None when the mode came
    /// with the claim, before the ticket asked: that one is for whichever pull
    /// request addresses the issue. Cleared when the ticket adopts it. It stays
    /// when that one is closed and the ticket does the work itself, so that a
    /// later try asks about any other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_for: Option<u64>,
    /// The pull request a takeover continues, which its own pull request
    /// supersedes. [`Ticket::pr`] names the new pull request once it is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<u64>,
    /// The failed build, for a ticket about one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<Box<BuildData>>,
    /// Work on the fork first and be promoted upstream: set when the ticket is
    /// claimed and fixed once its workflow starts, so neither a settings change
    /// nor the page moves a ticket halfway through.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fork_first: bool,
    /// Set from the first Promote attempt; each field is saved as soon as
    /// the forge call that makes it returns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promotion: Option<Box<Promotion>>,
    /// The review ticket whose pull request this ticket adopted: a person
    /// adopted a pull request that Amaru was reviewing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_review: Option<i64>,
}

/// How far promoting a fork-first ticket's work upstream got: see
/// `Job::promote_step`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Promotion {
    /// The pull request inside the fork that the upstream one replaces.
    pub fork_pr: u64,
    /// The upstream issue created for a ticket from a fork issue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_issue: Option<u64>,
    /// The upstream pull request, once open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_pr: Option<u64>,
    /// Whether the fork pull request was closed.
    #[serde(default)]
    pub fork_pr_closed: bool,
    /// Why closing it failed, once it did: said only the first time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_close_error: Option<String>,
    /// Whether the upstream issue was told about the upstream pull request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub announced: bool,
}

/// Fields that only a `Goal::Review` ticket uses.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReviewData {
    /// Who opened the pull request, as it was claimed. None before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The ticket that adopted the pull request; the review ended then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopted_in: Option<i64>,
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

/// The integration branch a ticket stacked on several parents sits on.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Integration {
    /// The integration commit: the project's base with each parent merged in.
    pub tip: String,
    /// The parents merged into it, by issue number, in order.
    pub parents: Vec<u64>,
    /// Failed attempts to delete it once the ticket ended; later polls try
    /// again up to `lifecycle::stack::MAX_DELETE_ATTEMPTS` in all
    /// (`lifecycle::delete_owed_integrations`).
    #[serde(default)]
    pub failures: u8,
}

/// Parents of a stacked ticket that could not be merged together.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct StackConflict {
    /// The two parents that conflict, by issue number, or the one parent that
    /// conflicts with the project's base.
    pub parents: Vec<u64>,
    /// Every parent's tip when the merge failed, in `stacked_on` order.
    pub tips: Vec<String>,
}

/// What a ticket on an integration branch keeps of its issue and its pull
/// request. Boxed in the ticket, which is large enough that each field it
/// holds inline weighs on the stack of its decoding.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Integrating {
    /// The issue's dependencies as last read, in order, those without a
    /// pull request yet included. The parents follow them (see
    /// `Job::follow_dependencies`). None when they are not followed: a
    /// ticket on one parent or none, or one that left its integration
    /// branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependencies: Option<Vec<u64>>,
    /// Where the pull request points; see [`PrTarget`].
    #[serde(default, skip_serializing_if = "PrTarget::is_stack")]
    pub pr_target: PrTarget,
}

/// Where a stacked ticket's pull request points, chosen when it is opened.
/// Not `Copy`, so that serde's `skip_serializing_if` may take it by reference.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PrTarget {
    /// The branch the ticket sits on: its parent's, or its integration
    /// branch, so that the diff shows only the ticket's own commits. The
    /// project's base for an unstacked ticket or a fork project.
    #[default]
    Stack,
    /// The project's base, for good: a ticket on an integration branch with
    /// no commit of its own when its pull request was opened, which GitHub
    /// would refuse against the integration branch. Later commits do not
    /// move it.
    Base,
}

impl PrTarget {
    fn is_stack(&self) -> bool {
        *self == Self::Stack
    }
}

/// `stacked_on` as stored: an array, or one number or null on rows saved
/// before a ticket could stack on several parents.
fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(u64),
        Many(Vec<u64>),
    }
    Ok(match Option::<OneOrMany>::deserialize(d)? {
        None => Vec::new(),
        Some(OneOrMany::One(n)) => vec![n],
        Some(OneOrMany::Many(v)) => v,
    })
}

/// One piece of work in `repo`: on an issue or an adopted pull request; see
/// [`Ticket::subject`].
///
/// Every `Option` field is `#[serde(default)]`: a missing one reads as None
/// either way, and the default keeps the derived `Deserialize` within
/// clippy's stack frame limit, which a field without it uses up faster.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Ticket {
    pub id: i64,
    /// The version of the stored row this copy was read at or last saved
    /// as; kept in its own column, not in the ticket's JSON.
    #[serde(skip)]
    pub version: i64,
    pub repo: String,
    /// The number of what `kind` says: a GitHub issue or pull request, the
    /// number part of a Jira key, or an issue of another repository. Never
    /// compare it with [`Ticket::pr`] without the kind, and reach its item on
    /// the forge through [`Ticket::forge_item`].
    pub number: u64,
    #[serde(default)]
    pub kind: Kind,
    /// The Jira key, such as `CAMEL-12345`, when the issue lives in Jira.
    #[serde(default)]
    pub key: Option<String>,
    pub title: String,
    /// The issue body when the ticket was prepared.
    #[serde(default)]
    pub body: String,
    pub origin: Origin,
    pub state: State,
    /// Why the ticket is blocked, or what it waits for.
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    /// The branch this ticket's branch starts from and targets.
    #[serde(default)]
    pub base: Option<String>,
    /// The repository the adopted pull request's branch is on, when it differs
    /// from the project's fork, for example when adopting a fork PR with
    /// maintainer edits allowed. The upstream repository here means "push to
    /// the upstream, no fork" (a maintainer's PR on the upstream branch);
    /// `Job::target()` reads it as `fork: None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_to: Option<String>,
    /// The branch name on the remote for an adopted PR: the daemon pushes
    /// to this branch so the existing pull request receives the work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_ref: Option<String>,
    /// The issue numbers of the tickets this branch is stacked on, in the
    /// order of the dependencies: one parent, whose branch is `base`, or
    /// several, merged into the integration branch that is `base` then
    /// (see [`Ticket::on_integration`]), which then follow the issue's
    /// dependencies as they change (`dependencies`). Empty when not stacked.
    /// Rows saved when it held one number, or null, still load.
    #[serde(default, deserialize_with = "one_or_many")]
    pub stacked_on: Vec<u64>,
    /// The branches of the tickets in `stacked_on`, in the same order: the
    /// branch names the very ticket stacked on, which a DONE sibling for the
    /// same issue does not (see `Store::merged_parent`). Empty on rows saved
    /// before it existed; [`Ticket::parent_branches`] then reads `base`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stacked_branches: Vec<String>,
    /// For a ticket on an integration branch: the dependencies it follows
    /// and where its pull request points (see [`Integrating`]). None for
    /// any other ticket, and on rows saved before it existed. Read it with
    /// [`Ticket::dependencies`] and [`Ticket::pr_on_base`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrating: Option<Box<Integrating>>,
    /// For a ticket stacked on several parents: the integration commit its
    /// branch sits on, and the parents it was built from. The old tip is the
    /// fork point of the `--onto` rebase after a rebuild.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration: Option<Box<Integration>>,
    /// Parents whose branches could not be merged into the integration
    /// branch, and their tips then: the ticket waits (before it has a
    /// worktree) or keeps its pull request as it is until one of them moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_conflict: Option<Box<StackConflict>>,
    /// For a stacked ticket whose last parent merged: the fork point its own
    /// work sits on, so `freshen` rebases `--onto` the base from there and does
    /// not replay the parents' commits (squash and rebase merges give them new
    /// ids). Also set when the integration branch is rebuilt, to its old tip,
    /// and when the base of an adopted pull request changes, to where the
    /// branch left the old one. Cleared once the branch is rebased onto the
    /// base, or no longer contains it, and before any rebase once the base
    /// contains it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_point: Option<String>,
    /// The base commit a rebase was last given up on: for a stacked ticket
    /// the parent's tip or the integration commit, otherwise the project
    /// base. A stacked ticket is not republished for maintenance again while
    /// the base still points here (the rebase would only conflict the same
    /// way); it waits for a parent to move past it, and a merge conflict
    /// GitHub reports meanwhile starts no round. On any other ticket, a review
    /// round that only asks for a rebase stops on it
    /// (`Job::require_rebase_left`). Cleared once the branch sits on its
    /// base, when the pull request moves to another base, and by `unblock`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebase_given_up_at: Option<Box<str>>,
    /// The branch still to be deleted from the repository it was pushed to,
    /// once the pull request merged (`delete_merged_branches`). Set while
    /// another ticket still needs it (`Store::branch_in_use`), such as a
    /// stacked one whose pull request still targets it, or after a failed
    /// attempt that will be retried: a later poll deletes it then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_to_delete: Option<Box<BranchToDelete>>,
    /// Boxed, like `branch_to_delete`: rarely set, and every future that
    /// holds a ticket pays for its size.
    /// For a ticket retargeted off a merged parent: the parent's branch,
    /// which its pull request still targets on the forge until the forge
    /// accepts the new base. That branch must stay on the remote meanwhile:
    /// deleting it would close the pull request. Cleared once the retarget
    /// is accepted; `poll_review` retries it until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retarget_pending: Option<Box<BranchName>>,
    #[serde(default)]
    pub worktree: Option<PathBuf>,
    /// The agent CLI session, resumed for every later step.
    #[serde(default)]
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
    /// The number of the ticket's pull request, once it has one. Private,
    /// so that readers go through [`Ticket::pr`], which says which
    /// repository it is in.
    #[serde(default)]
    pr_number: Option<u64>,
    /// The goal-specific payload: the fields only this ticket's goal uses.
    #[serde(default)]
    pub data: TicketData,
    /// The agent's check-fix rounds since the budget was last reset. A
    /// per-ticket budget every goal shares, not implementation data: the
    /// workflow `run_checks` action stops at `max_fix_rounds` whatever the
    /// goal, so it stays a flat field.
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
    /// What a wait for reviewers to finish commenting (`review.quiet_period`)
    /// needs: the wait itself, and what the polls saw that is not new. Boxed:
    /// most tickets have none of it.
    #[serde(default, skip_serializing_if = "ReviewQuiet::is_empty")]
    pub review_quiet: Box<ReviewQuiet>,
    /// Line comments the agent left unanswered in a round while
    /// `review.resolve_threads` is on: offered once more, then handled.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unanswered_feedback: Vec<String>,
    /// What the reviewers decided about the pull request, as the last poll read
    /// it. [`Ticket::review_decision`] says whether it still means something.
    /// `None` until one approves or asks for changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ReviewDecision>,
    /// When the ticket became blocked, as an RFC 3339 time.
    #[serde(default)]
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
    /// The workflow run in which an agent last said that part of the issue is
    /// left out, until one says that the rest is done. A step of that run
    /// that says nothing about it does not make the work complete.
    #[serde(default)]
    pub partial_in: Option<i64>,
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
    /// The reviewer's feedback the guard stopped the ticket on, for a person to
    /// read and decide: unblocking the ticket gives it to the agent, guidance
    /// takes its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_held: Option<Box<crate::forge::Feedback>>,
    /// Fingerprints of texts a human let through after the guard stopped them.
    #[serde(default)]
    pub guard_allowed: Vec<String>,
    /// Fingerprints of texts the guard passed, so that an unchanged comment
    /// is not checked again on every turn. The most recent ones only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guard_passed: Vec<String>,
    /// The review round under way: the feedback being addressed and the
    /// agent's replies, kept until the change is pushed and answered.
    #[serde(default)]
    pub review: Option<Box<ReviewRound>>,
    /// The commit the branch had on `origin` when the agent last got it to
    /// change, while the daemon has not pushed since. A branch the agent
    /// rewrote, as by a rebase, replaces the one on `origin` only while
    /// `origin` is still there.
    #[serde(default)]
    pub lease: Option<String>,
    /// The commit `origin` had on the branch when the daemon last pushed or
    /// took it in: commits on `origin` past it were pushed by someone else —
    /// the pull request's author, or the owner pushing to the branch. The
    /// daemon takes them into the worktree before it pushes its own, so it
    /// never overwrites them. `None` on a ticket from before this was kept.
    #[serde(default)]
    pub remote_seen: Option<String>,
    /// Commits someone else pushed to the branch that the daemon took in
    /// cleanly since the agent's last turn, as `<short-sha> <subject>` lines
    /// (the subject only when the prompt guard let it through). The next agent
    /// prompt names them so the agent knows its work now builds on them, then
    /// clears the list.
    #[serde(default)]
    pub taken_in: Vec<String>,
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
    /// How much effort the ticket is worth, and why. Absent until a person
    /// or the daemon sets it; the project's default stands in meanwhile.
    /// Boxed, as every step moves the ticket around.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Box<Effort>>,
    /// How far the checks of the branch's commit got: a restarted daemon
    /// resumes them, and a round that ends on the same commit does not run
    /// again the ones that passed.
    #[serde(default)]
    pub checks: Option<Box<crate::checks::Progress>>,
    /// The agent changed the branch inside a workflow's self review or
    /// publish step, and the checks have not passed since: the step runs them
    /// before it goes on, also after a pause or a restart.
    #[serde(default)]
    pub recheck: Owed,
    /// The branch this one is stacked on moved or merged while a workflow
    /// waits for the review: its review step rebases and pushes this branch
    /// before it waits again.
    #[serde(default)]
    pub refresh: Owed,
    /// What belongs to the change and what does not; boxed, as every step
    /// moves the ticket around.
    #[serde(default)]
    pub scope: Box<Scope>,
    /// The remote host this ticket runs on: read it with [`Ticket::host`].
    /// Stored in the ticket's JSON, so there is no migration, but read back
    /// by the store with [`TicketHost`], not by the derived `Deserialize`.
    /// `Ticket` and its `Deserialize` are at clippy's `large_stack_frames`
    /// limit: another field in that `Deserialize` takes it over whatever its
    /// type, and every byte of `Ticket` counts many times in the frames that
    /// hold one (boxed here, and `rebase_given_up_at` is a `Box<str>` to make
    /// room for the box).
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub host: Option<Box<HostName>>,
}

/// A remote host's name, boxed in [`Ticket`].
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct HostName(pub String);

/// The part of a stored ticket that [`Ticket`]'s derived `Deserialize`
/// leaves out: see `Ticket::host`.
#[derive(Deserialize)]
pub struct TicketHost {
    #[serde(default)]
    pub host: Option<String>,
}

/// Whether a workflow step still has work of the daemon's own to do, which a
/// pause or a restart must not lose.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Owed {
    #[default]
    NotNeeded,
    Due,
}

impl Owed {
    pub const fn is_due(self) -> bool {
        matches!(self, Self::Due)
    }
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

/// What the reviewers of a pull request say of it together.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Decided {
    /// No reviewer approved it or asked for changes.
    #[default]
    Waiting,
    /// At least one approves it and none asks for changes.
    Approved,
    ChangesRequested,
}

impl Decided {
    pub const ALL: [Self; 3] = [Self::Waiting, Self::Approved, Self::ChangesRequested];

    /// The name the ticket's JSON and the API use.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Approved => "approved",
            Self::ChangesRequested => "changes_requested",
        }
    }
}

/// A review round that waits for reviewers to finish commenting: it starts
/// once none wrote anything new for `review.quiet_period`, and an hour after
/// `since` at the latest. The times are when the daemon first saw the items.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReviewWait {
    /// When the first item it waits on was seen.
    pub since: chrono::DateTime<chrono::Utc>,
    /// When the newest one was seen.
    pub last: chrono::DateTime<chrono::Utc>,
    /// The ids of the items seen and still pending, so that each moves `last`
    /// once.
    pub seen: Vec<String>,
}

/// What a wait for reviewers to finish commenting (`review.quiet_period`)
/// keeps on the ticket, so that a restart keeps it. A ticket that reviews
/// someone's pull request keeps here its wait for the author to stop answering
/// and pushing (`pr_review.quiet_period`), and in `offered` the author's
/// answers that a round was for or read.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReviewQuiet {
    /// The review round that waits, while the ticket waits for review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<ReviewWait>,
    /// How many reviews of reviewers approve or ask for changes, and are not
    /// dismissed, as the last poll read them: one more ends a wait for
    /// reviewers, also when it came in the same poll as the comments. `None`
    /// until a poll reads them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdicts: Option<usize>,
    /// The feedback ids a review round already had: a wait for reviewers does
    /// not take them for newly written when they are pending again, after an
    /// unblock or when they are offered again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offered: Vec<String>,
}

impl ReviewQuiet {
    const fn is_empty(&self) -> bool {
        self.wait.is_none() && self.verdicts.is_none() && self.offered.is_empty()
    }
}

/// The decision of the reviewers, for people: it changes nothing in what the
/// ticket does.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReviewDecision {
    pub verdict: Decided,
    /// Every approval is of an older commit than the newest one.
    #[serde(default)]
    pub outdated: bool,
}

impl fmt::Display for ReviewDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match (self.verdict, self.outdated) {
            (Decided::Waiting, _) => "waiting for review",
            (Decided::Approved, false) => "approved",
            (Decided::Approved, true) => "approved at an older commit",
            (Decided::ChangesRequested, _) => "changes requested",
        })
    }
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
    /// What the round did, in the words of its review turn (or of guidance
    /// that changed the branch during it): `Ticket::summary` is overwritten
    /// by every later turn, such as a check fix before the push.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The commit the branch was on when the round started, so that a turn
    /// that runs again after an interruption still sees the commits it made
    /// the first time. `None` on a round from before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
}

impl Ticket {
    /// Remember that a review round had `feedback`: a wait for reviewers does
    /// not take it for newly written when it is pending again.
    pub fn offer(&mut self, feedback: &[Feedback]) {
        for item in feedback {
            if !self.review_quiet.offered.contains(&item.id) {
                self.review_quiet.offered.push(item.id.clone());
            }
        }
    }

    /// Make `number` the pull request the ticket works on. What the reviewers
    /// decided was about the one before, such as the original of a takeover: another
    /// one waits for a review of its own.
    pub fn work_on_pull(&mut self, number: u64) {
        if self.pr_number != Some(number) {
            self.decision = None;
        }
        self.pr_number = Some(number);
    }

    /// Take from the ticket the pull request a person closed, with the review
    /// round on it and what its reviewers decided: the next one gets no replies
    /// to it, and waits for a review of its own.
    pub fn leave_pull(&mut self) {
        self.pr_number = None;
        self.review = None;
        self.decision = None;
    }

    /// Leave a pull request that closed without merging, to start over: as
    /// [`Self::leave_pull`], and a promoted ticket goes back inside the fork.
    /// Its promotion keeps only the upstream issue it created, so the next
    /// pull request opens in the fork and waits for Promote and an approval
    /// again, and the next promotion closes the new fork pull request.
    pub fn leave_closed_pull(&mut self) {
        self.leave_pull();
        if let TicketData::Implement(d) = &mut self.data
            && let Some(p) = d.promotion.as_deref().filter(|p| p.upstream_pr.is_some())
        {
            d.promotion = p.upstream_issue.map(|issue| {
                Box::new(Promotion {
                    fork_pr: p.fork_pr,
                    upstream_issue: Some(issue),
                    ..Promotion::default()
                })
            });
        }
    }

    /// Forget the text the guard stopped the ticket on, without letting it
    /// through: a later stop is not about it, and it is screened again.
    pub fn forget_rejected(&mut self) {
        self.guard_rejected = None;
        self.guard_held = None;
    }

    /// The remote host this ticket runs on, by name; `None` for a local
    /// ticket.
    pub fn host(&self) -> Option<&str> {
        self.host.as_deref().map(|h| h.0.as_str())
    }

    /// Run the ticket on `host`, or here with `None`.
    pub fn set_host(&mut self, host: Option<&str>) {
        self.host = host.map(|h| Box::new(HostName(h.to_owned())));
    }

    /// Whether a check failed on the branch's commit and the agent has not
    /// finished a turn to fix it yet.
    pub fn fixing_checks(&self) -> bool {
        self.checks.as_ref().is_some_and(|c| c.failure.is_some())
    }

    /// What the reviewers decided, while the ticket works on a pull request that
    /// is open. `db::page` filters by the same rule.
    pub fn review_decision(&self) -> Option<ReviewDecision> {
        let open = self.pr_number.is_some() && !self.state.is_terminal();
        (open && self.goal().writes_code()).then(|| self.decision.unwrap_or_default())
    }

    /// The implementation payload, when this is an implementation ticket.
    pub fn impl_data(&self) -> Option<&ImplementationData> {
        match &self.data {
            TicketData::Implement(d) => Some(d),
            _ => None,
        }
    }

    /// The implementation payload to change, when this is an implementation
    /// ticket.
    pub fn impl_data_mut(&mut self) -> Option<&mut ImplementationData> {
        match &mut self.data {
            TicketData::Implement(d) => Some(d),
            _ => None,
        }
    }

    /// The failed build the ticket is about ([`Kind::Build`]).
    pub fn build(&self) -> Option<&BuildData> {
        self.impl_data()?.build.as_deref()
    }

    /// The failed build the ticket is about, to change.
    pub fn build_mut(&mut self) -> Option<&mut BuildData> {
        self.impl_data_mut()?.build.as_deref_mut()
    }

    /// The implementation payload to change, or an error naming the ticket and
    /// its goal. Write paths use this instead of `impl_data_mut()` so a write
    /// meant for an implementation ticket never silently does nothing on
    /// another goal (see AGENTS.md: do not swallow writes).
    pub fn impl_data_mut_or_err(&mut self) -> anyhow::Result<&mut ImplementationData> {
        let (reference, goal) = (self.reference(), self.goal().as_str());
        self.impl_data_mut()
            .ok_or_else(|| anyhow::anyhow!("{reference} is a {goal} ticket, not an implementation"))
    }

    /// Whether this ticket is a discussion: a conversation driven by the
    /// Discuss workflow, with no forge issue and no pull request. The kind is
    /// the sole marker; a discussion keeps the default goal and data.
    pub const fn is_discussion(&self) -> bool {
        matches!(self.kind, Kind::Discussion)
    }

    /// Whether this is a discussion a person resolved: DONE, its run ended.
    pub const fn is_resolved(&self) -> bool {
        self.is_discussion() && matches!(self.state, State::Done)
    }

    /// The pull request this ticket waits for a person to choose babysit or
    /// takeover for, if any.
    pub fn awaiting_mode(&self) -> Option<u64> {
        self.impl_data().and_then(|d| d.awaiting_mode)
    }

    /// The review ticket whose pull request this ticket adopted.
    pub fn adopted_review(&self) -> Option<i64> {
        self.impl_data().and_then(|d| d.from_review)
    }

    /// The ticket that adopted the pull request this review ticket was about.
    pub fn adopted_in(&self) -> Option<i64> {
        match &self.data {
            TicketData::Review(d) => d.adopted_in,
            _ => None,
        }
    }

    /// What the ticket does with its issue, read from its payload: the goal
    /// is stored once, as the tag of `data`.
    pub const fn goal(&self) -> Goal {
        match self.data {
            TicketData::Implement(_) => Goal::Implement,
            TicketData::Analyze => Goal::Analyze,
            TicketData::Review(_) => Goal::Review,
            TicketData::Backport => Goal::Backport,
        }
    }

    /// Turn the ticket into an analysis.
    pub fn set_analyze(&mut self) {
        self.data = TicketData::Analyze;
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

    /// Whether `number` is the pull request itself, as when a pull request
    /// was adopted by its number, rather than an issue.
    pub fn number_is_pr(&self) -> bool {
        self.kind == Kind::PullRequest
    }

    /// Whether what the ticket works on, and is talked about on, is a pull
    /// request rather than an issue. The ticket follows that pull request only
    /// when [`Self::number_is_pr`] says so: a backport opens another one.
    pub const fn on_pull(&self) -> bool {
        matches!(self.kind, Kind::PullRequest | Kind::Backport(_))
    }

    /// The branch that the ticket puts a merged pull request on.
    pub fn backport_to(&self) -> Option<&str> {
        match &self.kind {
            Kind::Backport(branch) => Some(branch),
            _ => None,
        }
    }

    /// The ticket's pull request, once it has one: the one it opened, the
    /// adopted one it babysits, or for a takeover the one it supersedes until
    /// it opens its own. In [`Ticket::pr_repo`].
    pub fn pr(&self) -> Option<PrRef> {
        let number = self.pr_number?;
        Some(PrRef {
            repo: self.pr_repo()?.to_owned(),
            number,
        })
    }

    /// The repository `pr_number` lives in; never read `pr_number` without
    /// it. While a fork-first ticket is not promoted its pull request is
    /// inside the fork it was claimed with (`push_to`), whatever the settings
    /// say now: `None` if it has none, never the upstream repository, where
    /// that number is somebody else's. Else the ticket's repository.
    pub fn pr_repo(&self) -> Option<&str> {
        if self.fork_first_unpromoted() {
            return self.push_to.as_deref();
        }
        Some(&self.repo)
    }

    /// The fork a fork-first ticket works in, pinned when it was claimed.
    pub fn fork(&self) -> Option<&str> {
        self.push_to.as_deref().filter(|_| self.fork_first())
    }

    /// Whether the ticket works on the fork first and is promoted upstream.
    /// Always, for an implementation of a fork issue: nothing clears it, as
    /// its work has no upstream issue to go to otherwise.
    pub fn fork_first(&self) -> bool {
        self.impl_data()
            .is_some_and(|d| d.fork_first || matches!(self.kind, Kind::Fork(_)))
    }

    /// Whether the ticket's pull request is still the one inside the fork.
    pub fn fork_first_unpromoted(&self) -> bool {
        self.fork_first() && !self.promoted()
    }

    /// Whose move the ticket is, the first rule that matches: none once it
    /// ended; `you` while its workflow run has a request open for a person
    /// (`open_request`); awaiting review, `you` for a discussion (it
    /// awaits the user's next message) and while its pull request is
    /// still inside the fork, else the project's `review.by`; none in any
    /// other state, `BLOCKED` and `ADDRESSING_REVIEW` included.
    /// `Store::tickets_page` filters with the same rule in SQL.
    pub fn waiting_on(&self, review_by: ReviewBy, open_request: bool) -> Option<WaitingOn> {
        if self.state.is_terminal() {
            return None;
        }
        if open_request {
            return Some(WaitingOn::You);
        }
        if self.state != State::AwaitingReview {
            return None;
        }
        // A discussion awaits the user's next message, and a pull request
        // still inside the fork waits for them to promote it.
        if self.is_discussion() || self.fork_first_unpromoted() {
            return Some(WaitingOn::You);
        }
        Some(match review_by {
            ReviewBy::Me => WaitingOn::You,
            ReviewBy::Others => WaitingOn::Others,
        })
    }

    /// How far promoting the ticket got, once it started.
    pub fn promotion(&self) -> Option<&Promotion> {
        self.impl_data().and_then(|d| d.promotion.as_deref())
    }

    /// Whether the upstream pull request of a fork-first ticket is open.
    pub fn promoted(&self) -> bool {
        self.promotion().is_some_and(|p| p.upstream_pr.is_some())
    }

    /// The upstream issue the work is for: the one promotion created, else
    /// the ticket's own GitHub issue.
    pub fn upstream_issue(&self) -> Option<u64> {
        if let Some(n) = self.promotion().and_then(|p| p.upstream_issue) {
            return Some(n);
        }
        (self.kind == Kind::GitHub).then_some(self.number)
    }

    /// The pull request a takeover continues, which its own pull request
    /// supersedes, with its repository: the project's, where it was adopted.
    pub fn superseded_pr(&self) -> Option<PrRef> {
        let number = self.impl_data()?.supersedes?;
        let repo = self.repo.clone();
        Some(PrRef { repo, number })
    }

    /// Whether the ticket has a pull request: see [`Ticket::pr`].
    pub const fn has_pr(&self) -> bool {
        self.pr_number.is_some()
    }

    /// Forget the ticket's pull request, for tests.
    #[cfg(test)]
    pub const fn clear_pr(&mut self) {
        self.pr_number = None;
    }

    /// The number of the ticket's pull request, for tests to assert on.
    #[cfg(test)]
    pub const fn pr_number(&self) -> Option<u64> {
        self.pr_number
    }

    /// The issue or pull request the ticket is about, where comments and
    /// labels on the ticket go and its issue is read from: a GitHub issue or
    /// a pull request (adopted, or one a backport puts on another branch) of
    /// the ticket's repository, a Jira or `tickets_from` issue reached
    /// through the project's repository, or an issue of the fork, in the fork
    /// (no ticket source claims the fork, so the default GitHub one answers).
    /// `None` for a failed build that no issue reports.
    pub fn forge_item(&self) -> Option<ForgeItem> {
        let repo = match &self.kind {
            Kind::Fork(fork) => fork.clone(),
            _ => self.repo.clone(),
        };
        self.item().map(|number| ForgeItem {
            repo,
            number,
            pull: self.on_pull(),
        })
    }

    /// The git ref the ticket branch starts from and is compared with. A
    /// stacked ticket reads its parent, or its integration branch, through
    /// `origin/<branch>` (the remote-tracking ref kept by
    /// `Workspace::fetch_ref`), never the local `refs/heads/<branch>`, which
    /// belongs to the parent's own job. An adopted one reads a base other than
    /// `project_base` through a ref nothing else writes
    /// (`Workspace::fetch_base`).
    pub fn base_ref(&self, project_base: &str) -> Option<String> {
        let base = self.base.as_deref()?;
        Some(if self.foreign_base(project_base).is_some() {
            crate::worktree::kept_base(base)
        } else if self.is_stacked() {
            format!("origin/{base}")
        } else {
            format!("upstream/{base}")
        })
    }

    /// The base of an adopted pull request when it is not `project_base`: a
    /// branch of the upstream that a person can rewrite or delete.
    pub fn foreign_base(&self, project_base: &str) -> Option<&str> {
        self.base
            .as_deref()
            .filter(|b| self.origin == Origin::Adopted && *b != project_base)
    }

    /// Whether the branch is stacked on other tickets' branches.
    pub const fn is_stacked(&self) -> bool {
        !self.stacked_on.is_empty()
    }

    /// Whether the ticket is stacked and its branch is the daemon's alone, to
    /// rewrite as its parents move. The branch of a babysat pull request is
    /// its author's too, whose pushes are taken in first.
    pub const fn stacked_on_own_branch(&self) -> bool {
        self.is_stacked() && self.head_ref.is_none()
    }

    /// The branch the daemon builds for a ticket stacked on several parents:
    /// the ticket's branch with `-base` appended.
    pub fn integration_branch(&self) -> Option<String> {
        self.branch.as_deref().map(|b| format!("{b}-base"))
    }

    /// Whether the ticket sits on its integration branch. The base decides,
    /// not the number of parents: once one of two parents merged, the other
    /// is still reached through the integration branch, which then also
    /// holds the merged parent's change from the project's base.
    pub fn on_integration(&self) -> bool {
        self.base.is_some() && self.base == self.integration_branch()
    }

    /// The branches of the parents in `stacked_on`, in order. A row saved
    /// before `stacked_branches` existed has one parent, whose branch is
    /// `base`.
    pub fn parent_branches(&self) -> Vec<String> {
        if !self.stacked_branches.is_empty() || !self.is_stacked() {
            return self.stacked_branches.clone();
        }
        self.base.clone().into_iter().collect()
    }

    /// The issue's dependencies as last read, for a ticket that follows them.
    pub fn dependencies(&self) -> Option<&[u64]> {
        self.integrating.as_ref()?.dependencies.as_deref()
    }

    /// Follow `dependencies`, the issue's as just read.
    pub fn follow(&mut self, dependencies: &[u64]) {
        let integrating = self.integrating.get_or_insert_with(Box::default);
        integrating.dependencies = Some(dependencies.to_vec());
    }

    /// Whether the pull request was opened on the project's base for good
    /// (`PrTarget::Base`).
    pub fn pr_on_base(&self) -> bool {
        self.integrating
            .as_ref()
            .is_some_and(|i| i.pr_target == PrTarget::Base)
    }

    /// Where the pull request about to be opened points, chosen afresh for
    /// each new one: the choice made for a pull request that a person closed
    /// does not carry over to the next. Nothing to keep for `Stack` on a
    /// ticket that holds no integration state.
    pub fn set_pr_target(&mut self, target: PrTarget) {
        if target == PrTarget::Stack && self.integrating.is_none() {
            return;
        }
        self.integrating.get_or_insert_with(Box::default).pr_target = target;
    }

    /// Stop being stacked: no parents, no integration branch to follow, no
    /// dependencies to follow either. Where the pull request points stays.
    pub fn unstack(&mut self) {
        self.stacked_on.clear();
        self.stacked_branches.clear();
        self.integration = None;
        self.stack_conflict = None;
        if let Some(integrating) = self.integrating.as_mut() {
            integrating.dependencies = None;
        }
    }

    /// The number of the issue or pull request that the ticket labels and
    /// comments on. None for a failed build that no issue reports, and for a
    /// discussion, whose number names no forge item. Outside this file,
    /// [`Self::forge_item`] gives it with its repository.
    fn item(&self) -> Option<u64> {
        match self.kind {
            Kind::Build => self.build()?.issue,
            Kind::Discussion => None,
            _ => Some(self.number),
        }
    }

    /// What the project's assignment goes by: the labels, or the name of the
    /// CI workflow that failed.
    pub fn facets(&self) -> Vec<String> {
        match self.build() {
            Some(build) => vec![build.name.clone()],
            None => self.labels.clone(),
        }
    }

    /// What the ticket works on.
    pub fn subject(&self) -> Subject {
        match &self.kind {
            Kind::PullRequest => Subject::PullRequest(self.number),
            Kind::Discussion => Subject::Discussion(self.number),
            Kind::Backport(onto) => Subject::Backport {
                number: self.number,
                onto: onto.clone(),
            },
            // A Jira issue has a key: without one, the number is a GitHub issue's.
            _ => self.unreported().unwrap_or_else(|| {
                Subject::Issue(self.issue().unwrap_or(IssueRef::GitHub(self.number)))
            }),
        }
    }

    /// The failed build that the ticket works on while no issue reports it.
    fn unreported(&self) -> Option<Subject> {
        let build = self.build().filter(|b| b.issue.is_none())?;
        Some(Subject::Build {
            run: self.number,
            url: build.url.clone(),
        })
    }

    /// The issue the ticket works on. `None` for a pull request or its backport,
    /// for a failed build that no issue reports, for a discussion, and for a Jira
    /// ticket without the key that names its issue.
    pub fn issue(&self) -> Option<IssueRef> {
        match &self.kind {
            Kind::GitHub => Some(IssueRef::GitHub(self.number)),
            Kind::Jira => self.key.clone().map(IssueRef::Jira),
            Kind::External(repo) => Some(IssueRef::External {
                repo: repo.clone(),
                number: self.number,
            }),
            Kind::Fork(repo) => Some(IssueRef::Fork {
                repo: repo.clone(),
                number: self.number,
            }),
            Kind::Build => self.item().map(IssueRef::GitHub),
            Kind::PullRequest | Kind::Backport(_) | Kind::Discussion => None,
        }
    }

    /// `owner/name#42` or the Jira key, for logs and comments; `owner/name ~ 42`
    /// for a discussion, which has no forge issue behind its number.
    pub fn reference(&self) -> String {
        self.subject().display(&self.repo)
    }

    /// What branch names start with: the issue number, the Jira key, or
    /// `fork-` and the number for a fork issue, so that its branch is not the
    /// one of the upstream issue with the same number.
    pub fn label(&self) -> String {
        if let Kind::Fork(_) = self.kind {
            return format!("fork-{}", self.number);
        }
        self.key.clone().unwrap_or_else(|| self.number.to_string())
    }

    /// The ticket's effort level: its own, else the project's default,
    /// clamped to the project's ceiling unless a person set it on purpose, or
    /// a rule forces the maximum on a risky path (#30).
    pub fn effort_level(&self, project: &ProjectSettings) -> Level {
        match &self.effort {
            Some(effort) if effort.source == EffortSource::User => effort.level,
            // A risk path forcing the maximum overrides the ceiling too.
            Some(effort) if effort.source == EffortSource::Rules && effort.level == Level::Max => {
                Level::Max
            }
            Some(effort) => effort.level.min(project.effort.max),
            None => project.effort.default.min(project.effort.max),
        }
    }

    /// Raise the ticket's effort to `to`, recording `source` and `reasons`.
    /// It never lowers the level, and never overrides a person's level,
    /// except a rule forcing the maximum on a risky path. Returns whether
    /// anything changed. Every later change to the level goes through here.
    /// Raise the effort to `to`. `forced` means the caller may override a
    /// person's own level (only a risky path does, #30): an ordinary high
    /// score raises the daemon's own level but never a person's.
    pub fn raise_effort(
        &mut self,
        to: Level,
        source: EffortSource,
        forced: bool,
        reasons: Vec<String>,
    ) -> bool {
        if let Some(current) = &self.effort {
            if to <= current.level {
                return false;
            }
            if current.source == EffortSource::User && !forced {
                return false;
            }
        }
        // Raise the level in place, keeping the plan, escalation and review
        // history; only the level, its source and its reasons change.
        let effort = self
            .effort
            .get_or_insert_with(|| Box::new(Effort::default()));
        effort.level = to;
        effort.source = source;
        effort.reasons = reasons;
        true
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
pub(crate) mod tests {
    use super::*;
    use crate::{forge::provider::JiraIssues, settings::JiraSettings};

    #[test]
    fn slugs_and_base_refs() {
        assert_eq!(
            slug("Fix: the *Safari* export button!"),
            "fix-the-safari-export-button"
        );
        assert_eq!(slug("???"), "work");
        let mut t = Ticket::new(1, "me/a".into(), 1, "t".into(), Origin::Manual);
        t.base = Some("main".into());
        assert_eq!(t.base_ref("main").as_deref(), Some("upstream/main"));
        t.stacked_on = vec![3];
        t.base = Some("amaru/3-x".into());
        assert_eq!(t.base_ref("main").as_deref(), Some("origin/amaru/3-x"));
        assert_eq!(t.parent_branches(), ["amaru/3-x"]);
        assert!(!t.on_integration());
        t.branch = Some("amaru/1-t".into());
        t.base = t.integration_branch();
        assert_eq!(t.base.as_deref(), Some("amaru/1-t-base"));
        assert!(t.on_integration());
        assert_eq!(t.base_ref("main").as_deref(), Some("origin/amaru/1-t-base"));
        t.origin = Origin::Adopted;
        t.base = Some("feature".into());
        let kept = Some("refs/amaru/base/feature");
        assert_eq!(t.base_ref("main").as_deref(), kept);
        t.stacked_on.clear();
        assert_eq!(t.base_ref("main").as_deref(), kept);
        assert_eq!(t.base_ref("feature").as_deref(), Some("upstream/feature"));
    }

    #[test]
    fn stacked_on_loads_one_number_null_or_many_and_saves_a_list() {
        let row = |stacked: &str| {
            let json = format!(
                r#"{{"id":1,"repo":"me/app","number":3,"title":"t","origin":"manual",
                    "state":"QUEUED","reason":null,"branch":null,"base":null,
                    "stacked_on":{stacked},"worktree":null,"session_id":null,
                    "pr_number":null,"fix_rounds":0,"review_rounds":0,
                    "handled_feedback":[],"blocked_at":null}}"#
            );
            serde_json::from_str::<Ticket>(&json).unwrap()
        };
        assert_eq!(row("3").stacked_on, [3]);
        assert!(row("null").stacked_on.is_empty());
        let many = row("[3, 4]");
        assert_eq!(many.stacked_on, [3, 4]);
        let saved = serde_json::to_value(&many).unwrap();
        assert_eq!(saved["stacked_on"], serde_json::json!([3, 4]));
        let saved = serde_json::to_value(row("3")).unwrap();
        assert_eq!(saved["stacked_on"], serde_json::json!([3]));
    }

    pub(crate) fn ticket(kind: Kind, key: Option<&str>) -> Ticket {
        Ticket {
            repo: "me/app".into(),
            number: 12,
            kind,
            key: key.map(str::to_owned),
            ..Ticket::default()
        }
    }

    /// A ticket awaiting review, with what it waits on under `review.by:
    /// others` and `review.by: me`.
    pub(crate) type Sample = (&'static str, Ticket, [Option<WaitingOn>; 2]);

    fn awaiting(kind: Kind, key: Option<&str>) -> Ticket {
        Ticket {
            state: State::AwaitingReview,
            ..ticket(kind, key)
        }
    }

    /// A fork-first ticket of an upstream issue, before or after its
    /// upstream pull request opened.
    fn fork_first(promoted: bool) -> Ticket {
        let mut t = awaiting(Kind::GitHub, None);
        t.data = TicketData::Implement(Box::new(ImplementationData {
            fork_first: true,
            promotion: Some(Box::new(Promotion {
                fork_pr: 7,
                upstream_pr: promoted.then_some(30),
                ..Promotion::default()
            })),
            ..ImplementationData::default()
        }));
        t
    }

    /// A ticket of a fork issue, fork-first by its kind alone.
    fn fork_issue(promoted: bool) -> Ticket {
        let mut t = awaiting(Kind::Fork("me/app-fork".into()), None);
        if promoted {
            t.data = TicketData::Implement(Box::new(ImplementationData {
                promotion: Some(Box::new(Promotion {
                    fork_pr: 7,
                    upstream_issue: Some(40),
                    upstream_pr: Some(41),
                    ..Promotion::default()
                })),
                ..ImplementationData::default()
            }));
        }
        t
    }

    /// A ticket awaiting review of each kind the page can list.
    pub(crate) fn awaiting_review_samples() -> Vec<Sample> {
        use WaitingOn::{Others, You};
        let mut adopted = awaiting(Kind::PullRequest, None);
        adopted.origin = Origin::Adopted;
        let upstream = [Some(Others), Some(You)];
        let external = awaiting(Kind::External("them/lib".into()), None);
        vec![
            ("github issue", awaiting(Kind::GitHub, None), upstream),
            ("fork-first, in the fork", fork_first(false), [Some(You); 2]),
            ("fork-first, promoted", fork_first(true), upstream),
            ("fork issue, in the fork", fork_issue(false), [Some(You); 2]),
            ("fork issue, promoted", fork_issue(true), upstream),
            ("jira", awaiting(Kind::Jira, Some("APP-12")), upstream),
            ("tickets_from", external, upstream),
            ("adopted pull request", adopted, upstream),
            (
                "discussion",
                awaiting(Kind::Discussion, None),
                [Some(You); 2],
            ),
        ]
    }

    const BY: [ReviewBy; 2] = [ReviewBy::Others, ReviewBy::Me];

    /// Rows 1 and 2: an ended ticket waits on nobody, an open request is
    /// the user's, whatever the state.
    #[test]
    fn waiting_on_puts_an_end_and_an_open_request_first() {
        use WaitingOn::You;
        let in_fork = fork_first(false);
        for (state, expected) in [
            (State::Done, [None, None]),
            (State::Cancelled, [None, None]),
            (State::Blocked, [Some(You), Some(You)]),
            (State::AwaitingReview, [Some(You), Some(You)]),
            (State::Implementing, [Some(You), Some(You)]),
        ] {
            let t = Ticket {
                state,
                ..in_fork.clone()
            };
            let got = BY.map(|b| t.waiting_on(b, true));
            assert_eq!(got, expected, "{state} with an open request");
        }
    }

    /// Rows 3 to 5: awaiting review, in the fork it is the user's, else the
    /// project's `review.by`; any other state waits on nobody.
    #[test]
    fn waiting_on_a_review_follows_where_the_pull_request_is() {
        let samples = awaiting_review_samples();
        for (name, t, expected) in &samples {
            let got = BY.map(|b| t.waiting_on(b, false));
            assert_eq!(&got, expected, "{name}");
        }
        for state in [State::Blocked, State::AddressingReview, State::Queued] {
            for (name, t, _) in &samples {
                let t = Ticket { state, ..t.clone() };
                let got = BY.map(|b| t.waiting_on(b, false));
                assert_eq!(got, [None, None], "{name} {state}");
            }
        }
    }

    #[test]
    fn waiting_on_reads_as_the_api_names_it() {
        assert_eq!(serde_json::to_value(WaitingOn::You).unwrap(), "you");
        assert_eq!(serde_json::to_value(WaitingOn::Others).unwrap(), "others");
        assert_eq!(WaitingOn::Others.as_str(), "others");
    }

    /// How a ticket's subject reads: in logs, in prompts, as a link, and
    /// in a pull request body.
    fn names(t: &Ticket) -> [String; 4] {
        let settings: JiraSettings = serde_json::from_value(serde_json::json!({
            "url": "https://jira.example.com/",
            "project": "APP",
        }))
        .unwrap();
        let jira = JiraIssues(&settings);
        let s = t.subject();
        let link = s
            .link(&t.repo, Some(&jira), "https://github.com")
            .unwrap_or_default();
        [t.reference(), s.short(), link, s.markdown(Some(&jira))]
    }

    #[test]
    fn subjects_name_and_link_github_items() {
        let issue = "https://github.com/me/app/issues/12";
        let pr = "https://github.com/me/app/pull/12";
        assert_eq!(
            names(&ticket(Kind::GitHub, None)),
            ["me/app#12", "#12", issue, "#12"]
        );
        assert_eq!(
            names(&ticket(Kind::PullRequest, None)),
            ["me/app#12", "#12", pr, "#12"]
        );
        let tests = ticket(Kind::External("org/lib".into()), None);
        let lib = "https://github.com/org/lib/issues/12";
        assert_eq!(
            names(&tests),
            ["org/lib#12", "org/lib#12", lib, "org/lib#12"]
        );
        // On another GitHub instance, the links point to it.
        let ghes = "https://github.example.com";
        let pr_ticket = ticket(Kind::PullRequest, None);
        assert_eq!(
            pr_ticket.subject().link("me/app", None, ghes).as_deref(),
            Some("https://github.example.com/me/app/pull/12")
        );
        assert_eq!(
            tests.subject().link("org/lib-tests", None, ghes).as_deref(),
            Some("https://github.example.com/org/lib/issues/12")
        );
    }

    #[test]
    fn subjects_name_and_link_jira_issues() {
        let browse = "https://jira.example.com/browse/APP-12";
        let markdown = format!("[APP-12]({browse})");
        let t = ticket(Kind::Jira, Some("APP-12"));
        assert_eq!(names(&t), ["APP-12", "APP-12", browse, &markdown]);
        let subject = t.subject();
        assert_eq!(subject.link("me/app", None, "https://github.com"), None);
        assert_eq!(subject.markdown(None), "APP-12");
        assert_eq!(subject.pr_title("Fix it"), "APP-12: Fix it");
        assert_eq!(subject.pr_title("APP-12 Fix it"), "APP-12 Fix it");
        assert!(subject.commit_rule().unwrap().contains("`APP-12: `"));
        assert!(subject.follows_issue_text());
    }

    #[test]
    fn subjects_say_how_a_pull_request_refers_to_them() {
        let github = ticket(Kind::GitHub, None).subject();
        let jira = ticket(Kind::Jira, Some("APP-12")).subject();
        let tests = ticket(Kind::External("org/lib".into()), None).subject();
        let pr = ticket(Kind::PullRequest, None).subject();
        assert_eq!(github.closing_word(true, false), "Closes");
        assert_eq!(github.closing_word(false, false), "Part of");
        assert_eq!(jira.closing_word(true, false), "Fixes");
        assert_eq!(tests.closing_word(true, true), "Tests for");
        assert_eq!(tests.closing_word(false, true), "Tests for");
        // A `tickets_from` issue implemented here is closed across repositories.
        assert_eq!(tests.closing_word(true, false), "Closes");
        assert_eq!(tests.closing_word(false, false), "Part of");
        assert_eq!(pr.closing_word(true, false), "Part of");
        assert_eq!(tests.external_repo(), Some("org/lib"));
        assert_eq!(github.external_repo(), None);
        assert!(Kind::Jira.stays_open() && Kind::External("org/lib".into()).stays_open());
        assert!(Kind::Fork("bot/app".into()).stays_open());
        assert!(!Kind::GitHub.stays_open() && !Kind::PullRequest.stays_open());
    }

    #[test]
    fn a_fork_issue_is_named_linked_and_reached_in_the_fork() {
        let mut t = ticket(Kind::Fork("bot/app".into()), None);
        let link = "https://github.com/bot/app/issues/12";
        assert_eq!(
            names(&t),
            ["bot/app#12", "bot/app#12", link, "bot/app#12"].map(String::from)
        );
        assert_eq!(t.subject().external_repo(), None);
        let item = t.forge_item().unwrap();
        assert_eq!((item.repo.as_str(), item.number), ("bot/app", 12));
        assert_eq!(t.label(), "fork-12");
        // Its pull request is in the fork until promoted, and nothing clears
        // fork-first: adopting sets the flag off on other tickets.
        t.push_to = Some("bot/app".into());
        t.work_on_pull(3);
        assert!(t.fork_first() && t.fork() == Some("bot/app"));
        assert_eq!(t.pr().unwrap().repo, "bot/app");
        t.impl_data_mut_or_err().unwrap().fork_first = false;
        assert!(t.fork_first());
        // No upstream issue until promotion creates one.
        assert_eq!(t.upstream_issue(), None);
        let d = t.impl_data_mut_or_err().unwrap();
        d.promotion = Some(Box::new(Promotion {
            fork_pr: 3,
            upstream_issue: Some(40),
            ..Promotion::default()
        }));
        assert_eq!(t.upstream_issue(), Some(40));
    }

    #[test]
    fn a_fork_issue_depends_on_fork_issues() {
        let project: ProjectSettings = serde_yaml::from_str(
            "repo: me/app\nagent: claude\nfork: bot/app\nintake: {fork_issues: true}\n",
        )
        .unwrap();
        let fork = Kind::Fork("bot/app".into());
        assert_eq!(fork.siblings(&project), fork);
        assert_eq!(Kind::PullRequest.siblings(&project), Kind::GitHub);
        let dep = fork.issue_ref(&project, 4);
        assert_eq!(dep.pr_repo("me/app"), "bot/app");
        assert_eq!(fork.issue_name(&project, 4), "bot/app#4");
        assert_eq!(Kind::GitHub.issue_ref(&project, 4), IssueRef::GitHub(4));
        assert_eq!(IssueRef::GitHub(4).pr_repo("me/app"), "me/app");
    }

    fn item(repo: &str, number: u64, pull: bool) -> Option<ForgeItem> {
        let repo = repo.to_owned();
        Some(ForgeItem { repo, number, pull })
    }

    fn pr(repo: &str, number: u64) -> Option<PrRef> {
        let repo = repo.to_owned();
        Some(PrRef { repo, number })
    }

    /// Every kind's item is reached through the ticket's repository, the
    /// trackers sending Jira and `tickets_from` calls on, and only an adopted
    /// pull request's is a pull request; none has a pull request until one is
    /// recorded.
    #[test]
    fn each_kind_has_its_forge_item_and_no_pull_request_yet() {
        for kind in [
            Kind::GitHub,
            Kind::Jira,
            Kind::External("org/lib".into()),
            Kind::PullRequest,
        ] {
            let t = ticket(kind, Some("APP-12"));
            let pull = t.kind == Kind::PullRequest;
            assert_eq!(t.forge_item(), item("me/app", 12, pull), "{:?}", t.kind);
            assert_eq!(t.pr(), None, "{:?}", t.kind);
            assert!(!t.has_pr());
        }
    }

    /// An adopted pull request, babysat or taken over, and an issue ticket
    /// that adopted one: the item stays the ticket's number, and the pull
    /// request is the one recorded.
    #[test]
    fn adopted_and_taken_over_pull_requests() {
        let mut babysat = ticket(Kind::PullRequest, None);
        babysat.work_on_pull(12);
        assert_eq!(
            (babysat.pr(), babysat.forge_item()),
            (pr("me/app", 12), item("me/app", 12, true))
        );
        // A takeover tracks the pull request it supersedes, then its own.
        let mut takeover = ticket(Kind::PullRequest, None);
        takeover.work_on_pull(12);
        takeover.work_on_pull(100);
        assert_eq!(takeover.pr(), pr("me/app", 100));
        assert_eq!(takeover.forge_item(), item("me/app", 12, true));
        takeover.impl_data_mut_or_err().unwrap().supersedes = Some(12);
        assert_eq!(takeover.superseded_pr(), pr("me/app", 12));
        assert_eq!(babysat.superseded_pr(), None);
        let mut adopting = ticket(Kind::GitHub, None);
        adopting.work_on_pull(50);
        assert_eq!(adopting.pr(), pr("me/app", 50));
        assert_eq!(adopting.forge_item(), item("me/app", 12, false));
        assert!(adopting.has_pr());
        let json = serde_json::to_value(&adopting).unwrap();
        assert_eq!(json["pr_number"], 50, "stored as before");
        let read: Ticket = serde_json::from_value(json).unwrap();
        assert_eq!(read.pr(), pr("me/app", 50));
    }

    /// A fork-first ticket's pull request is inside the fork it was claimed
    /// with until it is promoted, then upstream; never upstream before.
    #[test]
    fn a_fork_first_pull_request_moves_upstream_on_promotion() {
        let mut t = ticket(Kind::GitHub, None);
        t.work_on_pull(3);
        assert_eq!(t.pr(), pr("me/app", 3), "not fork-first");
        t.impl_data_mut_or_err().unwrap().fork_first = true;
        assert_eq!(t.pr(), None, "no fork pinned: not the upstream #3");
        assert_eq!(t.fork(), None);
        t.push_to = Some("bot/app".into());
        assert_eq!(t.pr_repo(), Some("bot/app"));
        assert_eq!(t.pr(), pr("bot/app", 3));
        assert_eq!(t.fork(), Some("bot/app"));
        let mut promotion = Promotion {
            fork_pr: 3,
            ..Promotion::default()
        };
        t.impl_data_mut_or_err().unwrap().promotion = Some(Box::new(promotion.clone()));
        assert!(!t.promoted());
        assert_eq!(t.pr_repo(), Some("bot/app"), "promotion started only");
        promotion.upstream_pr = Some(9);
        t.impl_data_mut_or_err().unwrap().promotion = Some(Box::new(promotion));
        t.work_on_pull(9);
        assert!(t.promoted());
        assert_eq!(t.pr(), pr("me/app", 9));
        assert_eq!(
            t.fork(),
            Some("bot/app"),
            "the fork pull request stays closable"
        );
    }

    /// Leaving a closed upstream pull request takes the ticket back inside
    /// the fork and keeps only the upstream issue its promotion created.
    #[test]
    fn leaving_a_closed_upstream_pull_request_goes_back_to_the_fork() {
        let mut t = ticket(Kind::Fork("bot/app".into()), None);
        t.push_to = Some("bot/app".into());
        t.work_on_pull(9);
        t.impl_data_mut_or_err().unwrap().promotion = Some(Box::new(Promotion {
            fork_pr: 3,
            upstream_issue: Some(40),
            upstream_pr: Some(9),
            fork_pr_closed: true,
            fork_close_error: Some("gone".into()),
            announced: true,
        }));
        t.leave_closed_pull();
        assert_eq!(t.pr(), None);
        assert!(t.fork_first_unpromoted());
        let kept = Promotion {
            fork_pr: 3,
            upstream_issue: Some(40),
            ..Promotion::default()
        };
        assert_eq!(t.promotion(), Some(&kept));
        // Without an upstream issue, nothing of the promotion is left.
        let mut t = ticket(Kind::GitHub, None);
        t.impl_data_mut_or_err().unwrap().promotion = Some(Box::new(Promotion {
            upstream_pr: Some(9),
            ..Promotion::default()
        }));
        t.leave_closed_pull();
        assert_eq!(t.promotion(), None);
    }

    #[test]
    fn the_upstream_issue_of_each_kind() {
        assert_eq!(ticket(Kind::GitHub, None).upstream_issue(), Some(12));
        for kind in [
            Kind::Jira,
            Kind::External("org/lib".into()),
            Kind::PullRequest,
        ] {
            assert_eq!(ticket(kind, Some("APP-12")).upstream_issue(), None);
        }
        let mut created = ticket(Kind::PullRequest, None);
        created.impl_data_mut_or_err().unwrap().promotion = Some(Box::new(Promotion {
            upstream_issue: Some(40),
            ..Promotion::default()
        }));
        assert_eq!(created.upstream_issue(), Some(40));
    }

    /// A ticket saved before fork-first existed reads as not fork-first,
    /// and is saved without the new fields.
    #[test]
    fn a_ticket_saved_before_fork_first_reads_as_before() {
        let old = r#"{"id":1,"repo":"me/app","number":12,"title":"T","origin":"manual",
            "state":"AWAITING_REVIEW","reason":null,"branch":"b","base":"main",
            "stacked_on":null,"worktree":null,"session_id":null,"pr_number":5,
            "data":{"goal":"implement"},"fix_rounds":0,"review_rounds":0,
            "handled_feedback":[],"blocked_at":null}"#;
        let t: Ticket = serde_json::from_str(old).unwrap();
        assert!(!t.fork_first() && t.promotion().is_none());
        assert_eq!(t.pr(), pr("me/app", 5));
        let data = serde_json::to_value(&t.data).unwrap();
        assert_eq!(data, serde_json::json!({ "goal": "implement" }));
    }

    /// A Jira issue has a key: without one, the number is a GitHub issue's.
    #[test]
    fn a_jira_ticket_without_a_key_is_a_github_issue() {
        let keyless = ticket(Kind::Jira, None);
        assert_eq!(keyless.subject(), Subject::Issue(IssueRef::GitHub(12)));
        assert_eq!(keyless.reference(), "me/app#12");
    }

    #[test]
    fn kinds_round_trip_and_default_for_old_tickets() {
        for kind in [
            Kind::GitHub,
            Kind::Jira,
            Kind::External("org/lib".into()),
            Kind::Fork("bot/app".into()),
            Kind::PullRequest,
            Kind::Discussion,
        ] {
            let json = serde_json::to_value(&kind).unwrap();
            assert_eq!(serde_json::from_value::<Kind>(json).unwrap(), kind);
        }
        assert_eq!(serde_json::to_value(Kind::GitHub).unwrap(), "github");
        assert_eq!(Kind::Discussion.name(), "discussion");
        let tests = Kind::External("Org/Lib".into());
        assert_eq!(serde_json::to_value(tests).unwrap(), "external:org/lib");
        assert!(serde_json::from_value::<Kind>("external:".into()).is_err());
        let fork = Kind::Fork("Bot/App".into());
        assert_eq!(serde_json::to_value(fork).unwrap(), "fork:bot/app");
        assert!(serde_json::from_value::<Kind>("fork:".into()).is_err());
        assert!(serde_json::from_value::<Kind>("gitlab".into()).is_err());
        assert_eq!(
            serde_json::to_value(Kind::PullRequest).unwrap(),
            "pull_request"
        );
    }

    #[test]
    fn an_old_ticket_without_a_kind_is_a_github_issue() {
        let old: Ticket = serde_json::from_str(
            r#"{"id":1,"repo":"me/app","number":3,"title":"t","origin":"manual","state":"QUEUED",
                "reason":null,"branch":null,"base":null,"stacked_on":null,"worktree":null,
                "session_id":null,"pr_number":null,"fix_rounds":0,"review_rounds":0,
                "handled_feedback":[],"blocked_at":null}"#,
        )
        .unwrap();
        assert_eq!(old.kind, Kind::GitHub);
    }

    #[test]
    fn effort_level_defaults_and_clamps() {
        let mut project: ProjectSettings =
            serde_yaml::from_str("repo: me/app\nagent: claude\n").unwrap();
        project.effort.default = Level::Balanced;
        project.effort.max = Level::Balanced;
        let mut ticket = Ticket::default();
        // No effort set: the project's default, inside the ceiling.
        assert_eq!(ticket.effort_level(&project), Level::Balanced);
        // A level the daemon set is clamped to the ceiling.
        ticket.effort = Some(Box::new(Effort {
            level: Level::Max,
            source: EffortSource::Triage,
            ..Effort::default()
        }));
        assert_eq!(ticket.effort_level(&project), Level::Balanced);
        // A person may go above the ceiling on purpose.
        ticket.effort = Some(Box::new(Effort {
            level: Level::Max,
            source: EffortSource::User,
            ..Effort::default()
        }));
        assert_eq!(ticket.effort_level(&project), Level::Max);
    }

    #[test]
    fn raise_effort_only_raises_and_respects_a_person() {
        let mut ticket = Ticket::default();
        // Establishes the level when none is set.
        assert!(ticket.raise_effort(Level::Balanced, EffortSource::Triage, false, vec![]));
        // Raises.
        assert!(ticket.raise_effort(Level::Max, EffortSource::Triage, false, vec![]));
        // Never lowers, nor repeats.
        assert!(!ticket.raise_effort(Level::Lite, EffortSource::Triage, false, vec![]));
        assert!(!ticket.raise_effort(Level::Max, EffortSource::Triage, false, vec![]));
        assert_eq!(ticket.effort.as_ref().unwrap().level, Level::Max);

        // A person's level is final, except a rule forcing the maximum.
        let user_lite = || Ticket {
            effort: Some(Box::new(Effort {
                level: Level::Lite,
                source: EffortSource::User,
                ..Effort::default()
            })),
            ..Ticket::default()
        };
        // An ordinary high score (Rules + Max, not forced) does not override a
        // person's level, and neither does triage.
        let mut ticket = user_lite();
        assert!(!ticket.raise_effort(Level::Max, EffortSource::Rules, false, vec![]));
        assert_eq!(ticket.effort.as_ref().unwrap().level, Level::Lite);
        assert!(!ticket.raise_effort(Level::Max, EffortSource::Triage, false, vec![]));
        assert_eq!(ticket.effort.as_ref().unwrap().level, Level::Lite);
        // Only a forced rule (a risky path) does.
        assert!(ticket.raise_effort(
            Level::Max,
            EffortSource::Rules,
            true,
            vec!["risky path".into()]
        ));
        assert_eq!(ticket.effort.as_ref().unwrap().level, Level::Max);
    }

    #[test]
    fn reads_a_row_saved_before_effort_existed() {
        // A ticket JSON written before the effort field must still load.
        let json = r#"{"id":1,"repo":"me/app","number":7,"title":"t","origin":"manual",
            "state":"QUEUED","reason":null,"branch":null,"base":null,"stacked_on":null,
            "worktree":null,"session_id":null,"pr_number":null,"fix_rounds":0,
            "review_rounds":0,"handled_feedback":[],"blocked_at":null}"#;
        let ticket: Ticket = serde_json::from_str(json).unwrap();
        assert!(ticket.effort.is_none());
    }

    #[test]
    fn ticket_data_round_trips() {
        let implement = TicketData::Implement(Box::new(ImplementationData {
            adopt_mode: Some(AdoptMode::Babysit),
            supersedes: Some(7),
            ..ImplementationData::default()
        }));
        let json = serde_json::to_value(&implement).unwrap();
        assert_eq!(json["goal"], "implement");
        assert_eq!(json["supersedes"], 7);
        assert_eq!(
            serde_json::from_value::<TicketData>(json).unwrap(),
            implement
        );

        let analyze = TicketData::Analyze;
        let json = serde_json::to_value(&analyze).unwrap();
        assert_eq!(json, serde_json::json!({ "goal": "analyze" }));
        assert_eq!(serde_json::from_value::<TicketData>(json).unwrap(), analyze);

        let review = TicketData::Review(Box::default());
        let json = serde_json::to_value(&review).unwrap();
        assert_eq!(json, serde_json::json!({ "goal": "review" }));
        assert_eq!(serde_json::from_value::<TicketData>(json).unwrap(), review);

        assert_eq!(TicketData::default(), TicketData::Implement(Box::default()));
    }

    /// `Goal::as_str` names the goal the way the ticket JSON does.
    #[test]
    fn goal_as_str_matches_serde() {
        for goal in [Goal::Implement, Goal::Analyze, Goal::Review] {
            assert_eq!(serde_json::to_value(goal).unwrap(), goal.as_str());
        }
    }

    /// A write meant for an implementation ticket errors on another goal
    /// instead of silently doing nothing.
    #[test]
    fn a_write_on_an_analyze_ticket_errors() {
        let mut analysis = Ticket::new(1, "me/app".into(), 1, "t".into(), Origin::Manual);
        analysis.set_analyze();
        assert!(analysis.impl_data_mut_or_err().is_err());
        let mut implement = Ticket::new(2, "me/app".into(), 2, "t".into(), Origin::Manual);
        assert!(implement.impl_data_mut_or_err().is_ok());
    }

    /// A discussion names itself `owner/name ~ N`, apart from the issues and
    /// pull requests its number could otherwise look like.
    #[test]
    fn a_discussion_reference_uses_a_tilde() {
        let discussion = Ticket {
            repo: "me/app".into(),
            number: 3,
            kind: Kind::Discussion,
            ..Ticket::default()
        };
        assert_eq!(discussion.reference(), "me/app ~ 3");
        assert!(discussion.is_discussion());
    }

    #[test]
    fn reads_a_row_saved_before_dependencies_were_followed() {
        let json = r#"{"id":1,"repo":"me/app","number":7,"title":"t","origin":"manual",
            "state":"AWAITING_REVIEW","reason":null,"branch":"b","base":"b-base",
            "stacked_on":[1,2],"worktree":null,"session_id":null,"pr_number":100,"fix_rounds":0,
            "review_rounds":0,"handled_feedback":[],"blocked_at":null}"#;
        let mut ticket: Ticket = serde_json::from_str(json).unwrap();
        assert!(!ticket.pr_on_base());
        assert!(ticket.dependencies().is_none());
        let saved = serde_json::to_value(&ticket).unwrap();
        assert!(saved.get("integrating").is_none());
        ticket.set_pr_target(PrTarget::Base);
        ticket.follow(&[1, 2, 5]);
        let saved = serde_json::to_value(&ticket).unwrap();
        assert_eq!(saved["integrating"]["pr_target"], "base");
        let mut back: Ticket = serde_json::from_value(saved).unwrap();
        assert!(back.pr_on_base());
        assert_eq!(back.dependencies(), Some(&[1, 2, 5][..]));
        back.unstack();
        assert!(back.dependencies().is_none());
        assert!(back.pr_on_base(), "the pull request stays on the base");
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
    fn checking_takes_a_slot_by_project() {
        assert!(State::Checking.needs_slot());
        assert!(!State::Checking.needs_worker());
        assert!(State::Implementing.needs_worker());
        assert!(!State::AwaitingReview.needs_worker());
    }
}
