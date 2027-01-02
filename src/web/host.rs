//! The routes remote hosts call, and the page's list of hosts.
//!
//! `/host/v1/*` sits outside the page's guard: it takes only the host token
//! (`AMARU_HOST_TOKEN`), never the page's token, and the page's token does
//! not open it. Each request is a `POST` with a JSON body. An unknown
//! session gets `410`: the host must say hello again.
//!
//! Every refusal is a JSON body `{"error": "..."}` (`web::error`), also a
//! body the routes cannot read (`413`, `400`, `415`, `422`). Hosts rely on it:
//! it is how they tell the daemon's refusal, which ends `amaru host`, from a
//! reverse proxy's, which is a lost connection.

use super::{Web, authorized, error};
use crate::host::{
    hub::{HelloError, HostView, NameTaken, UnknownSession},
    protocol::{Done, Hello, Lines, PROTOCOL, Poll},
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{collections::BTreeMap, time::Duration};

/// The environment variable that holds the token hosts present.
pub const HOST_TOKEN_ENV: &str = "AMARU_HOST_TOKEN";

/// The most a host sends in one request.
const BODY_LIMIT: usize = 64 * 1024 * 1024;

/// How long a poll waits for work before it answers with nothing.
const HOLD: Duration = Duration::from_secs(25);

/// The host token, if the environment sets one.
pub fn host_token() -> Option<String> {
    crate::app::env(HOST_TOKEN_ENV)
}

/// The routes hosts call. Add them outside the page's guard.
pub fn routes(web: Web) -> Router<Web> {
    Router::new()
        .route("/host/v1/hello", post(hello))
        .route("/host/v1/poll", post(poll))
        .route("/host/v1/lines", post(lines))
        .route("/host/v1/done", post(done))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn_with_state(web, guard))
}

/// The page's list of hosts, behind the page's guard.
pub fn api_routes() -> Router<Web> {
    Router::new().route("/api/hosts", get(list))
}

/// Accept only the host token, and only when hosts are enabled.
async fn guard(State(web): State<Web>, request: Request, next: Next) -> Response {
    if web.svc.hub.is_none() {
        return disabled();
    }
    match &web.host_token {
        Some(token) if authorized(request.headers(), token) => next.run(request).await,
        _ => error(StatusCode::UNAUTHORIZED, "a valid host token is required"),
    }
}

fn disabled() -> Response {
    error(StatusCode::NOT_FOUND, "hosts are not enabled")
}

fn gone(_: UnknownSession) -> Response {
    error(StatusCode::GONE, "unknown session: say hello again")
}

/// A host on the page: what the hub knows, how many tickets the settings
/// let it run at once, and how many unfinished tickets are tied to it.
/// `tickets` may hold more than `slots` after a reload lowered it: the host
/// keeps them and takes no new one. At 0 `slots` it takes no new ticket and
/// is `finishing` the tickets it has, one at a time.
#[derive(Serialize)]
struct HostEntry {
    #[serde(flatten)]
    view: HostView,
    slots: usize,
    finishing: usize,
}

async fn list(State(web): State<Web>) -> Result<Response, super::api::ApiError> {
    let Some(hub) = &web.svc.hub else {
        return Ok(Json(Vec::<HostEntry>::new()).into_response());
    };
    let settings = &web.svc.settings.daemon.hosts;
    let tied = Finishing::read(&web.svc)?;
    let hosts: Vec<HostEntry> = (hub.hosts().into_iter())
        .map(|view| HostEntry {
            slots: settings.slots(&view.name),
            finishing: tied.on_host(&view.name),
            view,
        })
        .collect();
    Ok(Json(hosts).into_response())
}

/// The unfinished tickets tied to each machine, which a machine at 0 slots
/// still finishes: those whose worktree is on the daemon's machine, and
/// those of each host. Nothing is tied anywhere without hosts. One read of
/// the store, and no call to the forge.
#[derive(Debug, Default)]
pub(super) struct Finishing {
    /// On the daemon's machine.
    pub here: usize,
    /// By host name.
    hosts: BTreeMap<String, usize>,
}

