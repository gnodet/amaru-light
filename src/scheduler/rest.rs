//! The rest a ticket takes after an error, and what a person says that ends it
//! early.

use super::{Scheduler, lock, log, maintain};
use crate::{
    db::CommentCursor,
    lifecycle::{Services, new_reviews},
    ticket::{Goal, Ticket},
};
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::json;
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

/// The errors in a row of one ticket, and when it may run again.
#[derive(Clone, Debug, Default)]
pub struct Errors {
    count: u32,
    rest: Option<Rest>,
    /// When the first try that failed began: guidance and comments from before
    /// it are no reason to try again.
    since: String,
    /// The comments on the item taken since then.
    comments: CommentCursor,
    /// The guidance, reviews and comments that ended a rest already. Each does
    /// so once: a ticket that fails before the agent has them rests again.
    heard: HashSet<String>,
}

/// One rest, until the ticket is tried again.
#[derive(Clone, Debug)]
struct Rest {
    retry_at: Instant,
    /// `retry_at` as a time to show.
    until: String,
    /// The error before it.
    error: String,
}

/// Why a ticket rests, for its page.
#[derive(Debug, Serialize)]
pub struct Resting {
    /// How many errors there were in a row.
    errors: u32,
    /// The last one.
    error: String,
    /// When the ticket is tried again.
    until: String,
    /// Whether what a reviewer says ends the rest.
    hears_reviewers: bool,
}

impl Errors {
    /// Count one more error, of a try that began at `began`, and rest for the
    /// pause `pauses` has for it. The number of errors in a row, and the pause,
    /// or none when they are used up.
    pub(super) fn add(
        &mut self,
        error: &anyhow::Error,
        began: &str,
        pauses: &[Duration],
    ) -> (u32, Option<Duration>) {
        if self.since.is_empty() {
            began.clone_into(&mut self.since);
            began.clone_into(&mut self.comments.at);
        }
        let index = usize::try_from(self.count).unwrap_or(usize::MAX);
        self.count += 1;
        let pause = pauses.get(index).copied();
        self.rest = pause.map(|pause| Rest {
            retry_at: Instant::now() + pause,
            until: (chrono::Utc::now() + pause).to_rfc3339(),
            error: format!("{error:#}"),
        });
        (self.count, pause)
    }

    fn rested(&self) -> bool {
        let rest = self.rest.as_ref();
        rest.is_some_and(|r| r.retry_at <= Instant::now())
    }
}

impl Services {
    /// The rest `ticket` takes after an error, if it does.
    pub fn rests(&self, ticket: &Ticket) -> Option<Resting> {
        if !ticket.state.needs_slot() {
            return None;
        }
        let errors = lock(&self.errors);
        let errors = errors.get(&ticket.id)?;
        let rest = errors.rest.as_ref()?;
        Some(Resting {
            errors: errors.count,
            error: rest.error.clone(),
            until: rest.until.clone(),
            hears_reviewers: self.hears_reviewers(ticket),
        })
    }

    /// Whether a reviewer has a place to say something that the ticket hears.
    fn hears_reviewers(&self, ticket: &Ticket) -> bool {
        let Some(project) = self.settings.project(&ticket.repo) else {
            return false;
        };
        let pull = ticket.number_is_pr() || ticket.has_pr();
        !project.review.reviewers.is_empty()
            && ticket.goal() != Goal::Review
            && (pull || project.provider().reads_answers())
    }
}

/// What a person said while a ticket rested.
struct Heard {
    /// What it was, for the ticket's page.
    what: &'static str,
    ids: Vec<String>,
    /// Where the comments on the item are read up to, when it was those.
    comments: Option<CommentCursor>,
}

impl Heard {
    fn new(what: &'static str, ids: Vec<String>) -> Option<Self> {
        (!ids.is_empty()).then_some(Self {
            what,
            ids,
            comments: None,
        })
    }
}

impl Scheduler {
    /// Whether the ticket rests after an error, and must not start yet. A rest
    /// lasts until the poll after its time (`end_rested`), however the
    /// scheduler is woken before.
    pub(super) fn resting(&self, id: i64) -> bool {
        let errors = lock(&self.errors);
        errors.get(&id).is_some_and(|e| e.rest.is_some())
    }

