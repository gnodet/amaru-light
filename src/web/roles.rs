//! Roles and resources under `/api/roles` and `/api/resources`: what an
//! agent is responsible for, and the skills, instructions, playbooks and
//! knowledge bases roles and profiles share.

use super::{
    Web,
    api::{ApiError, ApiResult},
};
use crate::agents::{Resource, ResourceKind, ResourceSpec, ResourceVersion, Role, RoleSpec};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/roles", get(roles).post(create_role))
        .route(
            "/api/roles/{id}",
            get(role).put(update_role).delete(delete_role),
        )
        .route("/api/roles/{id}/resources", axum::routing::put(link))
        .route("/api/resources", get(resources).post(create_resource))
        .route(
            "/api/resources/{id}",
            get(resource).put(update_resource).delete(delete_resource),
        )
        .route("/api/resources/{id}/versions", get(versions))
}

pub(super) fn not_found(what: &str, id: &str) -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, format!("no {what} {id}"))
}

/// A cleaned spec, or the reason it was refused.
pub(super) fn cleaned<T>(spec: anyhow::Result<T>) -> Result<T, ApiError> {
    spec.map_err(|e| ApiError::rejected(&e))
}

fn found_role(web: &Web, id: &str) -> Result<Role, ApiError> {
    web.svc.store.role(id)?.ok_or_else(|| not_found("role", id))
}

async fn roles(State(web): State<Web>) -> ApiResult<Vec<Role>> {
    Ok(Json(web.svc.store.roles()?))
}

async fn role(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<Role> {
    Ok(Json(found_role(&web, &id)?))
}

async fn create_role(State(web): State<Web>, Json(spec): Json<RoleSpec>) -> ApiResult<Role> {
    let spec = cleaned(spec.clean())?;
    Ok(Json(web.svc.store.create_role(&spec)?))
}

/// A role's spec alone, or with the resources it makes available, saved
/// together.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RoleUpdate {
    WithResources(RoleWithResources),
    Spec(RoleSpec),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleWithResources {
    spec: RoleSpec,
    resources: Vec<String>,
}

async fn update_role(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(body): Json<RoleUpdate>,
) -> ApiResult<Role> {
    found_role(&web, &id)?;
    let (spec, resources) = match body {
        RoleUpdate::WithResources(b) => (b.spec, Some(b.resources)),
        RoleUpdate::Spec(spec) => (spec, None),
    };
    let spec = cleaned(spec.clean())?;
    for r in resources.iter().flatten() {
        found_resource(&web, r)?;
    }
    web.svc
        .store
        .save_role(&id, Some(&spec), resources.as_deref())
        .map(Json)
        .map_err(|e| ApiError::rejected(&e))
}

async fn delete_role(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<Value> {
    found_role(&web, &id)?;
    web.svc
        .store
        .delete_role(&id)
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(json!({ "deleted": id })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkBody {
    resources: Vec<String>,
}

/// Make exactly the given resources available to a role.
async fn link(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(body): Json<LinkBody>,
) -> ApiResult<Role> {
    found_role(&web, &id)?;
    for r in &body.resources {
        found_resource(&web, r)?;
    }
    web.svc
        .store
        .set_role_resources(&id, &body.resources)
        .map(Json)
        .map_err(|e| ApiError::rejected(&e))
}

fn found_resource(web: &Web, id: &str) -> Result<Resource, ApiError> {
    web.svc
        .store
        .resource(id)?
        .ok_or_else(|| not_found("resource", id))
}

#[derive(Debug, Default, Deserialize)]
struct KindQuery {
    kind: Option<String>,
}

async fn resources(State(web): State<Web>, Query(q): Query<KindQuery>) -> ApiResult<Vec<Value>> {
    let kind = match q.kind.as_deref().filter(|k| !k.is_empty()) {
        None => None,
        Some(k) => Some(ResourceKind::parse(k).ok_or_else(|| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("no resource kind {k}: skill, instructions, playbook or knowledge"),
            )
        })?),
    };
    let list = web.svc.store.resources(kind)?;
    let mut out = Vec::with_capacity(list.len());
    for r in list {
        out.push(with_users(&web, r)?);
    }
    Ok(Json(out))
}

/// A resource, with the roles and profiles that use it.
fn with_users(web: &Web, r: Resource) -> Result<Value, ApiError> {
    let used_by = web.svc.store.resource_users(&r.id)?;
    let mut v = serde_json::to_value(r).map_err(anyhow::Error::from)?;
    v["used_by"] = json!(used_by);
    Ok(v)
}

async fn resource(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<Value> {
    let r = found_resource(&web, &id)?;
    Ok(Json(with_users(&web, r)?))
}

/// A spec the store may save: cleaned, and with a source only for a
/// knowledge base.
fn resource_spec(spec: ResourceSpec, kind: ResourceKind) -> Result<ResourceSpec, ApiError> {
    let spec = cleaned(spec.clean())?;
    if spec.source.is_some() && kind != ResourceKind::Knowledge {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "only a knowledge base has a source".to_owned(),
        ));
    }
    Ok(spec)
}

async fn create_resource(
    State(web): State<Web>,
    Json(spec): Json<ResourceSpec>,
) -> ApiResult<Value> {
    let kind = spec.kind.ok_or_else(|| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "a resource needs a kind: skill, instructions, playbook or knowledge".to_owned(),
        )
    })?;
    let spec = resource_spec(spec, kind)?;
    let r = web.svc.store.create_resource(&spec)?;
    Ok(Json(with_users(&web, r)?))
}

async fn update_resource(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(spec): Json<ResourceSpec>,
) -> ApiResult<Value> {
    let current = found_resource(&web, &id)?;
    let spec = resource_spec(spec, current.kind)?;
    let r = web
        .svc
        .store
        .update_resource(&id, &spec)
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(with_users(&web, r)?))
}

async fn delete_resource(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<Value> {
    found_resource(&web, &id)?;
    web.svc
        .store
        .delete_resource(&id)
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(json!({ "deleted": id })))
}

async fn versions(
    State(web): State<Web>,
    Path(id): Path<String>,
) -> ApiResult<Vec<ResourceVersion>> {
    found_resource(&web, &id)?;
    Ok(Json(web.svc.store.resource_versions(&id)?))
}
