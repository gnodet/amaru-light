//! Provider accounts under `/api/accounts`: signing a runtime in, once per
//! account, each in its own directory.
//!
//! Every runtime of the daemon file also has its default account,
//! `default:<runtime>`: the CLI's own sign-in, as before accounts existed.

use super::{
    Web,
    api::{ApiError, ApiResult},
    runtimes,
};
use crate::{
    agents::{
        Account, AccountSpec, DEFAULT_ACCOUNT_PREFIX, MAX_NAME, account_dir, account_variable,
        provider,
    },
    login::{self, LoginStatus, LoginView},
    settings::AgentSettings,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};

pub(super) fn routes() -> Router<Web> {
    Router::new()
        .route("/api/accounts", get(accounts).post(create))
        .route("/api/accounts/{id}", get(one).patch(rename).delete(remove))
        .route("/api/accounts/{id}/status", get(status))
        .route("/api/accounts/{id}/login", get(progress).post(start))
        .route("/api/accounts/{id}/login/input", post(input))
        .route("/api/accounts/{id}/login/cancel", post(cancel))
        .route("/api/accounts/{id}/logout", post(logout))
}

/// The CLI settings that act on account `id`, and the stored account.
fn resolve(web: &Web, id: &str) -> Result<(String, AgentSettings, Option<Account>), ApiError> {
    if let Some(runtime) = id.strip_prefix(DEFAULT_ACCOUNT_PREFIX) {
        let settings = runtimes::settings(web, runtime)?.clone();
        return Ok((runtime.to_owned(), settings, None));
    }
    let account = web
        .svc
        .store
        .account(id)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no account {id}")))?;
    let (runtime, base) = web
        .svc
        .settings
        .daemon
        .agents
        .iter()
        .find(|(_, a)| a.driver == account.driver)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "the daemon file defines no {:?} runtime to sign {} in with",
                    account.driver, account.name
                ),
            )
        })?;
    let mut settings = base.clone();
    web.svc
        .use_account(&mut settings, id)
        .map_err(|e| ApiError::rejected(&e))?;
    Ok((runtime.clone(), settings, Some(account)))
}

fn command_line(a: &AgentSettings, args: &[String]) -> Option<String> {
    (!args.is_empty()).then(|| format!("{} {}", a.command, args.join(" ")))
}

/// The profiles that sign in with an account, by name.
fn users(web: &Web, runtime: &str, account: Option<&Account>) -> Result<Vec<String>, ApiError> {
    Ok(web
        .svc
        .store
        .profiles()?
        .into_iter()
        .filter(|p| match account {
            Some(acc) => p.account.as_deref() == Some(acc.id.as_str()),
            None => p.account.is_none() && p.runtime == runtime,
        })
        .map(|p| p.name)
        .collect())
}

/// What the page shows of one account.
fn view(web: &Web, id: &str) -> Result<Value, ApiError> {
    let (runtime, a, account) = resolve(web, id)?;
    let profiles = users(web, &runtime, account.as_ref())?;
    let name = account.as_ref().map_or_else(
        || format!("{runtime} (default sign-in)"),
        |acc| acc.name.clone(),
    );
    Ok(json!({
        "id": id,
        "name": name,
        "builtin": account.is_none(),
        "driver": a.driver,
        "provider": provider(a.driver),
        "method": account.as_ref().map(|acc| acc.method),
        "runtime": runtime,
        "variable": account.as_ref().map(|_| account_variable(a.driver)),
        "login_command": command_line(&a, &a.login_args()),
        "key_login_command": command_line(&a, &a.key_login_args()),
        "logout_command": command_line(&a, &a.logout_args()),
        "login": web.logins.get(id),
        "used_by": profiles,
        "created_at": account.as_ref().map(|acc| acc.created_at.clone()),
    }))
}

async fn accounts(State(web): State<Web>) -> ApiResult<Vec<Value>> {
    let mut ids: Vec<String> = web
        .svc
        .settings
        .daemon
        .agents
        .keys()
        .map(|r| format!("{DEFAULT_ACCOUNT_PREFIX}{r}"))
        .collect();
    ids.extend(web.svc.store.accounts()?.into_iter().map(|a| a.id));
    // An account whose driver no runtime has is still listed, with the error.
    let list = ids
        .iter()
        .map(|id| view(&web, id).unwrap_or_else(|e| json!({ "id": id, "error": e.message() })))
        .collect();
    Ok(Json(list))
}

async fn one(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(Json(view(&web, &id)?))
}

async fn create(State(web): State<Web>, Json(spec): Json<AccountSpec>) -> ApiResult<Value> {
    let name = clean_name(&spec.name)?;
    let account = web
        .svc
        .store
        .create_account(&AccountSpec { name, ..spec })?;
    Ok(Json(view(&web, &account.id)?))
}

fn clean_name(name: &str) -> Result<String, ApiError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("an account needs a name of 1 to {MAX_NAME} characters"),
        ));
    }
    Ok(name.to_owned())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameBody {
    name: String,
}

