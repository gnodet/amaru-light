//! Deleting the branch of a merged pull request from the repository Amaru
//! pushed it to, when the project's `delete_merged_branches` says so.
//! GitHub's "Automatically delete head branches" leaves the branches of
//! fork-based pull requests behind; this covers them, and costs one forge call
//! per merged ticket, never one per turn.

use super::Services;
use crate::{
    forge::Target,
    scheduler::{log, log_err},
    settings::ProjectSettings,
    ticket::{Origin, Ticket},
};
use anyhow::Result;
use serde_json::json;

/// The repository and branch to delete once the ticket's pull request
/// merged, or `None` when Amaru must leave the branch: the project keeps
/// merged branches, or the branch is not Amaru's (an adopted pull request's
/// belongs to a person).
pub(super) fn owned_branch(project: &ProjectSettings, ticket: &Ticket) -> Option<(String, String)> {
    let adopted = ticket.origin == Origin::Adopted || ticket.head_ref.is_some();
    if !project.delete_merged_branches || adopted {
        return None;
    }
    let branch = ticket.branch.clone()?;
    let target = Target {
        upstream: project.repo.clone(),
        fork: ticket.push_to.clone().or_else(|| project.fork.clone()),
    };
    Some((target.push_repo().to_owned(), branch))
}

/// Delete the merged ticket's branch if it still owes one
/// (`Ticket::branch_to_delete`) and no other ticket needs the branch
/// (`Store::branch_in_use`): GitHub closes the pull requests still based on
/// a deleted branch, and a later claim on it keeps its work there. A branch
/// in use waits for a later poll
/// ([`delete_owed`]); `first` records that wait, once, from `finish`.
///
/// Best effort: a forge failure is logged and recorded as
/// `BRANCH_DELETE_FAILED`, and the branch is not tried again.
pub(super) async fn delete_merged(svc: &Services, ticket: &mut Ticket, first: bool) -> Result<()> {
    if ticket.branch_to_delete.is_none() {
        return Ok(());
    }
    let Some(project) = svc.settings.project(&ticket.repo) else {
        return Ok(());
    };
    let Some((repo, branch)) = owned_branch(project, ticket) else {
        // The setting was turned off since the merge: nothing is owed.
        ticket.branch_to_delete = None;
        return svc.store.save(ticket);
    };
    if svc.store.branch_in_use(&ticket.repo, &branch, ticket.id)? {
        if first {
            defer(svc, ticket, &repo, &branch);
        }
        return Ok(());
    }
    delete(svc, ticket, &repo, &branch).await;
    ticket.branch_to_delete = None;
    svc.store.save(ticket)
}

fn defer(svc: &Services, ticket: &Ticket, repo: &str, branch: &str) {
    log(&format!(
        "{}: keeping the branch {branch} on {repo} while a ticket still uses it",
        ticket.reference()
    ));
    let payload = json!({ "repo": repo, "branch": branch, "why": "a ticket still uses it" });
    log_err(
        svc.store
            .event(ticket.id, "BRANCH_DELETE_DEFERRED", &payload),
        &format!(
            "{}: cannot record BRANCH_DELETE_DEFERRED",
            ticket.reference()
        ),
    );
}

/// One forge call; its outcome becomes a log line and an event.
async fn delete(svc: &Services, ticket: &Ticket, repo: &str, branch: &str) {
    let (kind, payload, note) = match svc.forge.delete_branch(repo, branch).await {
        Ok(deleted) => (
            "BRANCH_DELETED",
            json!({ "repo": repo, "branch": branch, "gone_already": !deleted }),
            if deleted { "deleted" } else { "already gone:" }.to_owned(),
        ),
        Err(e) => (
            "BRANCH_DELETE_FAILED",
            json!({ "repo": repo, "branch": branch, "error": format!("{e:#}") }),
            format!("cannot delete ({e:#}):"),
        ),
    };
    log(&format!(
        "{}: {note} the merged branch {branch} on {repo}",
        ticket.reference()
    ));
    log_err(
        svc.store.event(ticket.id, kind, &payload),
        &format!("{}: cannot record {kind}", ticket.reference()),
    );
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
