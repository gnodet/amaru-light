//! The web interface: a small page and the JSON API it uses.
//!
//! `amaru serve` starts it next to the scheduler. Both share the services,
//! so an action taken on the page is the same as the one on the command
//! line. Set `AMARU_WEB_TOKEN` to require a token for the API.

mod accounts;
mod api;
mod assets;
mod browse;
mod changes;
mod config;
mod costs;
mod cron;
mod disk;
mod follow_ups;
mod mcp;
mod notifications;
mod profiles;
mod roles;
mod runtimes;
mod setup;
mod token;
mod workflows;

use crate::{
    lifecycle::Services,
    live::Live,
    login::{Logins, Of},
    scheduler::log,
};
use anyhow::{Context, Result};
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use std::{net::SocketAddr, sync::Arc};
use tokio::sync::watch;

pub use token::TOKEN_FILE;

/// The environment variable that holds the API token, if any.
pub const TOKEN_ENV: &str = "AMARU_WEB_TOKEN";

/// The header every request that changes something must carry. A page on
/// another site cannot send it without a CORS preflight, which is refused.
const ACTION_HEADER: &str = "x-amaru-action";

#[derive(Debug)]
struct Web {
    /// The services as they were when this request started.
    svc: Arc<Services>,
    live: Arc<Live>,
    token: Option<String>,
    /// Account sign-ins started from the page, by account id.
    logins: Arc<Logins>,
    /// Runtime installs and uninstalls started from the page, by runtime.
    installs: Arc<Logins>,
}

/// axum clones the state for each request: each clone takes the services
/// as they are now, so a request sees the latest settings, all through.
impl Clone for Web {
    fn clone(&self) -> Self {
        Self {
            svc: self.live.current(),
            live: Arc::clone(&self.live),
            token: self.token.clone(),
            logins: Arc::clone(&self.logins),
            installs: Arc::clone(&self.installs),
        }
    }
}

impl Web {
    /// Rebuild the services after a settings change, and use them for the
    /// rest of this request.
    fn reload(&mut self) -> Result<()> {
        self.svc = self.live.reload()?;
        Ok(())
    }
}

/// Build the routes for services that do not change, with `token`
/// required by the API when set.
pub fn router(svc: Arc<Services>, token: Option<String>) -> Router {
    live_router(Live::new(Arc::unwrap_or_clone(svc)), token)
}

/// Build the routes, with `token` required by the API when set.
pub fn live_router(live: Arc<Live>, token: Option<String>) -> Router {
    let svc = live.current();
    let logins = |of| Arc::new(Logins::telling(svc.store.changes(), of));
    let web = Web {
        live,
        token,
        logins: logins(Of::SignIns),
        installs: logins(Of::Installs),
        svc,
    };
    let api = api::routes()
        .merge(runtimes::routes())
        .merge(accounts::routes())
        .merge(roles::routes())
        .merge(mcp::routes())
        .merge(profiles::routes())
        .merge(workflows::routes())
        .merge(cron::routes())
        .merge(notifications::routes())
        .merge(disk::routes())
        .merge(browse::routes())
        .merge(follow_ups::routes())
        .merge(config::routes())
        .merge(setup::routes())
        .merge(costs::routes())
        .merge(changes::routes())
        .layer(middleware::from_fn_with_state(web.clone(), guard));
    assets::routes().merge(api).with_state(web)
}

/// Listen on `web.listen` and serve the page in the background until `stop`
/// is set. Fails at once when the address cannot be used. Port 0 lets the
/// system pick a free port; the `web: http://…` log line names the port it
/// picked.
pub async fn start(
    live: Arc<Live>,
    mut stop: watch::Receiver<bool>,
) -> Result<tokio::task::JoinHandle<()>> {
    let svc = live.current();
    let settings = Arc::clone(&svc.settings);
    let listen = settings.daemon.web.listen.clone();
    let addr: SocketAddr = listen.parse().context("invalid web.listen")?;
    let token = token::choose(&settings.state_dir(), &addr, crate::app::env(TOKEN_ENV))?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("cannot listen on {addr} (web.listen)"))?;
    let bound = listener
        .local_addr()
        .context("cannot read the address the web page listens on")?;
    log(&format!("web: http://{bound}"));
    let app = live_router(live, token);
    tokio::spawn(changes::follow_others(Arc::clone(&svc.store), stop.clone()));
    Ok(tokio::spawn(async move {
        let server = axum::serve(listener, app).with_graceful_shutdown(async move {
            // A dropped sender also ends the server.
            let _ = stop.wait_for(|s| *s).await;
            // The server waits for its open connections, and the pages'
            // streams end only when told to.
            svc.store.changes().close();
        });
        if let Err(e) = server.await {
            log(&format!("web: stopped: {e}"));
        }
    }))
}

/// Check the token and, for changes, the action header.
async fn guard(State(web): State<Web>, request: Request, next: Next) -> Response {
    if let Some(token) = &web.token
        && request.uri().path() != "/api/health"
        && !authorized(request.headers(), token)
    {
        return error(StatusCode::UNAUTHORIZED, "a valid token is required");
    }
    if request.method() != Method::GET && !request.headers().contains_key(ACTION_HEADER) {
        return error(StatusCode::FORBIDDEN, "missing the x-amaru-action header");
    }
    next.run(request).await
}

fn authorized(headers: &HeaderMap, token: &str) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|given| same(given.as_bytes(), token.as_bytes()))
}

/// Compare without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn error(status: StatusCode, message: &str) -> Response {
    let body = serde_json::json!({ "error": message });
    (status, axum::Json(body)).into_response()
}

#[cfg(test)]
mod tests;
