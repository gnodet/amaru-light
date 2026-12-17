//! Watching the builds of a project's base branch (`intake.broken_builds`): one
//! that fails gets a ticket, whose workflow decides what comes of it.

use super::log;
use crate::{
    db::BrokenBuild,
    forge::{Build, BuildResult, is_not_found},
    lifecycle::{Services, describe_build},
    settings::ProjectSettings,
    ticket::{Kind, State, Ticket},
};
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};

/// A run older than this gets no ticket: turning the setting on does not dig up
/// the last failure of a workflow nobody uses any more.
const RECENT: Duration = Duration::days(7);

/// Follow the newest builds of `project`'s base branch, and claim those that
/// failed. A build that cannot be read is logged, and looked at again in the
/// next poll.
///
/// Three requests a poll, and one for each issue that reports a build and is
/// open, which GitHub answers from its cache while nothing changed.
pub(super) async fn claim(svc: &Services, project: &ProjectSettings) {
    if !project.intake.broken_builds {
        return;
    }
    let repo = &project.repo;
    let builds = match svc.forge.builds(repo, &project.base_branch).await {
        Ok(builds) => builds,
        Err(e) => return log(&format!("{repo}: cannot list the builds: {e:#}")),
    };
    for build in builds {
        let name = build.name.clone();
        if let Err(e) = follow(svc, project, build).await {
            log(&format!("{repo}: cannot follow the build {name}: {e:#}"));
        }
    }
}

fn save(svc: &Services, repo: &str, workflow: u64, build: BrokenBuild) -> Result<()> {
    let mut all = svc.store.broken_builds(repo)?;
    if all.get(&workflow) == Some(&build) {
        return Ok(());
    }
    all.insert(workflow, build);
    svc.store.save_broken_builds(repo, &all)
}

fn is_recent(build: &Build) -> bool {
    // One that does not read as a time is taken for a new one.
    DateTime::parse_from_rfc3339(&build.created_at)
        .map_or(true, |at| Utc::now() - at.to_utc() < RECENT)
}

/// What the last ticket about a workflow says of its next failure.
enum Last {
    /// The ticket, or the issue it opened, is open: it is about that failure too.
    Open,
    /// It ended without a fix: nothing new to do until the workflow passes.
    GaveUp,
    /// It is over, and so is what it was about.
    Settled,
}

/// Do what the newest run of one CI workflow asks for.
async fn follow(svc: &Services, project: &ProjectSettings, build: Build) -> Result<()> {
    let (repo, workflow) = (&project.repo, build.workflow);
    let mut all = svc.store.broken_builds(repo)?;
    let mut known = all.remove(&workflow).unwrap_or_default();
    // An older run is the newest one that counts once those after it were
    // cancelled or deleted: it says nothing about what is known since.
    if build.id < known.covered {
        return Ok(());
    }
    let ticket = known.ticket.map(|id| svc.store.get(id)).transpose()?;
    let ticket = ticket.flatten();
    let last = last(svc, ticket.as_ref()).await?;
    match (last, build.result) {
        // It may be the build of the merge that is about to close the issue.
        (Last::Open, BuildResult::Open) => return Ok(()),
        (Last::Open, result) => {
            known.covered = known.covered.max(build.id);
            if let Some(ticket) = ticket.filter(|_| result == BuildResult::Passed) {
                close_report(svc, &ticket, &build).await?;
            }
        }
        (_, BuildResult::Passed) => {
            known.ticket = None;
            // The runs before it are fixed. It can still fail when started again.
            known.covered = known.covered.max(build.id.saturating_sub(1));
        }
        (Last::Settled, BuildResult::Failed) if build.id > known.covered && is_recent(&build) => {
            return claim_one(svc, project, build).await;
        }
        _ => return Ok(()),
    }
    save(svc, repo, workflow, known)
}

async fn last(svc: &Services, ticket: Option<&Ticket>) -> Result<Last> {
    let Some(ticket) = ticket else {
        return Ok(Last::Settled);
    };
    if !ticket.state.is_terminal() {
        return Ok(Last::Open);
    }
    let Some(item) = ticket.forge_item() else {
        let merged = ticket.state == State::Done && ticket.has_pr();
        let passed = ticket.build().is_some_and(|b| b.passed);
        let over = merged || passed;
        return Ok(if over { Last::Settled } else { Last::GaveUp });
    };
    match svc.source.issue(&item.repo, item.number).await {
        Ok(issue) if issue.open => Ok(Last::Open),
        Ok(_) => Ok(Last::Settled),
        // Deleted, or moved to another repository.
        Err(e) if is_not_found(&e) => Ok(Last::Settled),
        Err(e) => Err(e),
    }
}

async fn claim_one(svc: &Services, project: &ProjectSettings, build: Build) -> Result<()> {
    let (workflow, run) = (build.workflow, build.id);
    let new = describe_build(svc, project, build).await;
    let claimed = svc.store.together(|| {
        let ticket = svc.store.claim_build(new)?;
        let known = BrokenBuild {
            ticket: ticket.as_ref().map(|t| t.id),
            covered: run,
        };
        save(svc, &project.repo, workflow, known)?;
        Ok(ticket)
    })?;
    if let Some(ticket) = claimed {
        log(&format!("claimed {}: {}", ticket.reference(), ticket.title));
    }
    Ok(())
}

/// Close the issue that the finished `ticket` opened, as its build passes again.
/// Not when somebody works on it: then the pull request, or the person, does.
async fn close_report(svc: &Services, ticket: &Ticket, build: &Build) -> Result<()> {
    let Some(item) = ticket.forge_item().filter(|_| ticket.state.is_terminal()) else {
        return Ok(());
    };
    let (repo, number) = (&item.repo, item.number);
    let work = svc.store.open_ticket(repo, &Kind::GitHub, number)?;
    if work.is_some_and(|t| !matches!(t.state, State::Queued | State::Waiting)) {
        return Ok(());
    }
    svc.forge.close_issue(repo, number).await?;
    log(&format!("{repo}: {} passes: closed #{number}", build.name));
    let why = format!("{} passes again: {}", build.name, build.url);
    crate::lifecycle::comment_on(svc, Some(&item), &why).await
}

/// Whether an unfinished ticket for a failed build opened issue `number`, and
/// works on it: the intake leaves the issue to it.
pub(super) fn reports(svc: &Services, repo: &str, number: u64) -> Result<bool> {
    for build in svc.store.broken_builds(repo)?.into_values() {
        let ticket = match build.ticket {
            Some(id) => svc.store.get(id)?,
            None => None,
        };
        if ticket.is_some_and(|t| {
            !t.state.is_terminal() && t.forge_item().is_some_and(|i| i.number == number)
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests;
