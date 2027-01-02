//! The review of the pull requests people open (`pr_review` in a project).

use super::Span;
use crate::forge::Verdict;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// How Amaru reviews the pull requests that others open on the project.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PrReviewSettings {
    /// Take the pull requests people open. Off, a review starts only when
    /// someone asks for one.
    pub enabled: bool,
    /// Take only the pull requests with one of these labels. Empty, with
    /// `requested_from` empty too, takes every pull request opened since the
    /// review was turned on.
    pub labels: Vec<String>,
    /// Take only the pull requests that wait for a review from one of these
    /// logins. Empty does not look at who was asked. With `labels` too, a pull
    /// request needs both.
    /// Meant for the account the bot runs as: its review answers the request.
    /// The request to someone else stays, and holds back a new review until it
    /// is removed and made again.
    pub requested_from: Vec<String>,
    /// Who reviews, one after the other: runtimes or
    /// profiles (`profile:<id>`), whose roles say what each one looks at.
    /// Empty is the project's review agent.
    pub agents: Vec<String>,
    /// How many times one pull request is reviewed: each new push after a
    /// review, and each answer of its author in the threads of the review,
    /// starts the next round. A review requested from the bot's account starts
    /// one too, also when none is left.
    pub max_rounds: Rounds,
    /// How long the next round waits for the author to stop answering and
    /// pushing: each answer or push starts the wait again, which lasts an hour
    /// at most. A review requested from the bot's account does not wait. `0`
    /// starts the round at the first answer or push.
    pub quiet_period: Span,
    /// The most reviews of the project at work at once: queued, running or
    /// blocked. One that waits for its author does not count. The intake takes
    /// no more pull requests at the limit, and a person who claims one still
    /// can. `None`, as by default, has no limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_open: Option<u32>,
    /// Let the review approve the pull request or request changes. Off, it
    /// only comments.
    pub verdict: bool,
    /// What the reviewers may do while they read the pull request.
    pub access: ReviewAccess,
    /// What the review ends with, by the verdict it goes out with.
    pub footers: ReviewFooters,
    /// Also review the pull requests that Amaru opens on the project.
    pub own: OwnPulls,
}

/// Whether the project reviews the pull requests Amaru opens on it, as well as
/// those of others. It needs the daemon's reviewing account
/// (`review_token_env`), whose reviews the ticket that opened the pull request
/// then addresses as any reviewer's. Written as `true` or `false`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct OwnPulls(pub bool);

/// The rights of the reviewers of a pull request, whose text and code someone
/// else wrote and can use to direct them.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewAccess {
    /// They read the worktree and write only their review. What the operator
    /// gave them still counts: the MCP servers of a profile, and what Claude
    /// Code gets with `--settings`. A CLI or container
    /// that cannot keep them to it blocks the review.
    #[default]
    ReadOnly,
    /// Those of an agent that writes code: whatever its runtime allows.
    Full,
}

/// The last lines of a review, one text per verdict. An empty one adds
/// nothing.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewFooters {
    pub approve: String,
    pub request_changes: String,
    pub comment: String,
}

/// Stands for the login that opened the pull request.
const AUTHOR: &str = "{{author}}";
/// The longest footer, in characters: a review has little room besides the
/// reviewers' texts.
const MAX_FOOTER: usize = 500;

impl Default for PrReviewSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            labels: Vec::new(),
            requested_from: Vec::new(),
            agents: Vec::new(),
            max_rounds: Rounds::default(),
            quiet_period: Span::secs(10 * 60),
            max_open: None,
            verdict: false,
            access: ReviewAccess::default(),
            footers: ReviewFooters::default(),
            own: OwnPulls(false),
        }
    }
}

impl ReviewFooters {
    /// The footer of a review with this verdict on a pull request that `author`
    /// opened; `None` when the project has none for it, or when it names the
    /// author of a pull request whose account is gone.
    pub fn text(&self, verdict: Verdict, author: &str) -> Option<String> {
        let text = match verdict {
            Verdict::Approve => &self.approve,
            Verdict::RequestChanges => &self.request_changes,
            Verdict::Comment => &self.comment,
        };
        let text = text.trim();
        let nobody = author.is_empty() && text.contains(AUTHOR);
        (!text.is_empty() && !nobody).then(|| text.replace(AUTHOR, author))
    }

