//! Adopt a pull request that Amaru reviews: the review ends, and a new ticket
//! that works on the pull request fixes what it found.

use super::{ClaimOpts, Claimed, adoption, check_adopt_supported, claim_with_choices};
use crate::{
    db::AdoptPr,
    forge::Feedback,
    lifecycle::{ReviewEnd, Services, end_review, last_findings},
    settings::ProjectSettings,
    ticket::{AdoptMode, Goal, Ticket, TicketData},
};
use anyhow::{Context, Result, bail};
use serde_json::json;

/// Adopt the pull request that the review ticket `review` reviews, in `mode`.
/// Everything that can refuse is checked before the review ends: when a check
/// fails, the review goes on untouched.
pub(super) async fn adopt(
    svc: &Services,
    project: &ProjectSettings,
    review: Ticket,
    mode: AdoptMode,
    opts: &ClaimOpts<'_>,
) -> Result<Claimed> {
    check_adopt_supported(project)?;
    let pull = review.pr().context("the review has no pull request")?;
    let owners = svc.store.pull_owners(&pull.repo, pull.number, review.id)?;
    if let Some(worker) = owners.into_iter().find(|t| t.goal() != Goal::Review) {
        // Another ticket works on it already, and the review goes on.
        return Ok(Claimed::Exists(Box::new(worker)));
    }
    let pr = svc.forge.pr(&pull.repo, pull.number).await?;
    let adopt = adoption(svc, project, &pr, Some(mode)).await?;
    // Answered on this pull request, also once a takeover opens its own.
    let on_pr = |f: Feedback| Feedback {
        on_pr: Some(pr.number),
        ..f
    };
    let findings: Vec<Feedback> = last_findings(svc, &review, &pr)
        .await?
        .into_iter()
        .map(on_pr)
        .collect();
    let new = claim_with_choices(svc, opts, opts.agent, || {
        switch(svc, review.id, &adopt, &findings).map(Some)
    })?
    .context("the adoption created no ticket")?;
    svc.wake.notify_one();
    Ok(Claimed::Queued(new))
}

/// In one transaction: cancel the review, create the ticket that adopts its pull
/// request with a link back, and hand it the review's findings.
fn switch(svc: &Services, review: i64, adopt: &AdoptPr, findings: &[Feedback]) -> Result<Ticket> {
    let mut review = end(svc, review)?;
    let store = &svc.store;
    let mut new = store
        .claim_pr(adopt)?
        .context("the pull request has an open ticket")?;
    new.impl_data_mut_or_err()?.from_review = Some(review.id);
    let ids = store.hand_over(new.id, adopt.number, findings)?;
    let handed = json!({ "review": review.id, "findings": ids.len() });
    store.save_with_event(&mut new, None, "ADOPTED_FROM_REVIEW", &handed)?;
    if let TicketData::Review(data) = &mut review.data {
        data.adopted_in = Some(new.id);
    }
    review.reason = Some(format!("adopted in ticket {}", new.id));
    store.save(&mut review)?;
    Ok(new)
}

/// Cancel the review ticket `id`, which must still review.
fn end(svc: &Services, id: i64) -> Result<Box<Ticket>> {
    // Read again: its job may have ended it since the checks.
    let mut review = Box::new(svc.store.get(id)?.context("the review ticket vanished")?);
    if review.state.is_terminal() || review.goal() != Goal::Review {
        bail!(
            "ticket {id} is {} and reviews nothing any more",
            review.state
        );
    }
    svc.store
        .cancel(&mut review, &json!({ "by": "adoption" }), |t| {
            end_review(svc, t, ReviewEnd::Closed)
        })?;
    Ok(review)
}
