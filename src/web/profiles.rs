//! Agent profiles under `/api/profiles`: a role run on a runtime, with a
//! model, an account and resources. Projects and tickets choose one by its
//! key, `profile:<id>`, wherever they chose a runtime before.

use super::{
    Web,
    api::{ApiError, ApiResult},
    roles::{cleaned, not_found},
};
use crate::{
    agents::{Profile, ProfileSpec},
    lifecycle::Services,
    settings::DriverKind,
    workflow::model::NodeKind,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::get,
};
use serde_json::{Value, json};

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/profiles", get(profiles).post(create))
        .route("/api/profiles/{id}", get(one).put(update).delete(remove))
}

fn found(web: &Web, id: &str) -> Result<Profile, ApiError> {
    web.svc
        .store
        .profile(id)?
        .ok_or_else(|| not_found("profile", id))
}

const fn invalid(message: String) -> ApiError {
    ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, message)
}

/// A spec whose role, runtime, account and resources exist and fit.
fn checked(web: &Web, spec: ProfileSpec) -> Result<ProfileSpec, ApiError> {
    let spec = cleaned(spec.clean())?;
    let store = &web.svc.store;
    if store.role(&spec.role)?.is_none() {
        return Err(invalid(format!("no role {:?}", spec.role)));
    }
    let runtime = web
        .svc
        .settings
        .daemon
        .agents
        .get(&spec.runtime)
        .ok_or_else(|| {
            invalid(format!(
                "the daemon file defines no runtime {:?}",
                spec.runtime
            ))
        })?;
    if let Some(id) = &spec.account {
        check_account(web, id, runtime.driver, &spec.runtime)?;
    }
    for r in &spec.resources {
        if store.resource(&r.resource)?.is_none() {
            return Err(invalid(format!("no resource {}", r.resource)));
        }
    }
    Ok(spec)
}

/// An account that exists and signs in to the profile's runtime.
fn check_account(web: &Web, id: &str, driver: DriverKind, runtime: &str) -> Result<(), ApiError> {
    let account = web
        .svc
        .store
        .account(id)?
        .ok_or_else(|| invalid(format!("no account {id}")))?;
    if account.driver != driver {
        return Err(invalid(format!(
            "{} signs in to {:?}, not to {runtime}",
            account.name, account.driver
        )));
    }
    Ok(())
}

/// What the page shows of a profile: its names, and who uses it.
fn view(web: &Web, p: &Profile) -> Result<Value, ApiError> {
    let store = &web.svc.store;
    let role = store.role(&p.role)?.map(|r| r.spec.name);
    let account = match &p.account {
        Some(id) => store.account(id)?.map(|a| a.name),
        None => None,
    };
    let mut v = serde_json::to_value(p).map_err(anyhow::Error::from)?;
    v["role_name"] = json!(role);
    v["account_name"] = json!(account);
    v["used_by"] = json!(users(&web.svc, &p.key)?);
    Ok(v)
}

/// The projects whose default agent is `key`, and the unfinished tickets
/// that run on it.
pub(super) fn users(svc: &Services, key: &str) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    for p in &svc.settings.projects {
        if svc.default_agent(p)? == key {
            out.push(p.repo.clone());
        }
    }
    for t in svc.store.unfinished()? {
        if let Some(p) = svc.settings.project(&t.repo)
            && svc.ticket_agent(p, &t)? == key
        {
            out.push(format!("ticket #{}", t.id));
        }
    }
    out.extend(workflow_users(svc, key)?);
    Ok(out)
}

/// The workflows with a version (published or draft, not archived) whose
/// agent step names `key`: a run there would fail without it.
fn workflow_users(svc: &Services, key: &str) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    for w in svc.store.workflows(None)? {
        if w.archived {
            continue;
        }
        let uses = svc.store.versions(&w.id)?.iter().any(|v| {
            v.graph
                .nodes
                .iter()
                .any(|n| matches!(&n.kind, NodeKind::Agent(step) if step.agent == key))
        });
        if uses {
            out.push(format!("workflow {}", w.name));
        }
    }
    Ok(out)
}