    fn validate(&self) -> Result<()> {
        for (key, text) in [
            ("approve", &self.approve),
            ("request_changes", &self.request_changes),
            ("comment", &self.comment),
        ] {
            if text.chars().count() > MAX_FOOTER {
                bail!("pr_review.footers.{key} is longer than {MAX_FOOTER} characters");
            }
            if text.replace(AUTHOR, "").contains("{{") {
                bail!("pr_review.footers.{key} has a placeholder other than {AUTHOR}");
            }
        }
        Ok(())
    }
}

impl PrReviewSettings {
    pub(super) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Check what the types cannot. Whether the agents exist is the
    /// settings' to say.
    pub(super) fn validate(&self) -> Result<()> {
        if self.labels.iter().any(|l| l.trim().is_empty()) {
            bail!("pr_review.labels must not hold an empty label");
        }
        if self.requested_from.iter().any(|l| l.trim().is_empty()) {
            bail!("pr_review.requested_from must not hold an empty login");
        }
        if self.quiet_period.0 > std::time::Duration::from_secs(3_600) {
            // A wait for the author lasts an hour at most (`lifecycle::quiet`).
            bail!("pr_review.quiet_period is at most 1h");
        }
        if self.max_open == Some(0) {
            bail!("pr_review.max_open must be 1 or more; leave it out for no limit");
        }
        for (i, agent) in self.agents.iter().enumerate() {
            if self.agents.iter().take(i).any(|a| a == agent) {
                bail!("pr_review.agents names '{agent}' twice");
            }
        }
        self.footers.validate()
    }

    /// Whether someone chooses the pull requests to review, with a label or a
    /// request, rather than each new one being taken.
    pub const fn chosen(&self) -> bool {
        !self.labels.is_empty() || !self.requested_from.is_empty()
    }

    /// Whether a pull request with these labels, and with reviews requested
    /// from these logins, is to be reviewed.
    pub fn wants(&self, labels: &[String], requested: &[String]) -> bool {
        any_of(&self.labels, labels) && any_of(&self.requested_from, requested)
    }
}

/// Whether `have` holds one of `wanted`, or nothing is wanted.
fn any_of(wanted: &[String], have: &[String]) -> bool {
    wanted.is_empty()
        || wanted
            .iter()
            .any(|w| have.iter().any(|h| h.eq_ignore_ascii_case(w)))
}

/// How many rounds a review has: a number, or `unlimited`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounds {
    AtMost(u32),
    Unlimited,
}

const UNLIMITED: &str = "unlimited";

impl Default for Rounds {
    fn default() -> Self {
        Self::AtMost(1)
    }
}

impl Rounds {
    /// Whether another round may follow after `done` of them.
    pub const fn allows_after(self, done: u32) -> bool {
        match self {
            Self::AtMost(most) => done < most,
            Self::Unlimited => true,
        }
    }
}

impl Serialize for Rounds {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::AtMost(most) => ser.serialize_u32(*most),
            Self::Unlimited => ser.serialize_str(UNLIMITED),
        }
    }
}

