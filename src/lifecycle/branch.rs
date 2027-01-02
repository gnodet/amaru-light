//! Deleting the branch of a merged pull request from the repository Amaru
//! pushed it to, when the project's `delete_merged_branches` says so.
//! GitHub's "Automatically delete head branches" leaves the branches of
//! fork-based pull requests behind; this covers them, and costs two forge
//! calls per merged ticket (read the branch's tip, delete it), plus up to two
//! more tries of each after a failure, never calls on every turn.

use super::Services;
use crate::{
    forge::Target,
    scheduler::{log, log_err},
    settings::ProjectSettings,
    ticket::{BranchToDelete, Origin, Ticket},
};
use anyhow::Result;
use serde_json::json;

/// The repository and branch to delete once the ticket's pull request
/// merged, or `None` when Amaru must leave the branch: the project keeps
/// merged branches, or the branch is not Amaru's (an adopted or reviewed pull
/// request's belongs to a person).
pub(super) fn owned_branch(project: &ProjectSettings, ticket: &Ticket) -> Option<(String, String)> {
    let theirs =
        ticket.origin == Origin::Adopted || ticket.head_ref.is_some() || ticket.number_is_pr();
    if !project.delete_merged_branches || theirs {
        return None;
    }
    let branch = ticket.branch.clone()?;
    let target = Target {
        upstream: project.repo.clone(),
        fork: ticket.push_to.clone().or_else(|| project.fork.clone()),
    };
    Some((target.push_repo().to_owned(), branch))
}

/// What a ticket whose pull request merged at `head` owes: its branch to
/// delete, or `None` when Amaru must leave it (see [`owned_branch`]).
pub(super) fn to_delete(
    svc: &Services,
    ticket: &Ticket,
    head: &str,
) -> Option<Box<BranchToDelete>> {
    let project = svc.settings.project(&ticket.repo)?;
    let (_, branch) = owned_branch(project, ticket)?;
    Some(Box::new(BranchToDelete {
        branch,
        head: head.to_owned(),
        failures: 0,
    }))
}

/// How many times a delete that failed (a 5xx, a network error, a refusal) is
/// tried in all, one try per poll, before the branch is left.
pub(super) const MAX_ATTEMPTS: u8 = 3;

/// Delete the merged ticket's branch if it still owes one
/// (`Ticket::branch_to_delete`) and no other ticket needs the branch
/// (`Store::branch_in_use`): GitHub closes the pull requests still based on
/// a deleted branch, and a later claim on it keeps its work there. A branch
/// in use waits for a later poll
/// ([`delete_owed`]); `first` records that wait, once, from `finish`.
///
/// The branch is deleted only while it still points at the head that merged:
/// one that moved since (a stacked pull request merged into it) holds commits
/// the base lacks, and is kept (`BRANCH_DELETE_SKIPPED`). Best effort: a
/// failure is recorded as `BRANCH_DELETE_FAILED` and tried again on later
/// polls, up to [`MAX_ATTEMPTS`] in all.
pub(super) async fn delete_merged(svc: &Services, ticket: &mut Ticket, first: bool) -> Result<()> {
    let Some(mut owed) = ticket.branch_to_delete.clone() else {
        return Ok(());
    };
    let Some(project) = svc.settings.project(&ticket.repo) else {
        return Ok(());
    };
    let Some((repo, branch)) = owned_branch(project, ticket) else {
        // The setting was turned off since the merge: nothing is owed.
        ticket.branch_to_delete = None;
        return svc.store.save(ticket);
    };
    // No upstream pull request can be based on a branch in a fork, but a
    // pull request still inside the fork can (`Store::branch_in_use`).
    let in_fork = repo != project.repo;
    if svc
        .store
        .branch_in_use(&ticket.repo, &branch, ticket.id, in_fork)?
    {
        if first {
            defer(svc, ticket, &repo, &branch);
        }
        return Ok(());
    }
    let settled = delete(svc, ticket, &repo, &owed).await;
    owed.failures = owed.failures.saturating_add(1);
    ticket.branch_to_delete = (!settled && owed.failures < MAX_ATTEMPTS).then_some(owed);
    svc.store.save(ticket)
}

