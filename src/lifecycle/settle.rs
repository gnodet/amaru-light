//! Judging the agent's report before acting on it. An agent that says it
//! is blocked must say why a person has to act; a reason the daemon or the
//! agent can handle itself (pushing, pull requests, rebases, conflicts,
//! checks) is challenged in the same session before the ticket stops.

use super::{Job, blocked, turn::Session};
use crate::{
    contract::{Blocker, Report, Status},
    ticket::{Goal, State},
};
use anyhow::Result;
use serde_json::json;

/// How many times a report that stops the ticket is sent back to the agent
/// before the daemon accepts it.
pub const MAX_CHALLENGES: u32 = 2;

/// The kinds of blocker that need a person.
pub const BLOCKER_KINDS: [&str; 4] = ["decision", "access", "external", "unsafe"];

/// Words that mark a reason as one the daemon or the agent handles: Amaru
/// pushes and publishes, the agent rebases and fixes, and checks that only
/// run after the push are run by Amaru.
const MECHANICAL: [&str; 16] = [
    "push",
    "pull request",
    "gh pr",
    "open a pr",
    "create a pr",
    "opening a pr",
    "rebase",
    "merge conflict",
    "conflicts with the base",
    "conflicts with main",
    "conflicts with master",
    "not published",
    "publish the branch",
    "only run in",
    "only runs in",
    "after the push",
];

/// Words that mark a reason as waiting for the code under test to merge.
/// In a project that writes tests for another repository, that code is
/// normally an open pull request whose head Amaru's checks build, so its
/// merge is never something to wait for.
const UNMERGED: [&str; 12] = [
    "not merged",
    "unmerged",
    "isn't merged",
    "be merged",
    "gets merged",
    "until it merges",
    "is open",
    "still open",
    "default branch",
    "into main",
    "main does not",
    "main doesn't",
];

/// Why a report that stops the ticket is not accepted, if it is not.
/// `tests_for` is the repository a tests project writes tests for.
pub fn objection(report: &Report, tests_for: Option<&str>) -> Option<String> {
    if report.status == Status::Done {
        return None;
    }
    let blocker = report.blocker.as_ref();
    if report.status == Status::Blocked
        && let Some(why) = missing_blocker(blocker)
    {
        return Some(why);
    }
    let text = [
        report.summary.as_str(),
        report.question.as_deref().unwrap_or_default(),
        blocker.map_or("", |b| b.detail.as_str()),
    ]
    .join("\n")
    .to_lowercase();
    if let Some(from) = tests_for
        && let Some(word) = UNMERGED.iter().find(|w| text.contains(*w))
    {
        return Some(format!(
            "its reason is about \"{word}\": the code under test in {from} is normally a pull request that is not merged yet, and Amaru's checks build it from its head. Write the tests against that head and report \"done\": Amaru opens the pull request"
        ));
    }
    MECHANICAL.iter().find(|w| text.contains(*w)).map(|word| {
        format!(
            "its reason is about \"{word}\": that is handled by Amaru or by you, never a reason for a person to step in"
        )
    })
}

/// Why a "blocked" report's blocker does not say what a person must do.
fn missing_blocker(blocker: Option<&Blocker>) -> Option<String> {
    let Some(blocker) = blocker else {
        return Some(
            "it reports \"blocked\" without a \"blocker\" saying what a person must do".into(),
        );
    };
    let kind = blocker.kind.trim().to_lowercase();
    if BLOCKER_KINDS.contains(&kind.as_str()) {
        return None;
    }
    Some(format!(
        "\"{}\" is not a kind of blocker: it must be one of {}",
        blocker.kind,
        BLOCKER_KINDS.join(", ")
    ))
}

/// The reason the ticket stops with, for the person who has to act.
fn reason(report: &Report, challenges: u32) -> String {
    let mut text = match &report.blocker {
        Some(Blocker { kind, detail, .. }) if !detail.trim().is_empty() => {
            format!(
                "{} ({}): {}",
                report.summary.trim(),
                kind.trim(),
                detail.trim()
            )
        }
        _ => report.summary.trim().to_owned(),
    };
    let tried: Vec<String> = report
        .blocker
        .iter()
        .flat_map(|b| &b.tried)
        .map(|t| format!("- {}", t.trim()))
        .collect();
    if !tried.is_empty() {
        text.push_str(&format!("\n\nThe agent tried:\n{}", tried.join("\n")));
    }
    if challenges > 0 {
        text.push_str(&format!(
            "\n\nAmaru sent this back to the agent {challenges} time(s) before accepting it."
        ));
    }
    text
}

