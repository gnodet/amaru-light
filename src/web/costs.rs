//! Cost analytics API: session costs by ticket, and an overview by project,
//! agent profile, model and runtime, for every project or one of them.

use super::{
    Web,
    api::{ApiError, ApiResult},
};
use crate::db::{CostBreakdown, CostSummary, ProfileBreakdown, SessionCost};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::get,
};
use serde::{Deserialize, Serialize};

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/costs", get(costs_overview))
        .route("/api/costs/tickets/{id}", get(ticket_costs))
}

#[derive(Debug, Deserialize)]
struct CostQuery {
    /// `day`, `week` or `month`; without it every record counts.
    period: Option<String>,
    /// `owner/name`; without it every project counts. The project need not
    /// be configured any more: a removed project's costs stay visible.
    project: Option<String>,
}

fn project(project: Option<&str>) -> Result<Option<&str>, ApiError> {
    let Some(repo) = project else {
        return Ok(None);
    };
    match repo.split_once('/') {
        Some((owner, name)) if !owner.is_empty() && !name.is_empty() && !name.contains('/') => {
            Ok(Some(repo))
        }
        _ => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("project must be owner/name, not {repo}"),
        )),
    }
}

fn since(period: Option<&str>) -> Result<Option<String>, ApiError> {
    let now = chrono::Utc::now();
    match period {
        None | Some("all") => Ok(None),
        Some("day") => Ok(Some((now - chrono::Duration::days(1)).to_rfc3339())),
        Some("week") => Ok(Some((now - chrono::Duration::days(7)).to_rfc3339())),
        Some("month") => Ok(Some((now - chrono::Duration::days(30)).to_rfc3339())),
        Some(other) => Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("period must be day, week, month or all, not {other}"),
        )),
    }
}

#[derive(Debug, Serialize)]
struct CostsOverview {
    summary: CostSummary,
    by_project: Vec<CostBreakdown>,
    by_profile: Vec<ProfileBreakdown>,
    by_model: Vec<CostBreakdown>,
    by_runtime: Vec<CostBreakdown>,
}

fn sum_breakdowns(items: &[CostBreakdown]) -> CostSummary {
    items.iter().fold(CostSummary::default(), |mut acc, b| {
        acc.total_cost_usd += b.summary.total_cost_usd;
        acc.total_input_tokens += b.summary.total_input_tokens;
        acc.total_output_tokens += b.summary.total_output_tokens;
        acc.total_cache_tokens += b.summary.total_cache_tokens;
        acc.total_turns += b.summary.total_turns;
        acc.total_duration_secs += b.summary.total_duration_secs;
        acc.session_count += b.summary.session_count;
        acc
    })
}

async fn costs_overview(
    State(web): State<Web>,
    Query(q): Query<CostQuery>,
) -> ApiResult<CostsOverview> {
    let cutoff = since(q.period.as_deref())?;
    let (repo, cutoff) = (project(q.project.as_deref())?, cutoff.as_deref());
    let store = &web.svc.store;
    let by_project = store.costs_by_project(repo, cutoff)?;
    Ok(Json(CostsOverview {
        summary: sum_breakdowns(&by_project),
        by_project,
        by_profile: store.costs_by_profile(repo, cutoff)?,
        by_model: store.costs_by_model(repo, cutoff)?,
        by_runtime: store.costs_by_runtime(repo, cutoff)?,
    }))
}

#[derive(Debug, Serialize)]
struct TicketCosts {
    summary: CostSummary,
    sessions: Vec<SessionCost>,
}

async fn ticket_costs(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<TicketCosts> {
    let _ticket = web
        .svc
        .store
        .get(id)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no ticket {id}")))?;
    let summary = web.svc.store.ticket_cost_summary(id)?;
    let sessions = web.svc.store.ticket_costs(id)?;
    Ok(Json(TicketCosts { summary, sessions }))
}