fn defer(svc: &Services, ticket: &Ticket, repo: &str, branch: &str) {
    let payload = json!({ "repo": repo, "branch": branch, "why": "a ticket still uses it" });
    let note = format!("keeping the branch {branch} on {repo} while a ticket still uses it");
    record(svc, ticket, "BRANCH_DELETE_DEFERRED", &payload, &note);
}

/// Log `note` for the ticket and record the event `kind`.
fn record(svc: &Services, ticket: &Ticket, kind: &str, payload: &serde_json::Value, note: &str) {
    log(&format!("{}: {note}", ticket.reference()));
    log_err(
        svc.store.event(ticket.id, kind, payload),
        &format!("{}: cannot record {kind}", ticket.reference()),
    );
}

/// Record that the branch moved from the merged head to `tip`, so it stays.
fn moved(svc: &Services, ticket: &Ticket, repo: &str, owed: &BranchToDelete, tip: &str) {
    let (branch, head) = (&owed.branch, &owed.head);
    let payload = json!({ "repo": repo, "branch": branch, "head": head, "tip": tip });
    let note = format!(
        "keeping the merged branch {branch} on {repo}: it moved from {head} to {tip} since the merge"
    );
    record(svc, ticket, "BRANCH_DELETE_SKIPPED", &payload, &note);
}

/// Record a failed attempt, and whether a later poll tries again.
fn failed(svc: &Services, ticket: &Ticket, repo: &str, owed: &BranchToDelete, e: &anyhow::Error) {
    let branch = &owed.branch;
    let will_retry = owed.failures + 1 < MAX_ATTEMPTS;
    let payload = json!({ "repo": repo, "branch": branch, "error": format!("{e:#}"), "will_retry": will_retry });
    let then = if will_retry {
        "will retry"
    } else {
        "giving up"
    };
    let note = format!("cannot delete ({e:#}; {then}): the merged branch {branch} on {repo}");
    record(svc, ticket, "BRANCH_DELETE_FAILED", &payload, &note);
}

/// Check the branch still points at the merged head, then delete it: at most
/// two forge calls, each outcome a log line and an event. True when nothing
/// is left to try: deleted, gone already, or kept because it moved.
async fn delete(svc: &Services, ticket: &Ticket, repo: &str, owed: &BranchToDelete) -> bool {
    let branch = owed.branch.as_str();
    let outcome = match svc.forge.branch_head(repo, branch).await {
        Ok(Some(tip)) if tip != owed.head => {
            moved(svc, ticket, repo, owed, &tip);
            return true;
        }
        // Missing already: the delete still runs, as only its 422 tells a
        // missing branch from one this token may not see.
        Ok(_) => svc.forge.delete_branch(repo, branch).await,
        Err(e) => Err(e),
    };
    match &outcome {
        Ok(deleted) => {
            let payload = json!({ "repo": repo, "branch": branch, "gone_already": !deleted });
            let done = if *deleted { "deleted" } else { "already gone:" };
            let note = format!("{done} the merged branch {branch} on {repo}");
            record(svc, ticket, "BRANCH_DELETED", &payload, &note);
        }
        Err(e) => failed(svc, ticket, repo, owed, e),
    }
    outcome.is_ok()
}

/// Delete the branches merged tickets still owe, once no other ticket needs
/// them. Run on every poll; it reads the store only, and calls
/// the forge once per branch that became free. Tickets with a job running
/// are left to it.
pub async fn delete_owed(svc: &Services, running: &[i64]) -> Result<()> {
    for mut ticket in svc.store.branches_to_delete()? {
        if running.contains(&ticket.id) {
            continue;
        }
        // One ticket that cannot be saved (it changed since it was read)
        // must not keep the others' branches: it is tried on the next poll.
        log_err(
            delete_merged(svc, &mut ticket, false).await,
            &format!("{}: cannot delete the merged branch", ticket.reference()),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
