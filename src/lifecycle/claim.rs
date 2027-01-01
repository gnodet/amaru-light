//! Claims shared with other installations (`intake.shared_claims`): a ticket
//! claims its issue before anything is done for it, so before any agent turn,
//! and the scheduler lets the claim go once the ticket is finished. What a
//! claim is, and how one installation wins it, is in `forge::claim`.
//!
//! A ticket that is blocked or waits keeps its claim: it is still this
//! installation's work. A finished one lets it go, except a DONE ticket whose
//! issue stays open (Jira, `tickets_from`) or that ended without a pull
//! request (an analysis): nothing closes that issue, so its ref keeps the
//! other installations off it until a person releases it (`amaru claims
//! release`).

use super::{Job, Services, blocked};
use crate::{
    forge::{
        Kind,
        claim::{self, Claim, Claimed},
    },
    scheduler::log_err,
    ticket::{State, Ticket},
};
use anyhow::{Result, bail};
use serde_json::json;

/// This installation, as its claims name it.
pub struct Installation {
    /// Kept in the store; only this installation has it.
    pub id: String,
    /// What people read: `<bot_login>@<host>`.
    pub name: String,
}

pub fn installation(svc: &Services) -> Result<Installation> {
    let id = svc.store.installation_id()?;
    let bot = svc.settings.daemon.bot_login.as_deref().unwrap_or("amaru");
    Ok(Installation {
        id,
        name: format!("{bot}@{}", host()),
    })
}

/// The name of this machine; a placeholder when it has none, which only
/// makes the claims harder for people to read.
fn host() -> String {
    let name = nix::unistd::gethostname()
        .ok()
        .and_then(|h| h.into_string().ok());
    name.filter(|n| !n.is_empty())
        .unwrap_or_else(|| "unknown-host".into())
}

impl Job<'_> {
    /// [`hold_claim`](Self::hold_claim), which ends the job when the ticket
    /// stops: false then.
    pub(super) async fn claim_first(&mut self) -> Result<bool> {
        match self.hold_claim().await {
            Ok(go_on) => Ok(go_on),
            Err(_) if self.is_cancelled() => Box::pin(self.halt()).await.map(|()| false),
            Err(e) => Box::pin(self.stop(e)).await.map(|()| false),
        }
    }

    /// Claim the ticket's issue when the project shares its repository with
    /// other installations. False when another installation holds it: the
    /// ticket is cancelled then. Blocked when the account may not make the
    /// claim: no work starts unclaimed.
    ///
    /// Three GitHub calls to win a claim, five to lose one; none once the
    /// ticket holds it.
    async fn hold_claim(&mut self) -> Result<bool> {
        if !self.project.intake.shared_claims || self.ticket.claim.is_some() {
            return Ok(true);
        }
        let Some(name) = self.claim_name() else {
            return Ok(true);
        };
        let me = installation(self.svc)?;
        let claim = Claim {
            name,
            installation: me.id,
            holder: me.name,
            since: crate::db::now(),
        };
        if !self.make_claim(&claim).await? {
            return Ok(false);
        }
        self.ticket.claim = Some(claim.name.clone());
        let payload = json!({ "claim": claim.name, "holder": claim.holder });
        self.note_event("CLAIMED", &payload);
        self.save()?;
        Ok(true)
    }

    /// The ticket's claim; a Jira ticket saved without its key is named by
    /// the project's tracker.
    fn claim_name(&self) -> Option<String> {
        self.ticket.claim_name().or_else(|| {
            let provider = self.project.provider();
            let jira = self.ticket.kind == Kind::Jira && provider.kind() == Kind::Jira;
            jira.then(|| claim::name(&provider.issue(self.ticket.number)))
        })
    }

    /// Make `claim`, or learn that this installation made it before: false
    /// when another one holds it.
    async fn make_claim(&mut self, claim: &Claim) -> Result<bool> {
        let repo = &self.project.repo;
        let base = &self.project.base_branch;
        match self.svc.forge.create_claim(repo, base, claim).await? {
            Claimed::Made => self.log(&format!("claimed {} in {repo}", claim.name)),
            Claimed::NoAccess => {
                return Err(blocked(format!(
                    "intake.shared_claims: the account may not create the claim refs in {repo}, \
                     which needs the Write role there; no work starts without a claim"
                )));
            }
            Claimed::Taken => match self.svc.forge.claim(repo, &claim.name).await? {
                // Made before a restart that came before the ticket was saved.
                Some(held) if held.installation == claim.installation => {
                    self.log(&format!("holds the claim {} already", claim.name));
                }
                Some(held) => return self.lose_claim(&held).map(|()| false),
                // Released between the two calls: the next try may win it.
                None => bail!("the claim {} of {repo} went as it was read", claim.name),
            },
        }
        Ok(true)
    }

    /// Another installation, or a person, holds the issue: stop before any
    /// work, without a word on the issue, which is theirs.
    fn lose_claim(&mut self, held: &Claim) -> Result<()> {
        let holder = if held.holder.is_empty() {
            "someone else"
        } else {
            &held.holder
        };
        let since = if held.since.is_empty() {
            String::new()
        } else {
            format!(" since {}", held.since)
        };
        let reason = format!("claimed by {holder}{since}");
        self.log(&format!("{reason}; stopped"));
        let payload = json!({ "claim": held.name, "holder": held.holder, "since": held.since });
        self.note_event("CLAIM_LOST", &payload);
        self.ticket.reason = Some(reason);
        self.transition(State::Cancelled)
    }
}