impl Job<'_> {
    /// Act on the agent's report: `None` to go on to the step's normal next
    /// state, `Some(state)` when a struggling level escalated and the ticket
    /// resumes there (#31), else the stop it asks for.
    pub(super) async fn accept(&mut self, report: Report) -> Result<Option<State>> {
        let (report, challenges) = self.settle(report).await?;
        self.conclude(report, challenges).await
    }

    /// Send a report that stops the ticket for a reason the agent or the
    /// daemon can handle back to the agent, up to `MAX_CHALLENGES` times.
    /// Returns the last report and how many times it was challenged.
    pub(super) async fn settle(&mut self, mut report: Report) -> Result<(Report, u32)> {
        if self.ticket.goal() != Goal::Implement {
            return Ok((report, 0));
        }
        let mut challenges = 0;
        while challenges < MAX_CHALLENGES {
            let Some(why) = objection(&report, self.project.tests_for()) else {
                break;
            };
            challenges += 1;
            self.log(&format!("sending the agent's report back: {why}"));
            self.event(
                "REPORT_CHALLENGED",
                &json!({ "why": why, "status": format!("{:?}", report.status),
                         "summary": report.summary, "round": challenges }),
            )?;
            let prompt = self.svc.prompts.render("challenge", &[("why", &why)]);
            let agent = self.agent()?;
            report = self.turn(&agent, &prompt, Session::Ticket).await?;
        }
        Ok((report, challenges))
    }

    /// Record the report; `Some(state)` when a struggling level escalated and
    /// the ticket resumes there (#31), `None` when it is done, an error when
    /// its status stops the ticket.
    pub(super) async fn conclude(
        &mut self,
        report: Report,
        challenges: u32,
    ) -> Result<Option<State>> {
        self.ticket.summary = Some(report.summary.clone());
        self.ticket.complete = report.complete;
        // Only `true` counts here: a turn that fixes a check or answers a
        // review may leave `complete` out, which reads as false.
        if report.status == Status::Done && report.complete {
            self.ticket.partial_in = None;
        }
        for assumption in &report.assumptions {
            if !self.ticket.assumptions.contains(assumption) {
                self.ticket.assumptions.push(assumption.clone());
            }
        }
        self.save()?;
        self.verdict(report, challenges).await
    }

    /// `Some(state)` when a struggling level escalated and the ticket resumes
    /// there (#31), `None` when the report is done, an error when its status
    /// stops the ticket.
    pub(super) async fn verdict(
        &mut self,
        report: Report,
        challenges: u32,
    ) -> Result<Option<State>> {
        match report.status {
            Status::Done => Ok(None),
            Status::Blocked => {
                // An implement turn challenged to exhaustion is a struggling
                // level: redo it at a stronger one before blocking (#31). Only
                // while implementing or fixing checks, not during a review.
                if challenges >= MAX_CHALLENGES
                    && matches!(self.ticket.state, State::Implementing | State::Checking)
                    && let Some(next) = Box::pin(self.escalate("challenged to exhaustion")).await?
                {
                    return Ok(Some(next));
                }
                Err(blocked(reason(&report, challenges)))
            }
            Status::NeedsClarification => {
                let question = report.question.clone().unwrap_or(report.summary);
                let body =
                    format!("Amaru needs clarification before it can continue:\n\n{question}");
                let (repo, number) = (self.ticket.repo.clone(), self.ticket.number);
                self.svc.source.comment(&repo, number, &body).await?;
                Err(blocked(format!("waiting for an answer: {question}")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(status: Status, summary: &str, blocker: Option<(&str, &str)>) -> Report {
        Report {
            status,
            summary: summary.into(),
            complete: false,
            assumptions: Vec::new(),
            files: Vec::new(),
            blocker: blocker.map(|(kind, detail)| Blocker {
                kind: kind.into(),
                detail: detail.into(),
                tried: Vec::new(),
            }),
            question: None,
            replies: Vec::new(),
            handover: None,
        }
    }

    #[test]
    fn done_is_never_challenged() {
        let done = report(Status::Done, "Pushed nothing, Amaru will push", None);
        assert_eq!(objection(&done, None), None);
    }

    #[test]
    fn a_block_needs_a_known_kind_of_blocker() {
        let bare = report(Status::Blocked, "Cannot go on", None);
        assert!(
            objection(&bare, None)
                .unwrap()
                .contains("without a \"blocker\"")
        );
        let odd = report(Status::Blocked, "Cannot go on", Some(("tired", "x")));
        assert!(
            objection(&odd, None)
                .unwrap()
                .contains("not a kind of blocker")
        );
        let real = report(
            Status::Blocked,
            "The issue asks for two incompatible APIs",
            Some(("decision", "Pick v1 or v2 of the endpoint")),
        );
        assert_eq!(objection(&real, None), None);
    }

    #[test]
    fn mechanical_reasons_are_challenged() {
        let push = report(
            Status::Blocked,
            "Amaru must publish the branch because pushing was explicitly prohibited.",
            Some(("access", "I may not push")),
        );
        assert!(objection(&push, None).unwrap().contains("push"));
        let conflict = report(
            Status::Blocked,
            "Stopped",
            Some(("external", "The branch has a merge conflict with main")),
        );
        assert!(objection(&conflict, None).is_some());
        let mut question = report(Status::NeedsClarification, "Unsure", None);
        question.question = Some("Should I open a PR for this?".into());
        assert!(objection(&question, None).is_some());
    }

    #[test]
    fn a_tests_project_never_waits_for_the_code_under_test_to_merge() {
        // As a tests bot reported it for an open pull request.
        let unmerged = report(
            Status::Blocked,
            "Wanaku's default branch does not contain the authentication-boundary setting from PR #2352.",
            Some((
                "external",
                "Merge wanaku-ai/wanaku#2352 into Wanaku main so the behavior can be tested.",
            )),
        );
        let why = objection(&unmerged, Some("wanaku-ai/wanaku")).unwrap();
        assert!(why.contains("default branch"), "{why}");
        assert!(why.contains("wanaku-ai/wanaku"), "{why}");
        // Elsewhere, waiting on another change can be a real blocker.
        assert_eq!(objection(&unmerged, None), None);
    }

    #[test]
    fn the_reason_names_the_kind_what_was_tried_and_the_challenges() {
        let mut r = report(
            Status::Blocked,
            "Needs a token",
            Some(("access", "Add SONAR_TOKEN to the environment")),
        );
        r.blocker.as_mut().unwrap().tried = vec!["Ran without it".into()];
        let text = reason(&r, 2);
        assert!(text.starts_with("Needs a token (access): Add SONAR_TOKEN"));
        assert!(text.contains("- Ran without it"));
        assert!(text.contains("2 time(s)"));
    }
}
