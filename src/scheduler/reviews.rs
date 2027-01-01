//! Claiming the pull requests that people open, to review them
//! (`pr_review` in a project).

use super::{Intake, Scheduler, log};
use crate::{
    db::{NewReviewTicket, TicketQuery},
    forge::Pull,
    lifecycle::{Services, asked_again},
    settings::ProjectSettings,
    ticket::{Goal, Kind, Origin, State},
};
use anyhow::Result;
use std::{
    collections::BTreeSet,
    sync::{Mutex, PoisonError},
};

/// Since when `project` takes every pull request people open, starting now
/// when it did not. `None` when labels or review requests choose them: whoever
/// sets one asks for the review of that pull request, however old it is.
fn since(svc: &Services, project: &ProjectSettings) -> Result<Option<String>> {
    let kept = svc.store.reviews_since(&project.repo)?;
    let wanted = project.pr_review.enabled && !project.pr_review.chosen();
    let since = match (wanted, &kept) {
        (true, Some(_)) => return Ok(kept),
        (true, None) => Some(now()),
        (false, None) => return Ok(None),
        (false, Some(_)) => None,
    };
    svc.store
        .set_reviews_since(&project.repo, since.as_deref())?;
    Ok(since)
}

/// To the second, as GitHub writes when a pull request was opened: one opened
/// later in this second must not read as older.
pub(super) fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Whether `at`, a time as GitHub writes it, is before `since`. One that does
/// not read as a time is not.
pub(super) fn before(at: &str, since: &str) -> bool {
    let read = |t| chrono::DateTime::parse_from_rfc3339(t).ok();
    read(at)
        .zip(read(since))
        .is_some_and(|(at, since)| at < since)
}

/// Whether one of `labels` keeps the project from claiming anything.
pub(super) fn skipped(project: &ProjectSettings, labels: &[String]) -> bool {
    let skip = &project.intake.skip_labels;
    let skips = |l: &String| skip.iter().any(|s| s.eq_ignore_ascii_case(l));
    labels.iter().any(skips)
}

/// The projects told that their reviewing account is not one of their reviewers.
static NOT_A_REVIEWER: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Whether `project` reviews the bot's own pull requests: `pr_review.own`, with
/// a reviewing account whose reviews the ticket that opened one reads, as one of
/// `review.reviewers` when it names any. Told once when it is not.
async fn reviews_own(svc: &Services, project: &ProjectSettings) -> bool {
    if !svc.reviews_beside_work(project) {
        return false;
    }
    let reviewers = &project.review.reviewers;
    let why = match svc.reviewing_login().await {
        Ok(me) if reviewers.is_empty() || reviewers.iter().any(|r| r.eq_ignore_ascii_case(&me)) => {
            return true;
        }
        Ok(me) => format!("the reviewing account {me} is not one of review.reviewers"),
        Err(e) => format!("cannot read the reviewing account's login: {e:#}"),
    };
    let mut told = NOT_A_REVIEWER
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if told.insert(project.repo.clone()) {
        log(&format!(
            "{}: pr_review.own reviews nothing: {why}",
            project.repo
        ));
    }
    false
}

/// Whether the project's settings ask for a review of `pull` as it is now. The
/// bot's own pull requests only when the project reviews them (`own`).
fn asks_for_review(
    svc: &Services,
    (project, own): (&ProjectSettings, bool),
    pull: &Pull,
    since: Option<&str>,
) -> bool {
    let bot = svc.settings.daemon.bot_login.as_deref();
    pull.open
        && !pull.draft
        && (own || !bot.is_some_and(|b| pull.author.eq_ignore_ascii_case(b)))
        && !skipped(project, &pull.labels)
        && project
            .pr_review
            .wants(&pull.labels, &pull.requested_reviewers)
        && !since.is_some_and(|since| before(&pull.created_at, since))
}