async fn profiles(State(web): State<Web>) -> ApiResult<Vec<Value>> {
    let list = web.svc.store.profiles()?;
    let mut out = Vec::with_capacity(list.len());
    for p in &list {
        out.push(view(&web, p)?);
    }
    Ok(Json(out))
}

async fn one(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(Json(view(&web, &found(&web, &id)?)?))
}

async fn create(State(web): State<Web>, Json(spec): Json<ProfileSpec>) -> ApiResult<Value> {
    let spec = checked(&web, spec)?;
    let p = web
        .svc
        .store
        .create_profile(&spec)
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(view(&web, &p)?))
}

/// Save a profile. A running session keeps the runtime, account and model
/// it started with; the next session uses the new ones.
async fn update(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(spec): Json<ProfileSpec>,
) -> ApiResult<Value> {
    found(&web, &id)?;
    let spec = checked(&web, spec)?;
    let p = web
        .svc
        .store
        .update_profile(&id, &spec)
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(view(&web, &p)?))
}

/// Delete a profile no project or unfinished ticket uses.
async fn remove(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<Value> {
    let p = found(&web, &id)?;
    let used = users(&web.svc, &p.key)?;
    if !used.is_empty() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "{} is in use by {}; choose another agent there first",
                p.name,
                used.join(", ")
            ),
        ));
    }
    web.svc.store.delete_profile(&id)?;
    Ok(Json(json!({ "deleted": id })))
}

/// Every agent a project or ticket can choose: the profiles, then the
/// runtimes with their default sign-in.
pub(super) fn options(svc: &Services) -> Vec<Value> {
    // A list without the profiles still offers the runtimes.
    let profiles = svc.store.profiles().unwrap_or_else(|e| {
        crate::scheduler::log(&format!("cannot read the agent profiles: {e:#}"));
        Vec::new()
    });
    let mut out: Vec<Value> = profiles
        .iter()
        .filter(|p| svc.settings.daemon.agents.contains_key(&p.runtime))
        .map(|p| detail(svc, &p.key))
        .collect();
    out.extend(
        svc.settings
            .daemon
            .agents
            .keys()
            .map(|name| detail(svc, name)),
    );
    out
}

/// The name of an account, for a label. A failed read only loses the name.
fn account_name(svc: &Services, id: &str) -> Option<String> {
    match svc.store.account(id) {
        Ok(a) => a.map(|a| a.name),
        Err(e) => {
            crate::scheduler::log(&format!("cannot read the account {id}: {e:#}"));
            None
        }
    }
}

/// What an agent key stands for, for a select or a project card.
pub(super) fn detail(svc: &Services, key: &str) -> Value {
    let Ok(r) = svc.resolve(key) else {
        return json!({ "key": key, "label": key, "kind": "unknown" });
    };
    let Some(p) = &r.profile else {
        return json!({
            "key": key,
            "label": key,
            "kind": "runtime",
            "runtime": r.runtime,
            "model": r.settings.model,
            "projects": scope(svc, &r.account),
            // A runtime has no reasoning effort of its own; the flag only
            // says whether its driver would apply one from a profile.
            "reasoning_effort_applies": r.settings.driver.uses_reasoning_effort(),
        });
    };
    let account = p.account.as_deref().and_then(|id| account_name(svc, id));
    json!({
        "key": key,
        "label": p.name,
        "kind": "profile",
        "role": r.role.as_ref().map(|role| role.spec.name.clone()),
        "runtime": r.runtime,
        "model": r.settings.model,
        "account": account,
        "projects": scope(svc, &r.account),
        "reasoning_effort": p.reasoning_effort,
        // Whether the profile's driver turns the effort into a flag; false
        // means it is stored but has no effect (Bob, OpenCode).
        "reasoning_effort_applies": r.settings.driver.uses_reasoning_effort(),
    })
}

/// The projects an agent's account may run on; empty: any. A failed read
/// offers it everywhere, and the daemon still refuses it when a turn starts.
fn scope(svc: &Services, account: &str) -> Vec<String> {
    svc.store.account_projects(account).unwrap_or_else(|e| {
        crate::scheduler::log(&format!("cannot read the projects of {account}: {e:#}"));
        Vec::new()
    })
}