impl Finishing {
    pub fn read(svc: &crate::lifecycle::Services) -> anyhow::Result<Self> {
        let mut tied = Self::default();
        if svc.hub.is_none() {
            return Ok(tied);
        }
        for ticket in svc.store.unfinished()? {
            if let Some(host) = ticket.host() {
                *tied.hosts.entry(host.to_owned()).or_default() += 1;
            } else if crate::scheduler::tied_here(&ticket, true) {
                tied.here += 1;
            }
        }
        Ok(tied)
    }

    pub fn on_host(&self, host: &str) -> usize {
        self.hosts.get(host).copied().unwrap_or(0)
    }
}

/// A JSON request body, refused with the daemon's JSON error: axum's own
/// answer is plain text, which a host would take for a proxy's.
struct Body<T>(T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Body<T> {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Response> {
        match Json::<T>::from_request(request, state).await {
            Ok(Json(body)) => Ok(Self(body)),
            Err(rejection) => Err(error(rejection.status(), &rejection.body_text())),
        }
    }
}

async fn hello(State(web): State<Web>, Body(h): Body<Hello>) -> Response {
    let Some(hub) = &web.svc.hub else {
        return disabled();
    };
    if h.protocol != PROTOCOL {
        let message = format!("protocol {} is not supported, use {PROTOCOL}", h.protocol);
        return error(StatusCode::UPGRADE_REQUIRED, &message);
    }
    match hub.hello(h) {
        Ok(welcome) => {
            web.svc.wake.notify_one();
            Json(welcome).into_response()
        }
        Err(HelloError::Taken(NameTaken(name))) => {
            let message = format!("a host named {name} is already connected");
            error(StatusCode::CONFLICT, &message)
        }
        Err(HelloError::Closed(_)) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "the daemon is shutting down",
        ),
    }
}

async fn poll(State(web): State<Web>, Body(p): Body<Poll>) -> Response {
    let Some(hub) = &web.svc.hub else {
        return disabled();
    };
    match hub.poll(p, HOLD).await {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => gone(e),
    }
}

async fn lines(State(web): State<Web>, Body(l): Body<Lines>) -> Response {
    let Some(hub) = &web.svc.hub else {
        return disabled();
    };
    match hub.lines(l) {
        Ok(()) => Json(serde_json::json!({})).into_response(),
        Err(e) => gone(e),
    }
}

