//! Untrusted text goes through the prompt injection guard before an agent
//! reads it. Rejected text never reaches the agent.

use super::{Job, blocked, review::by_reviewer};
use crate::{
    forge::{Feedback, FeedbackKind, Issue, notice},
    guard::{Guard, Verdict, fingerprint},
    settings::{GuardInput, GuardOnError},
    ticket::PrRef,
};
use anyhow::Result;
use serde_json::json;

/// Text the guard did not let through.
pub(super) struct Rejection {
    /// Why, for the human: what was checked, the label and the score.
    pub reason: String,
    pub fingerprint: String,
}

/// How many fingerprints of passed text a ticket remembers.
const MAX_PASSED: usize = 500;

/// What the guard made of a text.
enum Screened {
    Pass,
    Reject(Rejection),
    /// The guard gave no answer: the error, for the human.
    Failed(String),
}

impl Job<'_> {
    /// Check `text`, an untrusted `input` described as `what`, with the guard.
    /// `None` means the text may reach the agent: the guard passed it, a
    /// human let it through, or the guard does not check this input. A
    /// guard that gave no answer stops the ticket, unless `on_error` is
    /// `allow`.
    pub(super) async fn screen(
        &mut self,
        input: GuardInput,
        what: &str,
        text: &str,
    ) -> Result<Option<Rejection>> {
        match Box::pin(self.ask_guard(input, what, text)).await? {
            Screened::Pass => Ok(None),
            Screened::Reject(rejection) => Ok(Some(rejection)),
            Screened::Failed(error) => match self.svc.settings.daemon.guard.on_error {
                GuardOnError::Allow => Ok(None),
                GuardOnError::Block => Err(blocked(format!(
                    "the prompt guard could not check {what}: {error}"
                ))),
            },
        }
    }

    /// Whether optional text, such as a comment, may reach the agent. Text
    /// the guard rejects, or cannot check while `on_error` is `block`, is
    /// left out instead of stopping the ticket: a third party must not be
    /// able to stop the work with a comment.
    pub(super) async fn passes_optional(
        &mut self,
        input: GuardInput,
        what: &str,
        text: &str,
    ) -> Result<bool> {
        match Box::pin(self.ask_guard(input, what, text)).await? {
            Screened::Pass => Ok(true),
            Screened::Reject(_) => Ok(false),
            Screened::Failed(_) => match self.svc.settings.daemon.guard.on_error {
                GuardOnError::Allow => Ok(true),
                GuardOnError::Block => {
                    self.log(&format!("left {what} out of the agent's context"));
                    Ok(false)
                }
            },
        }
    }

    /// Ask the guard about `text` and record its answer. Text that passed
    /// before is not checked again, so an unchanged comment costs no guard
    /// run and no event on every turn.
    async fn ask_guard(&mut self, input: GuardInput, what: &str, text: &str) -> Result<Screened> {
        if !self.svc.settings.daemon.guard.checks(input) || text.trim().is_empty() {
            return Ok(Screened::Pass);
        }
        let print = fingerprint(text);
        if self.ticket.guard_passed.contains(&print) {
            return Ok(Screened::Pass);
        }
        if self.ticket.guard_allowed.contains(&print) {
            let payload = json!({ "input": input, "what": what, "by": "human" });
            self.event("GUARD_ALLOWED", &payload)?;
            return Ok(Screened::Pass);
        }
        let Some(guard) = Guard::of(&self.svc.settings) else {
            return Ok(Screened::Pass);
        };
        // The built-in guard runs in the daemon; a custom command is spawned.
        // The services carry the in-process model only while it is the guard
        // the settings ask for (`Live::reload`).
        let verdict = match &self.svc.classifier {
            Some(loaded) => {
                let timeout = self.svc.settings.daemon.guard.timeout.0;
                Box::pin(loaded.check(text, timeout)).await
            }
            None => Box::pin(guard.check(text)).await,
        };
        let screened = self.judge_verdict(input, what, verdict, print.clone())?;
        if let Screened::Pass = &screened {
            self.remember_passed(print);
        }
        Ok(screened)
    }

    fn remember_passed(&mut self, print: String) {
        let passed = &mut self.ticket.guard_passed;
        passed.push(print);
        if passed.len() > MAX_PASSED {
            passed.drain(..passed.len() - MAX_PASSED);
        }
    }

    /// Record the guard's answer.
    fn judge_verdict(
        &self,
        input: GuardInput,
        what: &str,
        verdict: Result<Verdict>,
        fingerprint: String,
    ) -> Result<Screened> {
        match verdict {
            Ok(Verdict::Pass) => {
                self.event("GUARD_PASSED", &json!({ "input": input, "what": what }))?;
                Ok(Screened::Pass)
            }
            Ok(Verdict::Reject { why }) => {
                self.log(&format!("the guard rejected {what} ({why})"));
                let payload = json!({ "input": input, "what": what, "why": why });
                self.event("GUARD_REJECTED", &payload)?;
                Ok(Screened::Reject(Rejection {
                    reason: format!(
                        "the prompt guard flagged {what} as a possible prompt injection ({why}), \
                         so it was not given to the agent"
                    ),
                    fingerprint,
                }))
            }
            Err(e) => {
                let error = format!("{e:#}");
                self.log(&format!("the guard could not check {what}: {error}"));
                let payload = json!({ "input": input, "what": what, "error": error });
                self.event("GUARD_ERROR", &payload)?;
                Ok(Screened::Failed(error))
            }
        }
    }

    /// Check `text` and stop the ticket when the guard rejects it. A human
    /// who unblocks the ticket lets this exact text through.
    pub(super) async fn screen_or_block(
        &mut self,
        input: GuardInput,
        what: &str,
        text: &str,
    ) -> Result<()> {
        match Box::pin(self.screen(input, what, text)).await? {
            None => Ok(()),
            Some(rejection) => {
                self.ticket.guard_rejected = Some(rejection.fingerprint);
                self.save()?;
                Err(blocked(rejection.reason))
            }
        }
    }

    /// Check the issue's title and body, as the prompt gives them to the
    /// agent and as `issue`, just fetched, reads in its context files. The
    /// ticket takes the fetched title and body, which the prompt then
    /// gives, only once they pass: for Jira, whose body carries the
    /// comments, on every turn; otherwise after a human unblocked the
    /// ticket the guard stopped, maybe after editing the issue.
    pub(super) async fn screen_issue(&mut self, issue: &Issue) -> Result<()> {
        let refresh =
            self.ticket.subject().body_has_comments() || !self.ticket.guard_allowed.is_empty();
        let now = format!("{}\n\n{}", issue.title, issue.body);
        if self.svc.settings.daemon.guard.checks(GuardInput::Issue) {
            let text = format!("{}\n\n{}", self.ticket.title, self.ticket.body);
            if refresh || text == now {
                self.screen_or_block(GuardInput::Issue, "the issue", &now)
                    .await?;
            } else {
                self.screen_or_block(GuardInput::Issue, "the issue", &text)
                    .await?;
                self.screen_or_block(GuardInput::Issue, "the issue as it reads now", &now)
                    .await?;
            }
        }
        if refresh && (self.ticket.title != issue.title || self.ticket.body != issue.body) {
            self.ticket.title.clone_from(&issue.title);
            self.ticket.body.clone_from(&issue.body);
            self.save()?;
        }
        Ok(())
    }

    /// Keep the optional items, such as comments, whose text may reach the
    /// agent. A rejected item, or one the guard could not check, is left
    /// out, and its event says so: one comment must not stop the ticket for
    /// everyone else.
    pub(super) async fn keep_passed<T>(
        &mut self,
        input: GuardInput,
        items: Vec<T>,
        what: impl Fn(&T) -> String,
        text: impl Fn(&T) -> &str,
    ) -> Result<Vec<T>> {
        let mut kept = Vec::with_capacity(items.len());
        for item in items {
            if Box::pin(self.passes_optional(input, &what(&item), text(&item))).await? {
                kept.push(item);
            }
        }
        Ok(kept)
    }

    /// Keep the feedback the guard lets through. Rejected text never reaches
    /// the agent. A failed check's is answered and handled. A reviewer's stays
    /// pending, since the guard may be wrong about a person the project
    /// listens to: the ticket stops on it once nothing else is left to
    /// address, and a person decides (`hold`).
    pub(super) async fn screen_feedback(
        &mut self,
        pr: &PrRef,
        feedback: Vec<Feedback>,
    ) -> Result<Vec<Feedback>> {
        let mut kept = Vec::with_capacity(feedback.len());
        let mut held = None;
        // Left by a stop that was not saved.
        self.ticket.forget_rejected();
        for item in feedback {
            // Amaru wrote the text of a conflict itself.
            if item.kind == FeedbackKind::Conflict {
                kept.push(item);
                continue;
            }
            let what = format!("{:?} `{}` by {}", item.kind, item.id, item.author);
            let Some(rejection) =
                Box::pin(self.screen(GuardInput::Review, &what, &item.body)).await?
            else {
                kept.push(item);
                continue;
            };
            if by_reviewer(self.project, &item) {
                held.get_or_insert((item, rejection));
            } else {
                self.turn_down(pr, &item, &rejection).await?;
            }
        }
        match held {
            // Work on the branch goes through the checks and is pushed first:
            // the next poll finds the item again.
            Some((item, rejection)) if kept.is_empty() && !self.ticket.recheck.is_due() => {
                Err(self.hold(item, rejection)?)
            }
            _ => Ok(kept),
        }
    }

    /// Mark a rejected item handled, and say so where it was left.
    async fn turn_down(
        &mut self,
        pr: &PrRef,
        item: &Feedback,
        rejection: &Rejection,
    ) -> Result<()> {
        self.ticket.handled_feedback.push(item.id.clone());
        self.save()?;
        let note = format!(
            "{}: {}. A maintainer can restate it in a new comment.",
            notice::REJECTED,
            rejection.reason
        );
        super::review::reply(self.svc, &pr.repo, pr.number, item, &note).await
    }

    /// Keep a reviewer's rejected item on the ticket for a person to read; the
    /// error that stops the ticket. Its text is not in the reason, which is
    /// posted in public and given to the agent with later guidance.
    fn hold(&mut self, item: Feedback, rejection: Rejection) -> Result<anyhow::Error> {
        self.ticket.review = None;
        self.ticket.guard_rejected = Some(rejection.fingerprint);
        self.ticket.guard_held = Some(Box::new(item));
        self.save()?;
        // A tracker whose comments nobody reads must not be told to use them.
        let comment = match self.project.provider().reads_answers() {
            true => {
                " A comment here adds directions, and the ticket then waits for this decision again."
            }
            false => "",
        };
        Ok(blocked(format!(
            "{}. Its text is on the ticket's page. Once unblocked, the ticket gives it to the \
             agent.{comment}",
            rejection.reason
        )))
    }
}