    /// Whether the time of the ticket's rest is over. Not while it waits for a
    /// usage limit: what a person says meanwhile is read after that.
    pub(super) fn rested(&self, ticket: &Ticket) -> bool {
        let rested = lock(&self.errors)
            .get(&ticket.id)
            .is_some_and(Errors::rested);
        rested && !self.waits_for_limit(ticket)
    }

    /// Let a ticket whose rest is over start, its errors in a row as they were.
    pub(super) fn end_rested(&self, id: i64) {
        if let Some(errors) = lock(&self.errors).get_mut(&id) {
            errors.rest = None;
        }
    }

    /// Start a ticket that rests after an error at once when a person said
    /// something since: a reviewer's comment on its issue, which becomes guidance
    /// as it does for a blocked ticket, guidance, or a review. Not while it waits
    /// for a usage limit, where another turn would only fail too. Each poll of
    /// such a ticket reads the comments, and its pull request once it has one,
    /// also the one that ends the rest: a comment made just before is not lost.
    pub(super) async fn hear(&self, ticket: &Ticket) -> Result<()> {
        let errors = lock(&self.errors).get(&ticket.id).cloned();
        let Some(errors) = errors.filter(|e| e.rest.is_some()) else {
            return Ok(());
        };
        if self.waits_for_limit(ticket) {
            return Ok(());
        }
        let mut heard = self.new_comments(ticket, &errors).await?;
        if heard.is_none() {
            heard = self.new_guidance(ticket, &errors)?;
        }
        if heard.is_none() {
            heard = self.new_review(ticket, &errors).await?;
        }
        heard.map_or(Ok(()), |heard| self.end_rest(ticket, heard))
    }

    fn new_guidance(&self, ticket: &Ticket, errors: &Errors) -> Result<Option<Heard>> {
        let pending = self.svc().store.pending_guidance(ticket.id)?;
        let new = pending.iter().filter(|g| g.at > errors.since);
        let ids = new.map(|g| format!("guidance-{}", g.id));
        let ids = ids.filter(|id| !errors.heard.contains(id)).collect();
        Ok(Heard::new("guidance", ids))
    }

    /// Take the reviewers' new comments on the ticket's issue as guidance. Those
    /// on a pull request are its feedback (`new_review`).
    async fn new_comments(&self, ticket: &Ticket, errors: &Errors) -> Result<Option<Heard>> {
        if ticket.number_is_pr() {
            return Ok(None);
        }
        let svc = self.svc();
        let project = svc.settings.project(&ticket.repo);
        let reviewers = &project.context("unknown project")?.review.reviewers;
        let read = &errors.comments;
        let replies = maintain::replies(&svc, ticket, reviewers, &read.at, Some(read)).await?;
        let Some((by, text)) = maintain::guidance_of(&replies) else {
            return Ok(None);
        };
        if !crate::actions::guide_at_work(&svc, ticket.id, &text, &by)? {
            // Cancelled meanwhile.
            return Ok(None);
        }
        let pending = svc.store.pending_guidance(ticket.id)?;
        Ok(Some(Heard {
            what: "comment",
            ids: pending
                .iter()
                .map(|g| format!("guidance-{}", g.id))
                .collect(),
            comments: Some(maintain::advance(Some(read.clone()), &replies)?),
        }))
    }

    /// Reviews carry no time here: one from before the first error that the
    /// ticket has not taken up yet ends a rest too, once.
    async fn new_review(&self, ticket: &Ticket, errors: &Errors) -> Result<Option<Heard>> {
        let found = new_reviews(&self.svc(), ticket).await?;
        let new = found.into_iter().filter(|id| !errors.heard.contains(id));
        Ok(Heard::new("review", new.collect()))
    }

    /// Let the ticket go on now, its errors forgotten.
    fn end_rest(&self, ticket: &Ticket, heard: Heard) -> Result<()> {
        let by = heard.what;
        if let Some(errors) = lock(&self.errors).get_mut(&ticket.id) {
            errors.count = 0;
            errors.rest = None;
            errors.heard.extend(heard.ids);
            if let Some(comments) = heard.comments {
                errors.comments = comments;
            }
        }
        log(&format!(
            "{}: new {by}; trying again now",
            ticket.reference()
        ));
        self.svc()
            .store
            .event(ticket.id, "REST_ENDED", &json!({ "by": by }))
    }
}

#[cfg(test)]
mod tests;