impl Scheduler {
    /// Claim the pull requests to review. One request a poll for each project
    /// that reviews, which GitHub answers from its cache while nothing changed.
    pub(super) async fn claim_reviews(&self) -> Result<()> {
        if self.intake != Intake::Autonomous {
            return Ok(());
        }
        let svc = self.svc();
        for project in &svc.settings.projects {
            // Before anything can fail: what is opened from here on counts.
            let since = since(&svc, project)?;
            if !project.pr_review.enabled || !self.can_review(project) {
                continue;
            }
            match svc.forge.open_pulls(&project.repo).await {
                Ok(pulls) => claim_pulls(&svc, project, pulls, since.as_deref()).await?,
                Err(e) => log(&format!(
                    "{}: cannot list pull requests: {e:#}",
                    project.repo
                )),
            }
        }
        Ok(())
    }
}

/// Let go of the reviewed pull requests that may be reviewed anew. `pulls` are
/// those that ask for a review now.
async fn release_reviewed(svc: &Services, repo: &str, pulls: &[Pull]) -> Result<()> {
    for ticket in svc.store.held(repo, &Kind::PullRequest)? {
        let free = match pulls.iter().find(|p| p.number == ticket.number) {
            None => true,
            Some(pull) => match asked_again(svc, &ticket, &pull.requested_reviewers).await {
                Ok(asked) => asked,
                Err(e) => {
                    // The request stays, so the next poll looks again.
                    let what = "cannot tell whether another review was requested";
                    log(&format!("{}: {what}: {e:#}", ticket.reference()));
                    false
                }
            },
        };
        if free {
            svc.store.release_held(ticket.id)?;
        }
    }
    Ok(())
}

/// How many reviews of `repo` are at work: queued, running or blocked. One
/// that waits for its author (`AwaitingReview`) does not count, or a few
/// silent authors would stop the intake. Those a person claimed count too.
fn at_work(svc: &Services, repo: &str) -> Result<u32> {
    let states = State::ALL.into_iter();
    let states = states.filter(|s| !s.is_terminal() && *s != State::AwaitingReview);
    let query = TicketQuery {
        repo: Some(repo.to_owned()),
        goal: Some(Goal::Review.as_str().to_owned()),
        states: states.collect(),
        ..TicketQuery::default()
    };
    Ok(u32::try_from(svc.store.count_tickets(&query)?)?)
}

/// Claim what of `pulls`, all the open ones, asks for a review, oldest first,
/// up to `pr_review.max_open` reviews at work: the rest wait for a later poll.
/// One that was reviewed is held until it stops asking (its label or the review
/// request goes, it is a draft again, or it closes) or until someone asks the
/// bot's account for another review: asking anew then reviews it anew.
async fn claim_pulls(
    svc: &Services,
    project: &ProjectSettings,
    mut pulls: Vec<Pull>,
    since: Option<&str>,
) -> Result<()> {
    let repo = &project.repo;
    let own = reviews_own(svc, project).await;
    pulls.retain(|p| asks_for_review(svc, (project, own), p, since));
    pulls.sort_by_key(|p| p.number);
    release_reviewed(svc, repo, &pulls).await?;
    claim_each(svc, project, &pulls)
}

/// Claim each of `pulls` that is not held, in order, up to `pr_review.max_open`.
fn claim_each(svc: &Services, project: &ProjectSettings, pulls: &[Pull]) -> Result<()> {
    let repo = &project.repo;
    let most = project.pr_review.max_open;
    let mut working = if most.is_some() {
        at_work(svc, repo)?
    } else {
        0
    };
    for pull in pulls {
        if svc.store.is_held(repo, &Kind::PullRequest, pull.number)? {
            continue;
        }
        if most.is_some_and(|most| working >= most) {
            break;
        }
        // Not claimed when a ticket opened it or works on it.
        let new = NewReviewTicket {
            repo,
            pull,
            origin: Origin::Autonomous,
            beside_work: svc.reviews_beside_work(project),
        };
        if let Some(ticket) = svc.store.claim_review(&new)? {
            log(&format!("reviewing {}", ticket.reference()));
            working += 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
