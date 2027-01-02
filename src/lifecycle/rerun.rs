//! A second try for failed CI jobs before the agent looks at them.
//!
//! A job often fails for a reason that is not in the change, such as a
//! download that timed out. Like a failed local check, it runs once more
//! before a turn is spent on it. The forge counts the attempts of a run, so a
//! run that anybody already repeated is not repeated again.

use super::Services;
use crate::{
    forge::{CiRun, CiStatus, Feedback, FeedbackKind, Refused},
    ticket::Ticket,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use std::collections::BTreeSet;

/// The repository of the CI runs on the ticket's pull request: the fork's
/// while the pull request is still inside it, the ticket's own for a build.
/// `awaited` asks nothing when the ticket has none.
fn runs_repo(ticket: &Ticket) -> &str {
    ticket.pr_repo().unwrap_or(&ticket.repo)
}

/// How long a run may still show its first attempt after the first request to
/// start it again, before the agent looks at it all the same.
const START_WITHIN: Duration = Duration::minutes(10);

/// What came of asking for the second attempt of a run, and when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asked {
    Taken(DateTime<Utc>),
    /// The first request that failed for a reason that may pass.
    Failed(DateTime<Utc>),
}

/// What to do about one failed run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Next {
    /// The agent should look at it.
    Fix,
    /// Its result is not final yet.
    Wait,
    Rerun,
}

/// `asked` is what the daemon did about the second attempt so far.
pub(super) fn next(run: CiRun, asked: Option<Asked>, now: DateTime<Utc>) -> Next {
    let recent = |at| now - at < START_WITHIN;
    match (run.status, run.attempt, asked) {
        (CiStatus::Running, ..) => Next::Wait,
        (CiStatus::Completed, 1, None) => Next::Rerun,
        // GitHub took the request and does not show the attempt yet.
        (CiStatus::Completed, 1, Some(Asked::Taken(at))) if recent(at) => Next::Wait,
        (CiStatus::Completed, 1, Some(Asked::Failed(at))) if recent(at) => Next::Rerun,
        _ => Next::Fix,
    }
}

/// The CI runs behind the feedback, when it is nothing but failed jobs that
/// can run again. Anything else, a person's review above all, is acted on at
/// once.
fn failed_runs(feedback: &[Feedback]) -> Option<BTreeSet<u64>> {
    feedback
        .iter()
        .map(|f| f.ci_run.filter(|_| f.kind == FeedbackKind::FailedCheck))
        .collect()
}

/// Whether the failed CI jobs in `feedback` get another try before the agent
/// acts on them: the ticket then keeps waiting for the review, and a later
/// poll sees how they ended. Runs that are over get their failed jobs started
/// again, each once. One read per failed run and poll, and one write per run,
/// or one per poll for a few minutes while GitHub does not take it. An account
/// known to lack write access asks for nothing.
pub(super) async fn awaited(
    svc: &Services,
    ticket: &Ticket,
    commit: &str,
    feedback: &[Feedback],
) -> Result<bool> {
    let Some(runs) = failed_runs(feedback) else {
        return Ok(false);
    };
    // A fork-first ticket that lost its fork has no runs to ask about.
    let Some(repo) = ticket.pr_repo() else {
        return Ok(false);
    };
    if svc.below_write(repo).await {
        return Ok(false);
    }
    match second_try(svc, ticket, commit, &runs).await {
        Err(e) if refused(&e) => {
            report_skipped(svc, ticket, &format!("{e:#}"))?;
            Ok(false)
        }
        // Anything else says nothing about the runs: the next poll asks again.
        result => result,
    }
}

async fn second_try(
    svc: &Services,
    ticket: &Ticket,
    commit: &str,
    runs: &BTreeSet<u64>,
) -> Result<bool> {
    let mut again = Vec::new();
    for &run in runs {
        let found = svc.forge.ci_run(runs_repo(ticket), run).await?;
        match next(found, asked(svc, ticket, run)?, Utc::now()) {
            Next::Fix => return Ok(false),
            Next::Wait => {}
            Next::Rerun => again.push(run),
        }
    }
    for run in again {
        start_again(svc, ticket, commit, run).await?;
    }
    Ok(true)
}

/// Ask for the second attempt of `run` and record what came of it. A request
/// that failed for a reason that may pass is an error, and the next poll makes
/// it again.
pub(super) async fn start_again(
    svc: &Services,
    ticket: &Ticket,
    commit: &str,
    run: u64,
) -> Result<()> {
    match svc.forge.rerun_failed_jobs(runs_repo(ticket), run).await {
        Ok(()) => {}
        // An earlier request came through and its answer did not, or a person
        // was faster.
        Err(e) if already_running(&e) => {}
        Err(e) => {
            if !refused(&e) && asked(svc, ticket, run)?.is_none() {
                let payload = json!({ "commit": commit, "run": run, "error": format!("{e:#}") });
                svc.store.event(ticket.id, "CI_RERUN_FAILED", &payload)?;
            }
            return Err(e);
        }
    }
    crate::scheduler::log(&format!(
        "{}: CI run {run} failed: started its failed jobs again",
        ticket.reference()
    ));
    let payload = json!({ "commit": commit, "run": run });
    svc.store.event(ticket.id, "CI_RERUN", &payload)
}

/// What the daemon did about the second attempt of `run` so far.
pub(super) fn asked(svc: &Services, ticket: &Ticket, run: u64) -> Result<Option<Asked>> {
    if let Some(at) = first_event(svc, ticket, "CI_RERUN", run)? {
        return Ok(Some(Asked::Taken(at)));
    }
    Ok(first_event(svc, ticket, "CI_RERUN_FAILED", run)?.map(Asked::Failed))
}

/// The time of the first event of `kind` about `run`.
fn first_event(
    svc: &Services,
    ticket: &Ticket,
    kind: &str,
    run: u64,
) -> Result<Option<DateTime<Utc>>> {
    let events = svc.store.events_of_kind(ticket.id, kind)?;
    let Some(event) = events.iter().find(|e| e.payload["run"] == run) else {
        return Ok(None);
    };
    let at = DateTime::parse_from_rfc3339(&event.at)
        .with_context(|| format!("event {} has no valid time", event.id))?;
    Ok(Some(at.to_utc()))
}

/// Whether GitHub refused to start the run again because it is running.
fn already_running(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Refused>()
        .is_some_and(|r| r.message.to_lowercase().contains("already running"))
}

/// Whether the forge will not repeat the run however often it is asked: the
/// token lacks the permission, or the run is too old or gone. A rate limit,
/// which GitHub also answers with 403, passes. Promotion asks it about a
/// comment the same way (a locked issue).
pub(super) fn refused(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Refused>().is_some_and(|r| {
        matches!(r.status, 403 | 404 | 410 | 422)
            && !r.message.to_lowercase().contains("rate limit")
    })
}

/// Say once per ticket that failed CI goes to the agent without a second try.
pub(super) fn report_skipped(svc: &Services, ticket: &Ticket, why: &str) -> Result<()> {
    let said = svc.store.events_of_kind(ticket.id, "CI_RERUN_SKIPPED")?;
    if !said.is_empty() {
        return Ok(());
    }
    crate::scheduler::log(&format!(
        "{}: cannot start failed CI jobs again: {why}",
        ticket.reference()
    ));
    let payload = json!({ "error": why });
    svc.store.event(ticket.id, "CI_RERUN_SKIPPED", &payload)?;
    Ok(())
}

#[cfg(test)]
mod tests;