async fn done(State(web): State<Web>, Body(d): Body<Done>) -> Response {
    let Some(hub) = &web.svc.hub else {
        return disabled();
    };
    match hub.done(d) {
        Ok(()) => Json(serde_json::json!({})).into_response(),
        Err(e) => gone(e),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ACTION_HEADER, live_router_with};
    use crate::{
        host::protocol::{Op, PROTOCOL},
        live::Live,
        testing::Fake,
        ticket::State,
    };
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode, header},
    };
    use serde_json::{Value, json};
    use std::{path::PathBuf, sync::Arc};
    use tower::ServiceExt;

    const WEB: &str = "web-token";
    const HOST: &str = "host-token";

    async fn app() -> (Router, Arc<crate::host::Hub>) {
        let fake = Fake::new("").await;
        let hub = crate::host::Hub::new();
        let mut svc = Arc::unwrap_or_clone(Arc::clone(&fake.svc));
        svc.hub = Some(Arc::clone(&hub));
        let live = Live::new(svc);
        let router = live_router_with(live, Some(WEB.into()), Some(HOST.into()));
        (router, hub)
    }

    async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn post(path: &str, token: Option<&str>, body: &Value) -> Request<Body> {
        let mut request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(ACTION_HEADER, "1");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        request.body(Body::from(body.to_string())).unwrap()
    }

    fn hello_body(name: &str) -> Value {
        json!({"protocol": PROTOCOL, "name": name, "instance": "i1",
               "root": "/r", "platform": "p", "version": "v"})
    }

    async fn say_hello(app: &Router, name: &str) -> String {
        let (status, body) = send(app, post("/host/v1/hello", Some(HOST), &hello_body(name))).await;
        assert_eq!(status, StatusCode::OK);
        body["session"].as_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn the_web_token_does_not_open_the_host_routes() {
        let (app, _) = app().await;
        for token in [Some(WEB), Some("wrong"), None] {
            for path in ["hello", "poll", "lines", "done"] {
                let uri = format!("/host/v1/{path}");
                let (status, _) = send(&app, post(&uri, token, &hello_body("m"))).await;
                assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} with {token:?}");
            }
        }
    }

    #[tokio::test]
    async fn the_host_token_does_not_open_the_api() {
        let (app, _) = app().await;
        let get = |token: &str| {
            Request::get("/api/hosts")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap()
        };
        assert_eq!(send(&app, get(HOST)).await.0, StatusCode::UNAUTHORIZED);
        let (status, body) = send(&app, get(WEB)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!([]));
        let (status, _) = send(
            &app,
            Request::get("/api/tickets").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn hello_poll_lines_and_done_round_trip() {
        let (app, hub) = app().await;
        let session = say_hello(&app, "mac").await;
        let op = Op::Exists {
            path: PathBuf::from("/x"),
        };
        let mut handle = hub.start("mac", op).unwrap();
        let poll = json!({"session": session, "running": []});
        let (status, answer) = send(&app, post("/host/v1/poll", Some(HOST), &poll)).await;
        assert_eq!(status, StatusCode::OK);
        let id = answer["calls"][0]["id"].as_str().unwrap().to_string();
        let lines = json!({"session": session, "call": id, "seq": 0, "lines": ["hi"]});
        let (status, _) = send(&app, post("/host/v1/lines", Some(HOST), &lines)).await;
        assert_eq!(status, StatusCode::OK);
        let result = json!({"Ok": {"exists": true}});
        let done = json!({"session": session, "call": id, "result": result});
        let (status, _) = send(&app, post("/host/v1/done", Some(HOST), &done)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(matches!(
            handle.next().await,
            crate::host::hub::CallEvent::Lines(_)
        ));
        assert!(matches!(
            handle.next().await,
            crate::host::hub::CallEvent::Done(Ok(_))
        ));
    }

    #[tokio::test]
    async fn the_page_lists_the_hosts() {
        let (app, _) = app().await;
        say_hello(&app, "mac").await;
        let get = Request::get("/api/hosts")
            .header(header::AUTHORIZATION, format!("Bearer {WEB}"))
            .body(Body::empty())
            .unwrap();
        let (_, hosts) = send(&app, get).await;
        assert_eq!(hosts[0]["name"], "mac");
        assert_eq!(hosts[0]["online"], true);
        assert_eq!(hosts[0]["tickets"], json!([]));
        assert_eq!(
            hosts[0]["slots"], 1,
            "a host the settings do not name runs one"
        );
    }

    #[tokio::test]
    async fn the_page_shows_which_tickets_hold_a_host_and_how_many_it_runs() {
        let fake = Fake::new("").await;
        let hub = crate::host::Hub::new();
        let mut svc = Arc::unwrap_or_clone(Arc::clone(&fake.svc));
        let mut settings = (*svc.settings).clone();
        let mac = crate::settings::HostSettings {
            slots: 3,
            ..Default::default()
        };
        settings.daemon.hosts.hosts.insert("mac".into(), mac);
        svc.settings = Arc::new(settings);
        svc.hub = Some(Arc::clone(&hub));
        let app = live_router_with(Live::new(svc), Some(WEB.into()), Some(HOST.into()));
        say_hello(&app, "mac").await;
        let three = |_: &str| 3;
        let _first = hub.reserve(7, None, &|_| true, &three).unwrap();
        let _second = hub.reserve(4, None, &|_| true, &three).unwrap();
        let get = Request::get("/api/hosts")
            .header(header::AUTHORIZATION, format!("Bearer {WEB}"))
            .body(Body::empty())
            .unwrap();
        let (_, hosts) = send(&app, get).await;
        assert_eq!(hosts[0]["tickets"], json!([4, 7]));
        assert_eq!(hosts[0]["slots"], 3);
        assert_eq!(hosts[0]["finishing"], 0, "no unfinished ticket is tied");
    }

    #[tokio::test]
    async fn the_page_counts_the_tickets_a_host_at_zero_is_finishing() {
        let fake = Fake::new("").await;
        let hub = crate::host::Hub::new();
        let mut svc = Arc::unwrap_or_clone(Arc::clone(&fake.svc));
        let mut settings = (*svc.settings).clone();
        let mac = crate::settings::HostSettings {
            slots: 0,
            ..Default::default()
        };
        settings.daemon.hosts.hosts.insert("mac".into(), mac);
        svc.settings = Arc::new(settings);
        svc.hub = Some(Arc::clone(&hub));
        // Two unfinished tickets on mac, one finished there, one elsewhere.
        for (number, host) in [(1, "mac"), (2, "mac"), (3, "mac"), (4, "mini")] {
            fake.forge.update_issue(number, |_| {});
            let mut ticket = fake.claim(number).await;
            ticket.set_host(Some(host));
            ticket.state = [State::Queued, State::Done][usize::from(number == 3)];
            fake.svc.store.save(&mut ticket).unwrap();
        }
        let app = live_router_with(Live::new(svc), Some(WEB.into()), Some(HOST.into()));
        say_hello(&app, "mac").await;
        let get = Request::get("/api/hosts")
            .header(header::AUTHORIZATION, format!("Bearer {WEB}"))
            .body(Body::empty())
            .unwrap();
        let (_, hosts) = send(&app, get).await;
        assert_eq!(hosts[0]["slots"], 0);
        assert_eq!(hosts[0]["finishing"], 2, "{hosts:#}");
    }

    #[tokio::test]
    async fn an_unknown_session_gets_410_and_a_bad_protocol_426() {
        let (app, _) = app().await;
        let stale = json!({"session": "nope", "running": []});
        let (status, _) = send(&app, post("/host/v1/poll", Some(HOST), &stale)).await;
        assert_eq!(status, StatusCode::GONE);
        let lines = json!({"session": "nope", "call": "c", "seq": 0, "lines": []});
        let (status, _) = send(&app, post("/host/v1/lines", Some(HOST), &lines)).await;
        assert_eq!(status, StatusCode::GONE);
        let mut hello = hello_body("mac");
        hello["protocol"] = json!(PROTOCOL + 1);
        let (status, _) = send(&app, post("/host/v1/hello", Some(HOST), &hello)).await;
        assert_eq!(status, StatusCode::UPGRADE_REQUIRED);
    }

    /// What the daemon answers, with the content type, as a host reads it.
    async fn answer(app: &Router, request: Request<Body>) -> (u16, String, String) {
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let kind = response.headers().get(header::CONTENT_TYPE);
        let kind = kind
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, kind, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn every_refusal_is_a_json_error() {
        let (app, _) = app().await;
        let wrong = post("/host/v1/hello", Some("wrong"), &hello_body("m"));
        let mut old = hello_body("m");
        old["protocol"] = json!(PROTOCOL + 1);
        let protocol = post("/host/v1/hello", Some(HOST), &old);
        let big = Request::post("/host/v1/done")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {HOST}"))
            .body(Body::from(vec![b' '; super::BODY_LIMIT + 1]))
            .unwrap();
        let cases = [(wrong, 401), (protocol, 426), (big, 413)];
        for (request, expected) in cases {
            let (status, kind, text) = answer(&app, request).await;
            assert_eq!(status, expected, "{text}");
            let body: Value = serde_json::from_str(&text).unwrap();
            assert!(body["error"].is_string(), "{status}: {text}");
            assert!(
                crate::host::client::stops_the_host(status, &kind, &text),
                "a host takes the daemon's {status} for its refusal: {text}"
            );
        }
        // A body the route cannot read is refused the same way.
        let bad = post("/host/v1/poll", Some(HOST), &json!({"nope": 1}));
        let (status, _, text) = answer(&app, bad).await;
        assert_eq!(status, 422);
        let body: Value = serde_json::from_str(&text).unwrap();
        assert!(body["error"].is_string(), "{text}");
    }

    #[tokio::test]
    async fn hello_wakes_the_scheduler() {
        let fake = Fake::new("").await;
        let wake = Arc::clone(&fake.svc.wake);
        let mut svc = Arc::unwrap_or_clone(Arc::clone(&fake.svc));
        svc.hub = Some(crate::host::Hub::new());
        let router = live_router_with(Live::new(svc), None, Some(HOST.into()));
        say_hello(&router, "mac").await;
        tokio::time::timeout(std::time::Duration::from_secs(1), wake.notified())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn without_a_hub_the_host_routes_do_not_exist() {
        let fake = Fake::new("").await;
        let router = live_router_with(
            Live::new(Arc::unwrap_or_clone(fake.svc)),
            None,
            Some(HOST.into()),
        );
        let (status, _) = send(
            &router,
            post("/host/v1/hello", Some(HOST), &hello_body("m")),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