async fn rename(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(body): Json<RenameBody>,
) -> ApiResult<Value> {
    stored(&web, &id)?;
    web.svc
        .store
        .rename_account(&id, &clean_name(&body.name)?)?;
    Ok(Json(view(&web, &id)?))
}

/// A stored account; the default ones cannot be renamed or deleted.
fn stored(web: &Web, id: &str) -> Result<Account, ApiError> {
    if id.starts_with(DEFAULT_ACCOUNT_PREFIX) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "a runtime's default sign-in cannot be renamed or deleted".to_owned(),
        ));
    }
    web.svc
        .store
        .account(id)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no account {id}")))
}

/// Delete an account no profile uses and no unfinished ticket's session
/// runs on, with its directory and credentials.
async fn remove(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<Value> {
    stored(&web, &id)?;
    let busy: Vec<String> = web
        .svc
        .store
        .unfinished()
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?
        .into_iter()
        .filter(|t| {
            t.session_pin.as_deref().and_then(|p| p.account.as_deref()) == Some(id.as_str())
        })
        .map(|t| format!("#{}", t.id))
        .collect();
    if !busy.is_empty() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "unfinished tickets have sessions on this account: {}; finish or cancel them first",
                busy.join(", ")
            ),
        ));
    }
    web.svc
        .store
        .delete_account(&id)
        .map_err(|e| ApiError::rejected(&e))?;
    let _ = web.logins.cancel(&id);
    forget_dir(&web, &id)?;
    Ok(Json(json!({ "deleted": id })))
}

fn forget_dir(web: &Web, id: &str) -> Result<(), ApiError> {
    let dir =
        account_dir(&web.svc.settings.daemon.state_dir, id).map_err(|e| ApiError::rejected(&e))?;
    match std::fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cannot remove {}: {e}", dir.display()),
        )),
        _ => Ok(()),
    }
}

async fn status(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<LoginStatus> {
    let (_, a, _) = resolve(&web, &id)?;
    if !crate::install::installed(&a) {
        return Ok(Json(LoginStatus {
            signed_in: None,
            detail: format!(
                "{} is not installed: install it on the Runtimes tab",
                a.command
            ),
        }));
    }
    Ok(Json(login::status(&a).await))
}

async fn progress(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<LoginView> {
    resolve(&web, &id)?;
    web.logins
        .get(&id)
        .map(Json)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no sign-in for {id}")))
}

#[derive(Debug, Default, Deserialize)]
struct StartBody {
    /// An API key, for the CLI's key sign-in. Never kept, logged or returned.
    #[serde(default)]
    key: Option<String>,
}

async fn start(
    State(web): State<Web>,
    Path(id): Path<String>,
    body: Option<Json<StartBody>>,
) -> ApiResult<LoginView> {
    let (_, a, _) = resolve(&web, &id)?;
    let key = body
        .and_then(|Json(b)| b.key)
        .filter(|k| !k.trim().is_empty());
    let view = web
        .logins
        .start(&id, &a, key.as_deref())
        .await
        .map_err(|e| ApiError::rejected(&e))?;
    Ok(Json(view))
}

#[derive(Debug, Deserialize)]
struct InputBody {
    text: String,
}

async fn input(
    State(web): State<Web>,
    Path(id): Path<String>,
    Json(body): Json<InputBody>,
) -> ApiResult<LoginView> {
    resolve(&web, &id)?;
    web.logins
        .input(&id, &body.text)
        .await
        .map_err(|e| ApiError::rejected(&e))?;
    progress(State(web), Path(id)).await
}

async fn cancel(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<LoginView> {
    resolve(&web, &id)?;
    web.logins.cancel(&id).map_err(|e| ApiError::rejected(&e))?;
    progress(State(web), Path(id)).await
}

/// How long the sign-out command may take.
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(20);

/// Sign the account out: the CLI's own sign-out, or, for a stored account
/// whose CLI has none, removing the account's directory.
async fn logout(State(web): State<Web>, Path(id): Path<String>) -> ApiResult<LoginStatus> {
    let (_, a, account) = resolve(&web, &id)?;
    let args = a.logout_args();
    if args.is_empty() {
        if account.is_none() {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "{} has no sign-out command; sign it out in a terminal",
                    a.command
                ),
            ));
        }
        forget_dir(&web, &id)?;
    } else {
        run_logout(&a, &args).await?;
    }
    Ok(Json(login::status(&a).await))
}

async fn run_logout(a: &AgentSettings, args: &[String]) -> Result<(), ApiError> {
    let mut cmd = login::program(&a.command, args, &a.env);
    cmd.stdin(Stdio::null());
    let out = tokio::time::timeout(LOGOUT_TIMEOUT, cmd.output())
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "the sign-out did not finish in time".to_owned(),
            )
        })?
        .map_err(|e| {
            ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("cannot run {}: {e}", a.command),
            )
        })?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&[out.stdout, out.stderr].concat())
        .trim()
        .to_owned();
    Err(ApiError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        format!("the sign-out failed: {text}"),
    ))
}
