//! Notifications under `/api/notifications`: list them, and mark one or all
//! of them as read. Read state is the daemon's, shared by everyone who uses
//! the page (`crate::db::notifications`).

use super::{
    Web,
    api::{ApiError, ApiResult},
};
use crate::db::NotificationFilter;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

const MAX_NOTIFICATIONS: i64 = 200;

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/notifications", get(list))
        .route("/api/notifications/read", post(read_all))
        .route("/api/notifications/{id}/read", post(read_one))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ListQuery {
    /// `all` (the default), `unread` or `unresolved`.
    filter: String,
    /// Only notifications with a smaller id: the `next_before` of a page.
    before: Option<i64>,
    limit: Option<i64>,
}

/// The newest notifications, the next page's cursor and the unread count.
async fn list(State(web): State<Web>, Query(q): Query<ListQuery>) -> ApiResult<Value> {
    let filter = NotificationFilter::parse(q.filter.trim()).ok_or_else(|| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("unknown filter {}: use all, unread or unresolved", q.filter),
        )
    })?;
    let limit = q.limit.unwrap_or(50).clamp(1, MAX_NOTIFICATIONS);
    let store = &web.svc.store;
    let as_of = crate::db::now();
    let items = store.notifications(filter, q.before, limit)?;
    let full = i64::try_from(items.len()).is_ok_and(|n| n == limit);
    let next_before = items.last().filter(|_| full).map(|n| n.id);
    let unread = store.unread_notifications()?;
    Ok(Json(
        json!({ "notifications": items, "next_before": next_before, "unread": unread,
                "as_of": as_of }),
    ))
}

async fn read_one(State(web): State<Web>, Path(id): Path<i64>) -> ApiResult<Value> {
    if !web.svc.store.read_notification(id)? {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("no notification {id}"),
        ));
    }
    let unread = web.svc.store.unread_notifications()?;
    Ok(Json(json!({ "read": id, "unread": unread })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadAll {
    /// The newest notification the page showed: one that arrived since
    /// stays unread.
    up_to: i64,
    /// The `as_of` of that list: a notification a repeat changed since stays
    /// unread although its id is older.
    #[serde(default)]
    as_of: Option<String>,
}

async fn read_all(State(web): State<Web>, Json(body): Json<ReadAll>) -> ApiResult<Value> {
    let marked = web
        .svc
        .store
        .read_notifications(body.up_to, body.as_of.as_deref())?;
    let unread = web.svc.store.unread_notifications()?;
    Ok(Json(json!({ "marked": marked, "unread": unread })))
}