impl<'de> Deserialize<'de> for Rounds {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Number(u32),
            Text(String),
        }
        match Raw::deserialize(de) {
            Ok(Raw::Number(most)) if most > 0 => Ok(Self::AtMost(most)),
            Ok(Raw::Text(text)) if text.trim() == UNLIMITED => Ok(Self::Unlimited),
            _ => Err(serde::de::Error::custom(
                "max_rounds must be 1 or more, or unlimited",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(yaml: &str) -> Result<PrReviewSettings> {
        let settings: PrReviewSettings = serde_yaml::from_str(yaml)?;
        settings.validate()?;
        Ok(settings)
    }

    #[test]
    fn one_round_of_comments_unless_told_otherwise() {
        let settings = read("enabled: true").unwrap();
        assert_eq!(settings.max_rounds, Rounds::AtMost(1));
        assert!(!settings.verdict);
        assert!(
            settings.wants(&[], &[]),
            "no label asks for every pull request"
        );
        assert_eq!(settings.access, ReviewAccess::ReadOnly);
        assert_eq!(settings.quiet_period, Span::secs(600));
        assert_eq!(settings.max_open, None, "no limit");
    }

    #[test]
    fn a_wait_is_an_hour_at_most_and_a_limit_one_or_more() {
        assert_eq!(read("quiet_period: 0").unwrap().quiet_period, Span::secs(0));
        assert!(read("quiet_period: 1h").is_ok());
        assert!(read("quiet_period: 61m").is_err());
        assert_eq!(read("max_open: 2").unwrap().max_open, Some(2));
        assert!(read("max_open: 0").is_err());
        assert!(read("max_open: -1").is_err());
    }

    #[test]
    fn rounds_are_a_number_or_unlimited() {
        for (text, rounds) in [("2", Rounds::AtMost(2)), ("unlimited", Rounds::Unlimited)] {
            let settings = read(&format!("max_rounds: {text}")).unwrap();
            assert_eq!(settings.max_rounds, rounds);
            let again: PrReviewSettings =
                serde_json::from_value(serde_json::to_value(&settings).unwrap()).unwrap();
            assert_eq!(again, settings, "the web page saves what it read");
        }
        for bad in ["0", "-1", "many", "1.5"] {
            let error = read(&format!("max_rounds: {bad}")).unwrap_err();
            assert!(error.to_string().contains("unlimited"), "{bad}: {error}");
        }
        assert!(!Rounds::AtMost(2).allows_after(2));
        assert!(Rounds::AtMost(2).allows_after(1));
        assert!(Rounds::Unlimited.allows_after(500));
    }

    #[test]
    fn one_of_its_labels_is_enough() {
        let settings = read("labels: [needs-review, security]").unwrap();
        assert!(settings.wants(&["Needs-Review".into(), "bug".into()], &[]));
        assert!(!settings.wants(&["bug".into()], &[]));
    }

    #[test]
    fn a_request_counts_only_from_its_logins_and_adds_to_the_labels() {
        let settings = read("requested_from: [ann]").unwrap();
        assert!(settings.chosen());
        assert!(settings.wants(&[], &["bob".into(), "Ann".into()]));
        assert!(!settings.wants(&[], &["bob".into()]));
        assert!(
            !settings.wants(&["ann".into()], &[]),
            "a label is no request"
        );
        let both = read("{labels: [needs-review], requested_from: [ann]}").unwrap();
        assert!(both.wants(&["needs-review".into()], &["ann".into()]));
        assert!(!both.wants(&["needs-review".into()], &[]));
        assert!(!both.wants(&[], &["ann".into()]));
    }

    #[test]
    fn a_footer_names_the_author_and_goes_with_its_verdict() {
        let settings =
            read("footers: {approve: 'Approved, @{{author}}. {{author}} merges.', comment: ' '}")
                .unwrap();
        let text = |verdict| settings.footers.text(verdict, "ann");
        assert_eq!(
            text(Verdict::Approve).unwrap(),
            "Approved, @ann. ann merges."
        );
        assert_eq!(text(Verdict::RequestChanges), None, "not set");
        assert_eq!(text(Verdict::Comment), None, "blank");
        let gone = settings.footers.text(Verdict::Approve, "");
        assert_eq!(gone, None, "a deleted account has no name");
    }

    #[test]
    fn refuses_a_footer_that_would_go_out_wrong() {
        let error = read("footers: {approve: 'Hi @{{autor}}'}").unwrap_err();
        assert!(error.to_string().contains("{{author}}"), "{error}");
        assert!(read("footers: {reject: 'No'}").is_err(), "an unknown key");
        let of = |length| format!("footers: {{comment: '{}'}}", "x".repeat(length));
        assert!(read(&of(MAX_FOOTER)).is_ok());
        assert!(read(&of(MAX_FOOTER + 1)).is_err());
    }

    #[test]
    fn refuses_what_would_review_twice_or_never() {
        assert!(read("agents: [claude, claude]").is_err());
        assert!(read("labels: ['']").is_err());
        assert!(read("requested_from: [' ']").is_err());
        assert!(read("access: some").is_err(), "a typo gives no rights");
        assert!(read("label: needs-review").is_err(), "an unknown key");
    }
}