/// The claims in `repo`, as `amaru claims` lists them: one GitHub call for
/// the list, and two for each claim. A claim released as it is read is left
/// out.
pub async fn claims_of(svc: &Services, repo: &str) -> Result<Vec<Claim>> {
    let mut found = Vec::new();
    for name in svc.forge.claims(repo).await? {
        found.extend(svc.forge.claim(repo, &name).await?);
    }
    Ok(found)
}

/// Delete the claim `name` of `repo` for a person, as `amaru claims release`
/// does; `name` may be the whole ref. False when it was gone already. A ticket
/// of this installation that still works on the issue goes on: release only
/// the claims nobody works under.
pub async fn release_by_hand(svc: &Services, repo: &str, name: &str) -> Result<bool> {
    let name = name.strip_prefix(claim::PREFIX).unwrap_or(name);
    if name.is_empty() || name.contains('/') {
        bail!("{name:?} is not a claim: give its name, such as github-12, or its ref");
    }
    svc.forge.release_claim(repo, name).await
}

/// Let go of the claims of finished tickets: delete the ref when this
/// installation holds it and no other ticket here uses it, or keep it for an
/// issue that nothing closes. Run on every poll; it reads the store only, and
/// calls GitHub three times per claim to delete (read the ref and its commit,
/// then delete). Tickets with a job running are left
/// to it.
pub async fn release_claims(svc: &Services, running: &[i64]) -> Result<()> {
    for mut ticket in svc.store.claims_to_release()? {
        if running.contains(&ticket.id) {
            continue;
        }
        // One claim that cannot be let go must not keep the others: it is
        // tried again on the next poll.
        log_err(
            release(svc, &mut ticket).await,
            &format!("{}: cannot release its claim", ticket.reference()),
        );
    }
    Ok(())
}

/// Whether a finished ticket keeps its claim: its issue stays open after the
/// work, so only the claim keeps the other installations from doing it again.
fn keeps_claim(ticket: &Ticket) -> bool {
    ticket.state == State::Done && (ticket.kind.stays_open() || ticket.pr().is_none())
}

async fn release(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    let Some(name) = ticket.claim.clone() else {
        return Ok(());
    };
    let (kind, payload) = if keeps_claim(ticket) {
        ("CLAIM_KEPT", json!({ "claim": name }))
    } else if let Some(why) = not_to_delete(svc, ticket, &name).await? {
        ("CLAIM_LEFT", json!({ "claim": name, "why": why }))
    } else {
        let deleted = svc.forge.release_claim(&ticket.repo, &name).await?;
        crate::scheduler::log(&format!("{}: released {name}", ticket.reference()));
        (
            "CLAIM_RELEASED",
            json!({ "claim": name, "gone_already": !deleted }),
        )
    };
    ticket.claim = None;
    svc.store.save(ticket)?;
    svc.store.event(ticket.id, kind, &payload)
}

/// Why the finished `ticket` must leave the claim `name` on GitHub, if it
/// must: another unfinished ticket here is for the same issue (claimed again
/// after a cancel, it works under this claim, or soon will), or the claim is
/// not this installation's any more (a person released it, and someone else
/// claimed the issue since). Two GitHub calls to read the claim, none when
/// another ticket here has the issue.
async fn not_to_delete(svc: &Services, ticket: &Ticket, name: &str) -> Result<Option<String>> {
    let here = svc.store.unfinished()?.into_iter().find(|t| {
        t.id != ticket.id
            && t.repo.eq_ignore_ascii_case(&ticket.repo)
            && (t.claim.as_deref() == Some(name) || t.claim_name().as_deref() == Some(name))
    });
    if let Some(other) = here {
        return Ok(Some(format!("ticket {} works on the issue", other.id)));
    }
    let me = svc.store.installation_id()?;
    Ok(match svc.forge.claim(&ticket.repo, name).await? {
        Some(held) if held.installation == me => None,
        Some(held) if held.holder.is_empty() => Some("someone else holds it".into()),
        Some(held) => Some(format!("{} holds it", held.holder)),
        None => Some("it is gone already".into()),
    })
}

#[cfg(test)]
mod tests;
