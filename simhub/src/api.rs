//! The HTTP side: one handler that reads the request and dispatches on its
//! path, so that a call without a route is recorded instead of lost.

use crate::{
    Hub, git,
    model::{self, Comment, Item, Pr, Repo, State, closes},
};
use anyhow::{Context, Result};
use axum::{
    Router,
    body::Bytes,
    extract::State as Shared,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

mod gitdata;

pub fn router(hub: Arc<Hub>) -> Router {
    Router::new().fallback(handle).with_state(hub)
}

/// A request, read.
pub struct Req {
    pub method: Method,
    pub segs: Vec<String>,
    pub query: BTreeMap<String, String>,
    pub body: Value,
    /// Empty for a request without a token (Jira allows reading so).
    pub login: String,
}

impl Req {
    /// The page of `all` the query asks for, as GitHub cuts its lists: 30
    /// items unless `per_page` says otherwise, and never more than 100.
    fn page(&self, all: Vec<Value>) -> Vec<Value> {
        let number = |key: &str| self.query.get(key).and_then(|v| v.parse::<usize>().ok());
        let size = number("per_page").unwrap_or(30).min(100);
        let skip = number("page").unwrap_or(1).saturating_sub(1) * size;
        all.into_iter().skip(skip).take(size).collect()
    }

    fn field(&self, key: &str) -> String {
        self.given(key).unwrap_or_default()
    }

    /// The field `key`, when the request has it.
    fn given(&self, key: &str) -> Option<String> {
        let from_body = self.body[key].as_str().map(str::to_owned);
        from_body.or_else(|| self.query.get(key).cloned())
    }
}

/// An answer: a status and JSON.
pub type Answer = (StatusCode, Value);

pub fn fail(status: StatusCode, message: &str) -> Answer {
    let docs = "https://docs.github.com/rest";
    (
        status,
        json!({ "message": message, "documentation_url": docs }),
    )
}

pub fn not_found() -> Answer {
    fail(StatusCode::NOT_FOUND, "Not Found")
}

async fn handle(
    Shared(hub): Shared<Arc<Hub>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let line = line_of(&method, &uri);
    hub.lock().requests.push(line.clone());
    let response = respond_to(&hub, method, &uri, &headers, &body).await;
    if response.status() != StatusCode::NOT_MODIFIED {
        hub.lock().full_cost.push(line);
    }
    response
}

/// How a request is recorded: `METHOD /path?query`.
fn line_of(method: &Method, uri: &Uri) -> String {
    let path = uri.path_and_query().map_or("/", |p| p.as_str());
    format!("{method} {path}")
}

/// Answer a request that `handle` has recorded.
async fn respond_to(
    hub: &Hub,
    method: Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: &Bytes,
) -> Response {
    let line = line_of(&method, uri);
    let jira = uri.path().starts_with("/jira/");
    let login = match sign_in(hub, uri.path(), headers) {
        Ok(login) => login,
        Err(refused) => return json_response(refused),
    };
    let fault = hub.lock().fault(method.as_str(), uri.path(), body);
    if let Some(fault) = fault.as_ref().filter(|f| !f.after) {
        return json_response(faulted(fault));
    }
    let mut req = read(method, uri, body, login.unwrap_or_default());
    if uri.path().starts_with("/wanaku/") {
        // Wanaku does not decode the names in a path.
        let raw = uri.path().split('/').filter(|s| !s.is_empty());
        req.segs = raw.map(str::to_owned).collect();
        let answer = crate::wanaku::dispatch(hub, &req).unwrap_or_else(|| {
            hub.lock().unknown.push(line.clone());
            not_found()
        });
        return json_response(fault.as_ref().map_or(answer, faulted));
    }
    let answer = route(hub, &req, jira, line.clone()).await;
    let answer = fault.as_ref().map_or(answer, faulted);
    respond(hub, &req, headers, &line, answer)
}

/// Turn an answer into a response, with GitHub's conditional-GET handling: a
/// `200` to a GET carries an `ETag` (a hash of the body), and a matching
/// `If-None-Match` gets a `304` with an empty body instead. The 304 is
/// recorded so a test can see an idle poll cost nothing.
fn respond(
    hub: &Hub,
    req: &Req,
    headers: &HeaderMap,
    line: &str,
    (status, value): Answer,
) -> Response {
    if req.method != Method::GET || status != StatusCode::OK {
        return json_response((status, value));
    }
    // The log of a job, which is no JSON and has no ETag.
    if let Value::String(text) = value {
        return text.into_response();
    }
    let etag = etag_of(&value);
    let matched = headers
        .get("if-none-match")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == etag);
    if matched {
        hub.lock().not_modified.push(line.to_owned());
        return (StatusCode::NOT_MODIFIED, [("etag", etag)]).into_response();
    }
    (status, [("etag", etag)], axum::Json(value)).into_response()
}

/// An ETag for a response body: a quoted hash of its JSON, as GitHub sends a
/// content-derived ETag. Deterministic for the same value, so the daemon's
/// stored ETag matches again while nothing has changed.
fn etag_of(value: &Value) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_vec(value)
        .unwrap_or_default()
        .hash(&mut hasher);
    format!("\"{:016x}\"", hasher.finish())
}

/// The answer of a request, recorded as unknown when it has no route.
async fn route(hub: &Hub, req: &Req, jira: bool, line: String) -> Answer {
    let routed = if jira {
        Ok(crate::jira::dispatch(hub, req))
    } else {
        dispatch(hub, req).await
    };
    match routed {
        Ok(Some(answer)) => answer,
        Ok(None) => {
            hub.lock().unknown.push(line);
            not_found()
        }
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}")),
    }
}

/// The answer of a request that `fault` makes fail.
fn faulted(fault: &model::Fault) -> Answer {
    let status = StatusCode::from_u16(fault.status).unwrap_or(StatusCode::BAD_GATEWAY);
    fail(status, status.canonical_reason().unwrap_or("Server Error"))
}

/// Who the request signs in as, or the answer that refuses it.
///
/// Jira also takes Basic auth, as a Jira Server with passwords or Jira Cloud
/// with API tokens do: any password signs in as the user named. A password
/// that is a token simhub knows is a personal access token, which the ASF's
/// Jira refuses that way (403 `AUTHENTICATION_DENIED`): it only takes one as
/// a bearer token.
fn sign_in(hub: &Hub, path: &str, headers: &HeaderMap) -> Result<Option<String>, Answer> {
    let jira = path.starts_with("/jira/");
    // Wanaku's management API has no authentication.
    let wanaku = path.starts_with("/wanaku/");
    if jira && let Some((user, password)) = basic(headers) {
        if hub.lock().tokens.contains_key(&password) {
            return Err(fail(StatusCode::FORBIDDEN, "AUTHENTICATION_DENIED"));
        }
        return Ok(Some(user));
    }
    let login = caller(hub, headers);
    if login.is_none() && !wanaku && (!jira || headers.contains_key("authorization")) {
        return Err(fail(StatusCode::UNAUTHORIZED, "Bad credentials"));
    }
    Ok(login)
}

/// The user and password of a Basic auth header.
fn basic(headers: &HeaderMap) -> Option<(String, String)> {
    let encoded = headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Basic ")?;
    let decoded = String::from_utf8(STANDARD.decode(encoded.trim()).ok()?).ok()?;
    let (user, password) = decoded.split_once(':')?;
    Some((user.to_owned(), password.to_owned()))
}

/// The login of the token in `Authorization`, when simhub knows it.
fn caller(hub: &Hub, headers: &HeaderMap) -> Option<String> {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("token ")
                .or_else(|| v.strip_prefix("Bearer "))
        })?;
    hub.lock().tokens.get(token).cloned()
}

fn read(method: Method, uri: &Uri, body: &Bytes, login: String) -> Req {
    Req {
        method,
        segs: uri
            .path()
            .split('/')
            .filter(|s| !s.is_empty())
            .map(decode)
            .collect(),
        query: uri.query().map(parse_query).unwrap_or_default(),
        body: serde_json::from_slice(body).unwrap_or(Value::Null),
        login,
    }
}

fn json_response((status, value): Answer) -> Response {
    (status, axum::Json(value)).into_response()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (b'+', _) => {
                out.push(b' ');
                i += 1;
            }
            (other, _) => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query(query: &str) -> BTreeMap<String, String> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (decode(k), decode(v)))
        .collect()
}

/// The answer for a route, or `None` for a call simhub does not know.
async fn dispatch(hub: &Hub, req: &Req) -> Result<Option<Answer>> {
    let segs: Vec<&str> = req.segs.iter().map(String::as_str).collect();
    let get = req.method == Method::GET;
    let post = req.method == Method::POST;
    let answer = match segs.as_slice() {
        ["user"] if get => (StatusCode::OK, json!({ "login": req.login })),
        ["users", login] if get => user(hub, login),
        ["graphql"] if post => graphql(hub, req),
        ["search", "issues"] if get => search(hub, req),
        // Newer `gh` releases look for event subscriptions; there are none.
        ["event-subscriptions"] if get => (StatusCode::OK, json!([])),
        ["repos", owner, name, rest @ ..] => {
            let repo = format!("{owner}/{name}");
            if hub.lock().repo(&repo).is_none() {
                return Ok(Some(not_found()));
            }
            match repos(hub, req, &repo, rest).await? {
                Some(answer) => answer,
                None => return Ok(None),
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(answer))
}

/// An account simhub knows; its id is made from the login.
fn user(hub: &Hub, login: &str) -> Answer {
    let state = hub.lock();
    let known = state
        .tokens
        .values()
        .find(|l| l.eq_ignore_ascii_case(login));
    known.map_or_else(not_found, |login| {
        let id: u64 = login.bytes().map(u64::from).sum();
        let name = format!("The {login}");
        (
            StatusCode::OK,
            json!({ "login": login, "id": id, "name": name }),
        )
    })
}

/// Routes under `/repos/{owner}/{name}`.
async fn repos(hub: &Hub, req: &Req, repo: &str, rest: &[&str]) -> Result<Option<Answer>> {
    let (get, post) = (req.method == Method::GET, req.method == Method::POST);
    let number = rest.get(1).and_then(|n| n.parse::<u64>().ok());
    let answer = match (rest, number) {
        ([], _) if get => repository(hub, req, repo),
        (["forks"], _) if post => fork(hub, req, repo).await?,
        (["merge-upstream" | "compare", ..], _) => return forks(hub, req, repo, rest).await,
        (["milestones"], _) if get => (StatusCode::OK, json!([])),
        (["commits", sha, "check-runs"], _) if get => check_runs(hub, req, repo, sha),
        (["actions", "runs"], _) if get => list_runs(hub, req, repo),
        (["actions", "jobs", id, "logs"], _) if get => job_log(hub, repo, id),
        (["actions", "runs", id, call @ ..], _) => {
            return Ok(actions_run(hub, req, repo, id, call));
        }
        (["issues", ..], _) => return Ok(issues(hub, req, repo, &rest[1..], number)),
        (["pulls", ..], _) => return pulls(hub, req, repo, &rest[1..], number).await,
        (["contents", ..] | ["git", "blobs", _], _) if get => file(hub, repo, rest),
        (["commits" | "git", ..], _) => return gitdata::routes(hub, req, repo, rest).await,
        _ => return Ok(None),
    };
    Ok(Some(answer))
}

/// `GET /repos/{owner}/{name}`, as the caller sees it.
fn repository(hub: &Hub, req: &Req, repo: &str) -> Answer {
    with_repo(hub, repo, |s, r| {
        (StatusCode::OK, model::repo_json(s, r, &req.login))
    })
}

/// Routes under `/repos/{owner}/{name}/issues`.
fn issues(hub: &Hub, req: &Req, repo: &str, rest: &[&str], number: Option<u64>) -> Option<Answer> {
    let get = req.method == Method::GET;
    let post = req.method == Method::POST;
    Some(match (rest, number) {
        ([], _) if get => list_issues(hub, req, repo),
        ([], _) if post => create_issue(hub, req, repo),
        ([_], Some(n)) if req.method == Method::PATCH => close_issue(hub, req, repo, n),
        ([_], Some(n)) if get => with_item(hub, repo, n, |r, i| {
            (StatusCode::OK, model::issue_json(r, i))
        }),
        ([_, "dependencies", "blocked_by"], Some(_)) if get => (StatusCode::OK, json!([])),
        ([_, "events"], Some(n)) if get => {
            with_item(hub, repo, n, |_, i| (StatusCode::OK, model::events_json(i)))
        }
        ([_, "comments"], Some(n)) if get => list_comments(hub, req, repo, n),
        ([_, "comments"], Some(n)) if post => add_comment(hub, req, repo, n),
        ([_, "labels"], Some(n)) if get => with_item(hub, repo, n, |r, i| {
            (StatusCode::OK, model::issue_json(r, i)["labels"].clone())
        }),
        ([_, "labels"], Some(n)) if post => add_labels(hub, req, repo, n),
        ([_, "labels", label], Some(n)) if req.method == Method::DELETE => {
            remove_label(hub, req, repo, n, label)
        }
        _ => return None,
    })
}

/// Routes under `/repos/{owner}/{name}/pulls`.
async fn pulls(
    hub: &Hub,
    req: &Req,
    repo: &str,
    rest: &[&str],
    number: Option<u64>,
) -> Result<Option<Answer>> {
    let get = req.method == Method::GET;
    let post = req.method == Method::POST;
    Ok(Some(match (rest, number) {
        ([], _) if get => list_pulls(hub, req, repo).await?,
        ([], _) if post => open_pull(hub, req, repo).await?,
        ([_], Some(n)) if req.method == Method::PATCH => edit_pull(hub, req, repo, n).await?,
        ([_], Some(n)) if get => shown_pull(hub, repo, n).await?,
        ([_, "commits"], Some(n)) if get => commits(hub, req, repo, n).await?,
        ([_, "reviews"], Some(n)) if get => reviews(hub, req, repo, n, |p| (&p.reviews, "PRR")),
        ([_, "reviews"], Some(n)) if post => submit_review(hub, req, repo, n).await?,
        ([_, "comments"], Some(n)) if get => {
            reviews(hub, req, repo, n, |p| (&p.line_comments, "PRRC"))
        }
        ([_, "comments", id, "replies"], Some(n)) if post => reply(hub, req, repo, n, id),
        ([_, "requested_reviewers"], Some(n)) if get => requested_reviewers(hub, repo, n),
        ([_, "requested_reviewers"], Some(n)) if post => request_review(hub, req, repo, n),
        _ => return Ok(None),
    }))
}

/// The commits of a pull request, oldest first, as they were before it merged.
async fn commits(hub: &Hub, req: &Req, repo: &str, number: u64) -> Result<Answer> {
    let item = hub.lock().repo(repo).and_then(|r| r.item(number).cloned());
    let Some(pr) = item.and_then(|i| i.pr) else {
        return Ok(not_found());
    };
    let base = hub.path(repo);
    let since = if pr.merged {
        format!("{}^1", pr.merge_commit)
    } else {
        let _refs = hub.refs.lock().await;
        git::fetch_head(&base, &hub.path(&pr.head_repo), &pr.head_ref, number).await?;
        format!("refs/heads/{}", pr.base)
    };
    let range = format!("{since}..refs/pull/{number}/head");
    let log = ["log", "--reverse", "--format=%H%x09%ae%x09%aI", &range];
    let log = git::git(&base, &log).await?;
    let listed = log.lines().filter_map(|line| {
        let mut parts = line.split('\t');
        let (sha, email, date) = (parts.next()?, parts.next()?, parts.next()?);
        Some(json!({ "sha": sha, "commit": { "author": { "email": email, "date": date } } }))
    });
    Ok((StatusCode::OK, Value::Array(req.page(listed.collect()))))
}

/// The reviewers currently requested on a pull request.
fn requested_reviewers(hub: &Hub, repo: &str, number: u64) -> Answer {
    with_item(hub, repo, number, |_, i| match &i.pr {
        Some(pr) => {
            let users: Vec<Value> = pr
                .requested_reviewers
                .iter()
                .map(|l| json!({ "login": l }))
                .collect();
            (StatusCode::OK, json!({ "users": users, "teams": [] }))
        }
        None => not_found(),
    })
}

/// Re-request a review from each login in `reviewers[]`. Like GitHub, answer 404
/// to an account without triage access, refuse with 422 when one of them is the
/// pull request's author, and otherwise add them without duplicating one already
/// requested.
fn request_review(hub: &Hub, req: &Req, repo: &str, number: u64) -> Answer {
    let given = req.body["reviewers"].as_array().into_iter().flatten();
    let reviewers: Vec<String> = given
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let mut state = hub.lock();
    if !may_triage(&state, req, repo) {
        return not_found();
    }
    let Some(item) = state.repo_mut(repo).and_then(|r| r.item_mut(number)) else {
        return not_found();
    };
    let author = item.user.clone();
    let Some(pr) = item.pr.as_mut() else {
        return not_found();
    };
    if reviewers.iter().any(|l| l.eq_ignore_ascii_case(&author)) {
        return invalid("Review cannot be requested from pull request author.");
    }
    for login in reviewers {
        pr.request_review(&login);
    }
    let value = pull_sync(&state, repo, number);
    (StatusCode::CREATED, value)
}

/// Submit a review. Like GitHub, refuse a review with a comment on a line that
/// the diff does not show.
async fn submit_review(hub: &Hub, req: &Req, repo: &str, number: u64) -> Result<Answer> {
    let commit = req.field("commit_id");
    let given = req.body["comments"].as_array().into_iter().flatten();
    let notes: Vec<Comment> = given.map(|c| said_about(req, c, &commit)).collect();
    let base = {
        let state = hub.lock();
        let item = state.repo(repo).and_then(|r| r.item(number));
        item.and_then(|i| Some(i.pr.as_ref()?.base.clone()))
    };
    let Some(base) = base else {
        return Ok(not_found());
    };
    let range = format!("{base}...{commit}");
    for note in &notes {
        let path = note.path.as_deref().unwrap_or_default();
        let line = note.line.unwrap_or_default();
        if !git::shows(&hub.path(repo), &range, (path, line)).await? {
            return Ok(invalid("Unprocessable Entity: Line could not be resolved"));
        }
    }
    Ok(add_review(hub, req, (repo, number), notes))
}

/// What `given` says about `commit`: a review, or its comment on a line.
fn said_about(req: &Req, given: &Value, commit: &str) -> Comment {
    Comment {
        user: req.login.clone(),
        body: given["body"].as_str().unwrap_or_default().into(),
        path: given["path"].as_str().map(str::to_owned),
        line: given["line"].as_u64(),
        commit: Some(commit.to_owned()).filter(|c| !c.is_empty()),
        created_at: model::now(),
        ..Comment::default()
    }
}

/// Keep a review and its comments on lines. Like GitHub, refuse an approval or a
/// request for changes by the author of the pull request.
fn add_review(
    hub: &Hub,
    req: &Req,
    (repo, number): (&str, u64),
    mut notes: Vec<Comment>,
) -> Answer {
    let Some(state_of) = review_state(&req.field("event")) else {
        return invalid("Event is invalid");
    };
    let mut state = hub.lock();
    let id = state.next_id();
    notes
        .iter_mut()
        .for_each(|n| (n.id, n.review) = (state.next_id(), Some(id)));
    let Some(item) = state.repo_mut(repo).and_then(|r| r.item_mut(number)) else {
        return not_found();
    };
    let own = item.user.eq_ignore_ascii_case(&req.login);
    let Some(pr) = item.pr.as_mut() else {
        return not_found();
    };
    if own && state_of != "COMMENTED" {
        return invalid("Review Can not review your own pull request");
    }
    let review = Comment {
        id,
        state: Some(state_of.into()),
        ..said_about(req, &req.body, &req.field("commit_id"))
    };
    let answer = model::comment_json(&review, "PRR");
    pr.reviews.push(review);
    pr.line_comments.extend(notes);
    // GitHub takes a review as the answer to the request for it.
    pr.requested_reviewers
        .retain(|l| !l.eq_ignore_ascii_case(&req.login));
    item.touch();
    (StatusCode::OK, answer)
}

/// The state of a review submitted with `event`.
fn review_state(event: &str) -> Option<&'static str> {
    match event {
        "APPROVE" => Some("APPROVED"),
        "REQUEST_CHANGES" => Some("CHANGES_REQUESTED"),
        "COMMENT" => Some("COMMENTED"),
        _ => None,
    }
}

/// The stored pull request as JSON without touching Git: enough for the
/// `requested_reviewers` answer, whose caller does not read the head.
fn pull_sync(state: &State, repo: &str, number: u64) -> Value {
    state
        .repo(repo)
        .and_then(|r| r.item(number).map(|i| model::pr_json(r, i, "", None)))
        .unwrap_or(Value::Null)
}

fn with_repo(hub: &Hub, repo: &str, f: impl FnOnce(&State, &Repo) -> Answer) -> Answer {
    let state = hub.lock();
    state.repo(repo).map_or_else(not_found, |r| f(&state, r))
}

fn with_item(hub: &Hub, repo: &str, number: u64, f: impl FnOnce(&Repo, &Item) -> Answer) -> Answer {
    let state = hub.lock();
    let found = state.repo(repo).and_then(|r| Some((r, r.item(number)?)));
    found.map_or_else(not_found, |(r, i)| f(r, i))
}

fn list_issues(hub: &Hub, req: &Req, repo: &str) -> Answer {
    let wanted_state = req.query.get("state").map_or("open", String::as_str);
    let labels: Vec<&str> = req
        .query
        .get("labels")
        .map(|l| l.split(',').collect())
        .unwrap_or_default();
    let assignee = req.query.get("assignee");
    let creator = req.query.get("creator");
    with_repo(hub, repo, |_, r| {
        let listed: Vec<Value> = r
            .items
            .iter()
            .rev()
            .filter(|i| wanted_state == "all" || (wanted_state == "open") == i.open)
            .filter(|i| labels.iter().all(|l| i.labels.iter().any(|have| have == l)))
            .filter(|i| assignee.is_none_or(|a| i.assignees.contains(a)))
            .filter(|i| creator.is_none_or(|c| i.user.eq_ignore_ascii_case(c)))
            .map(|i| model::issue_json(r, i))
            .collect();
        (StatusCode::OK, Value::Array(req.page(listed)))
    })
}

/// Open an issue as the caller. Like GitHub, take one from anybody who can read
/// the repository, refuse one without a title, and answer 410 when the
/// repository has its issues turned off.
fn create_issue(hub: &Hub, req: &Req, repo: &str) -> Answer {
    let title = req.field("title");
    if title.is_empty() {
        return invalid("Validation Failed: title is missing");
    }
    let mut state = hub.lock();
    let Some(repo) = state.repo_mut(repo) else {
        return not_found();
    };
    if !repo.has_issues {
        return fail(StatusCode::GONE, "Issues are disabled for this repo");
    }
    let item = Item {
        number: repo.next_number(),
        title,
        body: req.field("body"),
        user: req.login.clone(),
        open: true,
        ..Item::default()
    };
    let value = model::issue_json(repo, &item);
    repo.items.push(item);
    (StatusCode::CREATED, value)
}

/// Close an issue: its author may, and who has triage rights.
fn close_issue(hub: &Hub, req: &Req, repo: &str, number: u64) -> Answer {
    let mut state = hub.lock();
    let may = may_triage(&state, req, repo);
    let Some(item) = state.repo_mut(repo).and_then(|r| r.item_mut(number)) else {
        return not_found();
    };
    if !may && !item.user.eq_ignore_ascii_case(&req.login) {
        return fail(
            StatusCode::FORBIDDEN,
            "Must have admin rights to Repository.",
        );
    }
    if req.field("state") != "closed" || item.pr.is_some() {
        return invalid("simhub only closes issues");
    }
    item.open = false;
    item.touch();
    (
        StatusCode::OK,
        json!({ "number": number, "state": "closed" }),
    )
}

fn list_comments(hub: &Hub, req: &Req, repo: &str, number: u64) -> Answer {
    with_item(hub, repo, number, |_, i| {
        let listed = i.comments.iter().map(|c| model::comment_json(c, "IC"));
        (StatusCode::OK, Value::Array(req.page(listed.collect())))
    })
}

fn add_comment(hub: &Hub, req: &Req, repo: &str, number: u64) -> Answer {
    let mut state = hub.lock();
    let id = state.next_id();
    let Some(item) = state.repo_mut(repo).and_then(|r| r.item_mut(number)) else {
        return not_found();
    };
    let comment = Comment {
        id,
        user: req.login.clone(),
        body: req.field("body"),
        created_at: model::now(),
        ..Comment::default()
    };
    let value = model::comment_json(&comment, "IC");
    item.comments.push(comment);
    item.touch();
    (StatusCode::CREATED, value)
}

/// Close or reopen a pull request, or change its title, as its author or a
/// login with write access. `None` once done; otherwise how GitHub refuses.
/// Like GitHub, a merged pull request cannot change state.
fn change_state(hub: &Hub, req: &Req, (repo, number): (&str, u64)) -> Option<Answer> {
    let mut state = hub.lock();
    let Some(r) = state.repo_mut(repo) else {
        return Some(not_found());
    };
    let pusher = r.can_push(&req.login);
    let Some(item) = r.item_mut(number).filter(|i| i.pr.is_some()) else {
        return Some(not_found());
    };
    if !pusher && !item.user.eq_ignore_ascii_case(&req.login) {
        return Some(fail(
            StatusCode::FORBIDDEN,
            "Resource not accessible by integration",
        ));
    }
    let wanted = req.given("state");
    if wanted.is_some() && item.pr.as_ref().is_some_and(|p| p.merged) {
        return Some(invalid(
            "Validation Failed: state cannot be changed. The pull request has been merged.",
        ));
    }
    match wanted.as_deref() {
        Some("closed") => item.open = false,
        Some("open") => item.open = true,
        _ => {}
    }
    if let Some(title) = req.given("title") {
        item.title = title;
    }
    item.touch();
    None
}

/// The routes a fork is synced through: `merge-upstream`, and `compare`
/// with the repository it was forked from.
async fn forks(hub: &Hub, req: &Req, repo: &str, rest: &[&str]) -> Result<Option<Answer>> {
    Ok(Some(match rest {
        ["merge-upstream"] if req.method == Method::POST => merge_upstream(hub, req, repo).await?,
        ["compare", basehead] if req.method == Method::GET => {
            return compare(hub, repo, basehead).await;
        }
        _ => return Ok(None),
    }))
}

/// `GET /repos/{r}/compare/{base}...{head}`: how far `head` of `repo` is
/// ahead of and behind `base`. The base may name the owner of `repo` or of
/// its parent (`owner:branch`), and the head only a branch of `repo`; any
/// other form is a route simhub does not know.
async fn compare(hub: &Hub, repo: &str, basehead: &str) -> Result<Option<Answer>> {
    let Some((base, head)) = basehead.split_once("...") else {
        return Ok(None);
    };
    let (owner, base) = base.split_once(':').unwrap_or(("", base));
    let other = match hub.lock().repo(repo) {
        None => return Ok(Some(not_found())),
        Some(r) => compared_repo(r, owner),
    };
    let Some(other) = other else {
        return Ok(None);
    };
    let (ours, theirs) = (hub.path(repo), hub.path(&other));
    let missing = git::head_sha(&ours, head).await?.is_empty();
    if missing || git::head_sha(&theirs, base).await?.is_empty() {
        return Ok(Some(not_found()));
    }
    let (ahead, behind) = git::compare(&ours, (&theirs, base), head).await?;
    Ok(Some((StatusCode::OK, compared(ahead, behind))))
}

/// The repository a compare base names by its `owner`: `repo` itself or
/// its parent, `None` for any other.
fn compared_repo(repo: &Repo, owner: &str) -> Option<String> {
    let owns = |name: &str| {
        name.split('/')
            .next()
            .is_some_and(|o| o.eq_ignore_ascii_case(owner))
    };
    if owner.is_empty() || owns(&repo.full_name) {
        return Some(repo.full_name.clone());
    }
    repo.parent.clone().filter(|p| owns(p))
}

/// GitHub's answer to a compare `ahead` and `behind` its base.
fn compared(ahead: u64, behind: u64) -> Value {
    let status = match (ahead, behind) {
        (0, 0) => "identical",
        (_, 0) => "ahead",
        (0, _) => "behind",
        _ => "diverged",
    };
    json!({ "status": status, "ahead_by": ahead, "behind_by": behind, "total_commits": ahead })
}

/// Bring a branch of a fork up to its upstream, as GitHub's `merge-upstream`
/// does: a fast-forward when it can, a merge commit (`merge_type: merge`)
/// when the fork's branch has its own commits and merges cleanly, and 409
/// when the merge conflicts.
async fn merge_upstream(hub: &Hub, req: &Req, fork: &str) -> Result<Answer> {
    let branch = req.field("branch");
    let parent = {
        let state = hub.lock();
        let Some(r) = state.repo(fork) else {
            return Ok(not_found());
        };
        if !r.can_push(&req.login) {
            return Ok(fail(
                StatusCode::FORBIDDEN,
                "Resource not accessible by integration",
            ));
        }
        let Some(parent) = r.parent.clone() else {
            return Ok(invalid("This repository is not a fork"));
        };
        parent
    };
    if branch.is_empty() {
        return Ok(invalid("Validation Failed: branch"));
    }
    let synced = git::sync_branch(&hub.path(fork), &hub.path(&parent), &branch).await?;
    Ok(merged_upstream(&parent, &branch, &synced))
}

/// The answer of `merge-upstream` for what the sync did.
fn merged_upstream(parent: &str, branch: &str, synced: &git::Sync) -> Answer {
    let owner = parent.split('/').next().unwrap_or_default();
    let base = format!("{owner}:{branch}");
    let (kind, message) = match synced {
        git::Sync::UpToDate => ("none", "This branch is not behind the upstream".to_owned()),
        git::Sync::FastForwarded => (
            "fast-forward",
            format!("Successfully fetched and fast-forwarded from upstream {base}."),
        ),
        git::Sync::Merged => (
            "merge",
            format!("Successfully fetched and merged from upstream {base}."),
        ),
        git::Sync::Conflict => return fail(StatusCode::CONFLICT, "There are merge conflicts"),
    };
    let value = json!({ "message": message, "merge_type": kind, "base_branch": base });
    (StatusCode::OK, value)
}

fn may_triage(state: &State, req: &Req, repo: &str) -> bool {
    state.repo(repo).is_some_and(|r| r.can_push(&req.login))
}

fn add_labels(hub: &Hub, req: &Req, repo: &str, number: u64) -> Answer {
    let mut state = hub.lock();
    if !may_triage(&state, req, repo) {
        return fail(
            StatusCode::FORBIDDEN,
            "Must have admin rights to Repository.",
        );
    }
    let given = req.body["labels"].as_array().cloned().unwrap_or_default();
    let Some(item) = state.repo_mut(repo).and_then(|r| r.item_mut(number)) else {
        return not_found();
    };
    for label in given.iter().filter_map(Value::as_str) {
        if !item.labels.iter().any(|l| l == label) {
            item.labels.push(label.to_owned());
        }
    }
    item.touch();
    (
        StatusCode::OK,
        model::issue_json(&Repo::default(), item)["labels"].clone(),
    )
}

fn remove_label(hub: &Hub, req: &Req, repo: &str, number: u64, label: &str) -> Answer {
    let mut state = hub.lock();
    if !may_triage(&state, req, repo) {
        return fail(
            StatusCode::FORBIDDEN,
            "Must have admin rights to Repository.",
        );
    }
    let Some(item) = state.repo_mut(repo).and_then(|r| r.item_mut(number)) else {
        return not_found();
    };
    if !item.labels.iter().any(|l| l == label) {
        return fail(StatusCode::NOT_FOUND, "Label does not exist");
    }
    item.labels.retain(|l| l != label);
    item.touch();
    (StatusCode::OK, json!([]))
}

/// Fork `upstream` into the caller's account, or the organization asked for.
async fn fork(hub: &Hub, req: &Req, upstream: &str) -> Result<Answer> {
    let owner = Some(req.field("organization"))
        .filter(|o| !o.is_empty())
        .unwrap_or_else(|| req.login.clone());
    let name = Some(req.field("name"))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| upstream.split('/').nth(1).unwrap_or_default().to_owned());
    // GitHub answers with the fork the account already has, whatever its name.
    let existing = existing_fork(&hub.lock(), upstream, &owner);
    let full_name = match existing {
        Some(name) => name,
        None => clone_fork(hub, upstream, &format!("{owner}/{name}")).await?,
    };
    let state = hub.lock();
    let repo = state.repo(&full_name).context("the fork vanished")?;
    Ok((
        StatusCode::ACCEPTED,
        model::repo_json(&state, repo, &req.login),
    ))
}

fn existing_fork(state: &State, upstream: &str, owner: &str) -> Option<String> {
    let is_fork = |r: &&Repo| {
        r.owner().eq_ignore_ascii_case(owner)
            && r.parent
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(upstream))
    };
    state
        .repos
        .values()
        .find(is_fork)
        .map(|r| r.full_name.clone())
}

pub(crate) async fn clone_fork(hub: &Hub, upstream: &str, full_name: &str) -> Result<String> {
    let dest = hub.path(full_name);
    std::fs::create_dir_all(dest.parent().context("fork path has no parent")?)?;
    let source = hub.path(upstream).to_string_lossy().into_owned();
    let dest = dest.to_string_lossy().into_owned();
    git::git(&hub.remotes, &["clone", "-q", "--bare", &source, &dest]).await?;
    let entry = Repo {
        full_name: full_name.to_owned(),
        parent: Some(upstream.to_owned()),
        // GitHub makes a fork without issues; its owner turns them on.
        has_issues: false,
        ..Repo::default()
    };
    hub.lock().repos.insert(full_name.to_lowercase(), entry);
    Ok(full_name.to_owned())
}

/// The answer to `GET /repos/{repo}/pulls/{number}`.
async fn shown_pull(hub: &Hub, repo: &str, number: u64) -> Result<Answer> {
    Box::pin(dismiss_stale(hub, repo, number)).await?;
    Ok(match pull(hub, repo, number).await? {
        Some(value) => (StatusCode::OK, value),
        None => not_found(),
    })
}

/// Dismiss the approvals of older commits where branch protection says so. GitHub
/// does it at the push; the daemon reads the pull request before its reviews.
async fn dismiss_stale(hub: &Hub, repo: &str, number: u64) -> Result<()> {
    let head = {
        let state = hub.lock();
        let repo = state.repo(repo).filter(|r| r.dismisses_stale);
        repo.and_then(|r| r.item(number)?.pr.clone())
    };
    let Some(pr) = head else {
        return Ok(());
    };
    let sha = git::head_sha(&hub.path(&pr.head_repo), &pr.head_ref).await?;
    if let Some(repo) = hub.lock().repo_mut(repo) {
        repo.dismiss_stale(number, &sha);
    }
    Ok(())
}

/// A pull request as the pulls API shows it, with its head and
/// mergeability read from Git.
pub async fn pull(hub: &Hub, repo: &str, number: u64) -> Result<Option<Value>> {
    let found = {
        let state = hub.lock();
        state
            .repo(repo)
            .and_then(|r| Some((r.clone(), r.item(number)?.clone())))
    };
    let Some((repo, item)) = found else {
        return Ok(None);
    };
    let Some(pr) = item.pr.clone() else {
        return Ok(None);
    };
    let head = hub.path(&pr.head_repo);
    let mut sha = String::new();
    if !pr.merged {
        sha = git::head_sha(&head, &pr.head_ref).await?;
    }
    if sha.is_empty() {
        // Merged, or the branch is gone: GitHub still names the head the pull
        // request had, which `refs/pull/<number>/head` keeps, even after the
        // branch moves on.
        sha = git::pull_head(&hub.path(&repo.full_name), number).await?;
    }
    let mut item = item;
    let mut mergeable = None;
    if item.open && !sha.is_empty() {
        mergeable = Box::pin(merges_or_close(hub, &repo.full_name, &pr, &mut item)).await?;
    }
    Ok(Some(model::pr_json(&repo, &item, &sha, mergeable)))
}

/// Whether the head of `pr`, open as `item`, merges without a conflict. Like
/// GitHub, close it instead when its head has no commit ahead of its base
/// (None then).
async fn merges_or_close(hub: &Hub, repo: &str, pr: &Pr, item: &mut Item) -> Result<Option<bool>> {
    let merges = merges(hub, repo, pr, item.number).await?;
    if merges.is_none() {
        close_empty(hub, repo, item);
    }
    Ok(merges)
}

/// Whether the head of `pr`, fetched into `repo`, merges without a conflict.
/// None when it has no commit ahead of its base.
async fn merges(hub: &Hub, repo: &str, pr: &Pr, number: u64) -> Result<Option<bool>> {
    let base = hub.path(repo);
    let head = hub.path(&pr.head_repo);
    let _refs = hub.refs.lock().await;
    let fetched = git::fetch_head(&base, &head, &pr.head_ref, number).await?;
    if git::ahead(&base, &pr.base, &fetched).await? == 0 {
        return Ok(None);
    }
    let base_ref = format!("refs/heads/{}", pr.base);
    Ok(Some(
        git::merge_tree(&base, &base_ref, &fetched).await?.is_some(),
    ))
}

/// A file by its path or by its `sha`.
fn file(hub: &Hub, repo: &str, rest: &[&str]) -> Answer {
    match rest {
        ["git", "blobs", sha] => blob(hub, sha),
        [_, path @ ..] => contents(hub, repo, &path.join("/")),
        [] => not_found(),
    }
}

/// A file on the default branch, as `GET /repos/{repo}/contents/{path}`. Like
/// GitHub, leaves the content of one over 1 MB out: [`blob`] has it.
fn contents(hub: &Hub, repo: &str, path: &str) -> Answer {
    let state = hub.lock();
    let key = (repo.to_lowercase(), path.to_owned());
    let Some(file) = state.files.get(&key) else {
        return not_found();
    };
    let (encoding, content) = if file.len() > 1024 * 1024 {
        ("none", String::new())
    } else {
        ("base64", in_lines(file))
    };
    let sha = format!("{}-{path}", key.0).replace('/', "-");
    let found = json!({ "type": "file", "size": file.len(), "sha": sha,
                        "encoding": encoding, "content": content });
    (StatusCode::OK, found)
}

/// A file by the `sha` that [`contents`] gave it.
fn blob(hub: &Hub, sha: &str) -> Answer {
    let state = hub.lock();
    let mut files = state.files.iter();
    let named = |(repo, path): &(String, String)| format!("{repo}-{path}").replace('/', "-");
    files
        .find(|(key, _)| named(key) == sha)
        .map_or_else(not_found, |(_, file)| {
            let blob =
                json!({ "size": file.len(), "encoding": "base64", "content": in_lines(file) });
            (StatusCode::OK, blob)
        })
}

/// Base64 in lines of 60 characters, as GitHub gives it.
fn in_lines(file: &[u8]) -> String {
    let mut out = String::new();
    for part in file.chunks(45) {
        out.push_str(&STANDARD.encode(part));
        out.push('\n');
    }
    out
}

/// Delete a branch, as `DELETE /repos/{repo}/git/refs/heads/{branch}`:
/// like GitHub, only for someone who may push, and 422 "Reference does not
/// exist" when there is no such branch.
pub(super) async fn delete_branch(
    hub: &Hub,
    req: &Req,
    repo: &str,
    branch: &str,
) -> Result<Answer> {
    let allowed = hub
        .lock()
        .repo(repo)
        .is_some_and(|r| r.can_push(&req.login));
    if !allowed {
        return Ok(fail(
            StatusCode::FORBIDDEN,
            "Resource not accessible by integration",
        ));
    }
    let path = hub.path(repo);
    let refs = hub.refs.lock().await;
    if git::head_sha(&path, branch).await?.is_empty() {
        return Ok(invalid("Reference does not exist"));
    }
    let name = format!("refs/heads/{branch}");
    git::git(&path, &["update-ref", "-d", &name]).await?;
    drop(refs);
    // Like GitHub, the open pull requests based on a deleted branch close.
    let mut state = hub.lock();
    if let Some(r) = state.repo_mut(repo) {
        let based = r.items.iter_mut().filter(|i| i.open);
        for item in based.filter(|i| i.pr.as_ref().is_some_and(|p| p.base == branch)) {
            item.open = false;
            item.touch();
        }
    }
    drop(state);
    Ok((StatusCode::NO_CONTENT, Value::Null))
}

/// Edit a pull request, as `PATCH /repos/{repo}/pulls/{n}`: change the base
/// or the description of an open one (`base`, `body`), and close or reopen it
/// or change its title (`state`, `title`, see [`change_state`]). Like GitHub,
/// only for its author or someone who may push, and 422 for a base branch
/// that does not exist.
async fn edit_pull(hub: &Hub, req: &Req, repo: &str, number: u64) -> Result<Answer> {
    let base = req.given("base");
    let body = req.given("body");
    if let Some(base) = &base
        && git::head_sha(&hub.path(repo), base).await?.is_empty()
    {
        return Ok(invalid("Validation Failed: base"));
    }
    // A reopened pull request takes its new description once open again; a
    // closed one takes it before it closes.
    let changes = req.given("state").is_some() || req.given("title").is_some();
    let reopens = req.given("state").as_deref() == Some("open");
    let describes = base.is_some() || body.is_some() || !changes;
    let edit = (repo, number);
    if reopens && let Some(refused) = change_state(hub, req, edit) {
        return Ok(refused);
    }
    if describes && let Some(refused) = apply_edit(hub, req, edit, (base, body)) {
        return Ok(refused);
    }
    if changes
        && !reopens
        && let Some(refused) = change_state(hub, req, edit)
    {
        return Ok(refused);
    }
    Ok(match pull(hub, repo, number).await? {
        Some(value) => (StatusCode::OK, value),
        None => not_found(),
    })
}

/// Close `item`, a pull request with no commit ahead of its base, in the
/// hub and in the copy being answered.
fn close_empty(hub: &Hub, repo: &str, item: &mut Item) {
    let mut state = hub.lock();
    if let Some(stored) = state.repo_mut(repo).and_then(|r| r.item_mut(item.number)) {
        stored.open = false;
        stored.touch();
        item.clone_from(stored);
    }
}

/// Give the open pull request `number` of `repo` its new base and
/// description, each when given. `None` once done; otherwise how GitHub
/// refuses.
fn apply_edit(
    hub: &Hub,
    req: &Req,
    (repo, number): (&str, u64),
    (base, body): (Option<String>, Option<String>),
) -> Option<Answer> {
    let mut state = hub.lock();
    let Some(r) = state.repo_mut(repo) else {
        return Some(not_found());
    };
    let pusher = r.can_push(&req.login);
    let Some(item) = r.item_mut(number).filter(|i| i.open) else {
        return Some(not_found());
    };
    if !pusher && !item.user.eq_ignore_ascii_case(&req.login) {
        return Some(fail(
            StatusCode::FORBIDDEN,
            "Resource not accessible by integration",
        ));
    }
    let Some(pr) = item.pr.as_mut() else {
        return Some(not_found());
    };
    if let Some(base) = base {
        pr.base = base;
    }
    if let Some(body) = body {
        item.body = body;
    }
    item.touch();
    None
}

/// `head` is `owner:branch`, or a bare branch of the repository itself.
fn split_head(repo: &str, head: &str) -> (String, String) {
    match head.split_once(':') {
        Some((owner, branch)) => (owner.to_owned(), branch.to_owned()),
        None => (
            repo.split('/').next().unwrap_or_default().to_owned(),
            head.to_owned(),
        ),
    }
}

/// The repository that holds `owner`'s branches for pull requests on `repo`.
fn head_repo(state: &State, repo: &str, owner: &str) -> Option<String> {
    let is_owners = |r: &&Repo| r.owner().eq_ignore_ascii_case(owner);
    let own = state.repo(repo).filter(is_owners);
    let fork = state.repos.values().filter(is_owners).find(|r| {
        r.parent
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case(repo))
    });
    own.or(fork).map(|r| r.full_name.clone())
}

async fn list_pulls(hub: &Hub, req: &Req, repo: &str) -> Result<Answer> {
    let wanted = req.query.get("state").map_or("open", String::as_str);
    let head = req.query.get("head").map(|h| split_head(repo, h));
    let numbers = pull_numbers(&hub.lock(), repo, wanted, head.as_ref());
    let mut listed: Vec<Value> = Vec::new();
    for number in numbers {
        listed.extend(pull(hub, repo, number).await?);
    }
    if req.query.get("sort").is_some_and(|s| s == "updated") {
        // Last changed first: all that is asked for.
        listed.sort_by(|a, b| b["updated_at"].as_str().cmp(&a["updated_at"].as_str()));
    }
    Ok((StatusCode::OK, Value::Array(req.page(listed))))
}

/// The pull requests in `wanted` state (`open`, `closed` or `all`), newest
/// first, only those with the head `(owner, branch)` when one is given.
fn pull_numbers(
    state: &State,
    repo: &str,
    wanted: &str,
    head: Option<&(String, String)>,
) -> Vec<u64> {
    let holder = head.and_then(|(owner, _)| head_repo(state, repo, owner));
    let matches = |p: &Pr| {
        head.is_none_or(|(_, branch)| {
            holder.as_deref() == Some(p.head_repo.as_str()) && &p.head_ref == branch
        })
    };
    let Some(r) = state.repo(repo) else {
        return Vec::new();
    };
    r.items
        .iter()
        .rev()
        .filter(|i| wanted == "all" || (wanted == "open") == i.open)
        .filter(|i| i.pr.as_ref().is_some_and(matches))
        .map(|i| i.number)
        .collect()
}

fn invalid(message: &str) -> Answer {
    fail(StatusCode::UNPROCESSABLE_ENTITY, message)
}

/// Open a pull request: like GitHub, refuse a head branch that does not
/// exist, a base that does not or that the head has no commit ahead of, and
/// a second open pull request for the same head.
async fn open_pull(hub: &Hub, req: &Req, repo: &str) -> Result<Answer> {
    let (owner, branch) = split_head(repo, &req.field("head"));
    let Some(holder) = head_repo(&hub.lock(), repo, &owner) else {
        return Ok(invalid("Validation Failed: head"));
    };
    if git::head_sha(&hub.path(&holder), &branch).await?.is_empty() {
        return Ok(invalid("Validation Failed: head"));
    }
    // Boxed, as `merges` is in `pull`, to keep the request future small.
    let base = req.field("base");
    let refused = Box::pin(refused_base(hub, repo, &holder, &branch, &base));
    if let Some(refused) = refused.await? {
        return Ok(refused);
    }
    let pr = Pr {
        head_repo: holder,
        head_ref: branch,
        base,
        ..Pr::default()
    };
    let number = match record_pull(hub, req, repo, pr)? {
        Ok(number) => number,
        Err(refused) => return Ok(refused),
    };
    let value = pull(hub, repo, number)
        .await?
        .context("the pull request vanished")?;
    Ok((StatusCode::CREATED, value))
}

/// GitHub's refusal of a pull request on `base`: the branch does not exist,
/// or the head, `branch` of `holder`, has no commit ahead of it. None when
/// neither.
async fn refused_base(
    hub: &Hub,
    repo: &str,
    holder: &str,
    branch: &str,
    base: &str,
) -> Result<Option<Answer>> {
    if git::head_sha(&hub.path(repo), base).await?.is_empty() {
        return Ok(Some(invalid("Validation Failed: base")));
    }
    // Fetched where no pull request lives, as GitHub compares the branches,
    // under the lock that keeps fetches into the repository apart.
    let _refs = hub.refs.lock().await;
    let compare = git::fetch_head(&hub.path(repo), &hub.path(holder), branch, 0).await?;
    if git::ahead(&hub.path(repo), base, &compare).await? > 0 {
        return Ok(None);
    }
    Ok(Some(invalid(&format!(
        "Validation Failed: No commits between {base} and {branch}"
    ))))
}

/// Keep a new pull request, unless its head already has an open one.
fn record_pull(hub: &Hub, req: &Req, repo: &str, pr: Pr) -> Result<Result<u64, Answer>> {
    let mut state = hub.lock();
    let r = state.repo_mut(repo).context("no such repository")?;
    let open = r.items.iter().filter(|i| i.open);
    if open
        .filter_map(|i| i.pr.as_ref())
        .any(|p| p.head_repo == pr.head_repo && p.head_ref == pr.head_ref)
    {
        let owner = pr.head_repo.split('/').next().unwrap_or_default();
        let message = format!("A pull request already exists for {owner}:{}.", pr.head_ref);
        return Ok(Err(invalid(&message)));
    }
    let number = r.next_number();
    r.items.push(Item {
        number,
        title: req.field("title"),
        body: req.field("body"),
        user: req.login.clone(),
        open: true,
        pr: Some(pr),
        ..Item::default()
    });
    Ok(Ok(number))
}

fn reviews(
    hub: &Hub,
    req: &Req,
    repo: &str,
    number: u64,
    pick: impl Fn(&Pr) -> (&Vec<Comment>, &'static str),
) -> Answer {
    with_item(hub, repo, number, |_, i| match &i.pr {
        Some(pr) => {
            let (comments, prefix) = pick(pr);
            let listed = comments.iter().map(|c| model::comment_json(c, prefix));
            (StatusCode::OK, Value::Array(req.page(listed.collect())))
        }
        None => not_found(),
    })
}

/// Answer line comment `to`, which must start its thread: GitHub does not
/// support replies to replies.
fn reply(hub: &Hub, req: &Req, repo: &str, number: u64, to: &str) -> Answer {
    let mut state = hub.lock();
    let id = state.next_id();
    let item = state.repo_mut(repo).and_then(|r| r.item_mut(number));
    let Some(pr) = item.and_then(|item| {
        item.touch();
        item.pr.as_mut()
    }) else {
        return not_found();
    };
    let Some(original) = pr
        .line_comments
        .iter()
        .find(|c| c.id.to_string() == to)
        .cloned()
    else {
        return not_found();
    };
    if original.in_reply_to.is_some() {
        return invalid("Validation Failed: replies to replies are not supported");
    }
    let comment = answer_to(original, req, id);
    let value = model::comment_json(&comment, "PRRC");
    pr.line_comments.push(comment);
    (StatusCode::CREATED, value)
}

/// The answer the request gives to `original`, on the same line.
fn answer_to(original: Comment, req: &Req, id: u64) -> Comment {
    Comment {
        id,
        user: req.login.clone(),
        body: req.field("body"),
        in_reply_to: Some(original.id),
        review: None,
        created_at: model::now(),
        ..original
    }
}

/// Routes under `/repos/{owner}/{name}/actions/runs/{id}`.
fn actions_run(hub: &Hub, req: &Req, repo: &str, id: &str, call: &[&str]) -> Option<Answer> {
    match call {
        [] if req.method == Method::GET => Some(run_status(hub, repo, id)),
        ["jobs"] if req.method == Method::GET => Some(run_jobs(hub, repo, id)),
        ["rerun-failed-jobs"] if req.method == Method::POST => {
            Some(rerun_failed_jobs(hub, req, repo, id))
        }
        _ => None,
    }
}

fn run_status(hub: &Hub, repo: &str, id: &str) -> Answer {
    with_repo(hub, repo, |_, r| {
        let run = id.parse().ok().and_then(|id: u64| r.runs.get(&id));
        run.map_or_else(not_found, |run| {
            let status = if run.completed {
                "completed"
            } else {
                "in_progress"
            };
            let run = json!({ "id": id, "head_sha": run.sha, "status": status,
                              "run_attempt": run.attempt });
            (StatusCode::OK, run)
        })
    })
}

/// The builds of a branch, newest first, as the query filters them.
fn list_runs(hub: &Hub, req: &Req, repo: &str) -> Answer {
    let wanted = |key: &str, value: &str| req.query.get(key).is_none_or(|v| v == value);
    with_repo(hub, repo, |_, r| {
        let listed = r.runs.iter().rev().filter_map(|(id, run)| {
            let build = run.build.as_ref()?;
            if !wanted("branch", &build.branch) || !wanted("event", &build.event) {
                return None;
            }
            // The same id for the same workflow.
            let workflow: u64 = build.workflow.bytes().map(u64::from).sum();
            let (status, conclusion) = if run.completed {
                ("completed", json!(build.conclusion))
            } else {
                ("in_progress", Value::Null)
            };
            Some(json!({
                "id": id, "workflow_id": workflow, "name": build.workflow,
                "head_branch": build.branch, "head_sha": run.sha, "event": build.event,
                "status": status, "conclusion": conclusion, "run_attempt": run.attempt,
                "created_at": build.created_at,
                "html_url": format!("{}/{}/actions/runs/{id}", model::BASE, r.full_name),
            }))
        });
        let listed = req.page(listed.collect());
        (
            StatusCode::OK,
            json!({ "total_count": listed.len(), "workflow_runs": listed }),
        )
    })
}

/// The jobs of a build: one, with the id of its run.
fn run_jobs(hub: &Hub, repo: &str, id: &str) -> Answer {
    with_repo(hub, repo, |_, r| {
        let run = id.parse().ok().and_then(|id: u64| r.runs.get(&id));
        run.and_then(|run| run.build.as_ref())
            .map_or_else(not_found, |build| {
                let url = format!("{}/{}/actions/runs/{id}/job/{id}", model::BASE, r.full_name);
                let job = json!({ "id": id.parse::<u64>().unwrap_or_default(), "name": build.workflow,
                                  "conclusion": build.conclusion, "html_url": url });
                (StatusCode::OK, json!({ "total_count": 1, "jobs": [job] }))
            })
    })
}

/// The log of a job, which [`respond`] sends as plain text.
fn job_log(hub: &Hub, repo: &str, id: &str) -> Answer {
    with_repo(hub, repo, |_, r| {
        let run = id.parse().ok().and_then(|id: u64| r.runs.get(&id));
        run.and_then(|run| run.build.as_ref())
            .map_or_else(not_found, |b| (StatusCode::OK, json!(b.log)))
    })
}

/// Start the failed jobs of a run again. GitHub wants write access and a run
/// that is over; the checks of the failed jobs give way to new ones.
fn rerun_failed_jobs(hub: &Hub, req: &Req, repo: &str, id: &str) -> Answer {
    let mut state = hub.lock();
    let allowed = state.repo(repo).is_some_and(|r| r.can_push(&req.login));
    if !allowed {
        return fail(
            StatusCode::FORBIDDEN,
            "Must have admin rights to Repository.",
        );
    }
    let id = id.parse().unwrap_or_default();
    let Some(r) = state.repo_mut(repo) else {
        return not_found();
    };
    let Some(run) = r.runs.get_mut(&id) else {
        return not_found();
    };
    if !run.completed {
        return fail(StatusCode::FORBIDDEN, "This workflow is already running");
    }
    run.completed = false;
    run.attempt += 1;
    if let Some(checks) = r.checks.get_mut(&run.sha) {
        checks.retain(|c| c.run != Some(id) || c.conclusion == "success");
    }
    (StatusCode::CREATED, json!({}))
}

fn check_runs(hub: &Hub, req: &Req, repo: &str, sha: &str) -> Answer {
    with_repo(hub, repo, |_, r| {
        let runs: Vec<Value> = r.checks.get(sha).into_iter().flatten().map(|c| {
            let url = c.run.map(|run| {
                format!("https://github.localhost/{}/actions/runs/{run}/job/{}", r.full_name, c.id)
            });
            json!({ "id": c.id, "name": c.name, "status": "completed", "conclusion": c.conclusion,
                    "details_url": url,
                    "output": { "title": c.name, "summary": c.summary } })
        }).collect();
        (
            StatusCode::OK,
            json!({ "total_count": runs.len(), "check_runs": req.page(runs) }),
        )
    })
}

/// `q=repo:o/n type:pr is:open N in:body` (or `in:title,body`): open pull
/// requests whose body — and, when `in:title` is asked, whose title — holds the
/// search words. Matching the title too keeps simhub honest about the Jira key
/// search, whose keys live in the title.
fn search(hub: &Hub, req: &Req) -> Answer {
    let q = req.query.get("q").cloned().unwrap_or_default();
    let mut repo = None;
    let mut words = Vec::new();
    let mut in_title = false;
    for token in q.split_whitespace() {
        match token.split_once(':') {
            Some(("repo", name)) => repo = Some(name.to_owned()),
            Some(("in", fields)) => in_title |= fields.contains("title"),
            Some(_) => {}
            None => words.push(token.to_owned()),
        }
    }
    let Some(repo) = repo else {
        return invalid("Validation Failed: q");
    };
    with_repo(hub, &repo, |_, r| {
        let found: Vec<Value> = r
            .items
            .iter()
            .filter(|i| i.open && i.pr.is_some() && item_matches(i, &words, in_title))
            .map(|i| model::issue_json(r, i))
            .collect();
        (
            StatusCode::OK,
            json!({ "total_count": found.len(), "incomplete_results": false, "items": found }),
        )
    })
}

/// Whether every search word is in the item's body, or its title when the
/// query asked for `in:title`.
fn item_matches(item: &Item, words: &[String], in_title: bool) -> bool {
    words
        .iter()
        .all(|w| item.body.contains(w.as_str()) || (in_title && item.title.contains(w.as_str())))
}

/// The GraphQL calls Amaru makes: `addReaction`, the `reviewThreads` query,
/// the query for the later comments of one thread and the
/// `resolveReviewThread` mutation.
fn graphql(hub: &Hub, req: &Req) -> Answer {
    let query = req.field("query");
    if query.contains("addReaction") {
        add_reaction(hub, req, &query)
    } else if query.contains("reviewThreads") {
        review_threads(hub, req)
    } else if query.contains("on PullRequestReviewThread") {
        thread_comments(hub, req)
    } else if query.contains("resolveReviewThread") {
        resolve_review_thread(hub, req)
    } else {
        hub.lock().unknown.push(format!("POST /graphql {query}"));
        (
            StatusCode::OK,
            json!({ "errors": [{ "message": "simhub does not know this query" }] }),
        )
    }
}

fn add_reaction(hub: &Hub, req: &Req, query: &str) -> Answer {
    let subject = req.body["variables"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if subject.is_empty() {
        hub.lock().unknown.push(format!("POST /graphql {query}"));
        return (
            StatusCode::OK,
            json!({ "errors": [{ "message": "addReaction without an id" }] }),
        );
    }
    let content = query
        .split("content:")
        .nth(1)
        .and_then(|c| c.split_whitespace().next())
        .unwrap_or_default()
        .trim_end_matches('}')
        .to_owned();
    hub.lock().reactions.push((subject, content.clone()));
    (
        StatusCode::OK,
        json!({ "data": { "addReaction": { "reaction": { "content": content } } } }),
    )
}

/// A list as GraphQL gives it: 100 nodes, the most GitHub gives and what Amaru
/// asks for, from the cursor `after`, and where the next page starts.
fn connection(all: Vec<Value>, after: &Value) -> Value {
    let start = after
        .as_str()
        .and_then(|cursor| cursor.strip_prefix("cursor-")?.parse().ok())
        .unwrap_or(0);
    let total = all.len();
    let nodes: Vec<Value> = all.into_iter().skip(start).take(100).collect();
    let end = start + nodes.len();
    json!({
        "pageInfo": { "hasNextPage": end < total, "endCursor": format!("cursor-{end}") },
        "nodes": nodes,
    })
}

/// Answer a `reviewThreads` query: a page of the pull request's line comments
/// grouped into threads, each with its `PRRT_` node id and whether it is
/// resolved, as GitHub reports it; the daemon reads resolved threads too. The
/// owner, name and number come through GraphQL variables, as the daemon sends
/// them.
fn review_threads(hub: &Hub, req: &Req) -> Answer {
    let vars = &req.body["variables"];
    let repo = format!(
        "{}/{}",
        vars["owner"].as_str().unwrap_or_default(),
        vars["name"].as_str().unwrap_or_default()
    );
    let number = vars["number"]
        .as_u64()
        .or_else(|| vars["number"].as_str().and_then(|n| n.parse().ok()));
    let state = hub.lock();
    let pr = number
        .and_then(|n| state.repo(&repo).and_then(|r| r.item(n)))
        .and_then(|i| i.pr.clone());
    let pull = pr.map(|pr| {
        let threads = thread_nodes(&pr, &state.resolved_threads);
        json!({ "reviewThreads": connection(threads, &vars["after"]) })
    });
    (
        StatusCode::OK,
        json!({ "data": { "repository": { "pullRequest": pull } } }),
    )
}

/// Answer the query for a page of the comments of the thread `PRRT_<id>`.
fn thread_comments(hub: &Hub, req: &Req) -> Answer {
    let vars = &req.body["variables"];
    let wanted = vars["thread"].as_str().unwrap_or_default();
    let state = hub.lock();
    let found = state
        .repos
        .values()
        .flat_map(|repo| &repo.items)
        .filter_map(|item| item.pr.as_ref())
        .find_map(|pr| {
            let root = pr
                .line_comments
                .iter()
                .find(|c| c.in_reply_to.is_none() && format!("PRRT_{}", c.id) == wanted)?;
            Some(comment_nodes(pr, root))
        });
    let answer = match found {
        Some(comments) => {
            json!({ "data": { "node": { "comments": connection(comments, &vars["after"]) } } })
        }
        None => json!({ "data": { "node": null }, "errors": [{ "type": "NOT_FOUND",
            "message": format!("Could not resolve to a node with the global id of '{wanted}'") }] }),
    };
    (StatusCode::OK, answer)
}

/// The pull request's line comments as review threads: a root comment (no
/// `in_reply_to`), the first page of its thread, and whether the thread is
/// resolved.
fn thread_nodes(pr: &Pr, resolved: &[String]) -> Vec<Value> {
    pr.line_comments
        .iter()
        .filter(|c| c.in_reply_to.is_none())
        .map(|root| {
            let thread_id = format!("PRRT_{}", root.id);
            json!({
                "id": thread_id.clone(),
                "isResolved": resolved.contains(&thread_id),
                "comments": connection(comment_nodes(pr, root), &Value::Null),
            })
        })
        .collect()
}

/// The comments of the thread that `root` starts: `root` and its replies.
fn comment_nodes(pr: &Pr, root: &Comment) -> Vec<Value> {
    let replies = pr
        .line_comments
        .iter()
        .filter(|c| c.in_reply_to == Some(root.id));
    std::iter::once(root)
        .chain(replies)
        .map(|c| thread_comment_json(pr, c))
        .collect()
}

/// A line comment as the `reviewThreads` query returns it: `databaseId` is
/// the REST id, `id` the `PRRC_` node id. GraphQL names a bot without the
/// `[bot]` suffix REST uses and reports it as `__typename: "Bot"`, so a user
/// stored as `name[bot]` is split back into that shape; `state` defaults to
/// `SUBMITTED` unless the test marks the comment `PENDING`.
fn thread_comment_json(pr: &Pr, c: &Comment) -> Value {
    let review = pr.reviews.iter().find(|r| Some(r.id) == c.review);
    let review = review.and_then(|r| r.state.as_deref());
    let (login, typename) = match c.user.strip_suffix("[bot]") {
        Some(name) => (name, "Bot"),
        None => (c.user.as_str(), "User"),
    };
    json!({
        "databaseId": c.id,
        "id": format!("PRRC_{}", c.id),
        "body": c.body,
        "path": c.path,
        "line": c.line.filter(|_| !c.outdated),
        "originalLine": c.line,
        "originalStartLine": Value::Null,
        "originalCommit": { "oid": c.commit },
        "url": model::page_of(c),
        "pullRequestReview": { "state": review.unwrap_or("COMMENTED") },
        "state": c.state.as_deref().unwrap_or("SUBMITTED"),
        "author": { "__typename": typename, "login": login },
    })
}

/// Record a `resolveReviewThread` mutation and answer as GitHub does. The
/// thread id comes through a GraphQL variable, as the daemon sends it.
fn resolve_review_thread(hub: &Hub, req: &Req) -> Answer {
    let thread_id = req.body["variables"]["threadId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if thread_id.is_empty() {
        hub.lock()
            .unknown
            .push(format!("POST /graphql {}", req.field("query")));
        return (
            StatusCode::OK,
            json!({ "errors": [{ "message": "resolveReviewThread without a threadId" }] }),
        );
    }
    // GitHub lets you resolve a thread only if you opened the pull request or
    // can push to its repository. Refuse otherwise, so the daemon's
    // best-effort failure path (babysit, carried-over reviews on a fork) is
    // exercised instead of silently succeeding.
    if !may_resolve(&hub.lock(), &req.login, &thread_id) {
        return (
            StatusCode::OK,
            json!({ "errors": [{ "type": "FORBIDDEN", "message":
                "You must be the pull request author or have write access to resolve this thread." }] }),
        );
    }
    hub.lock().resolved_threads.push(thread_id.clone());
    (
        StatusCode::OK,
        json!({ "data": { "resolveReviewThread": {
            "thread": { "id": thread_id, "isResolved": true },
        } } }),
    )
}

/// Whether `login` may resolve the thread `PRRT_<id>`: the pull request that
/// holds its root line comment was opened by `login`, or `login` can push to
/// the repository the pull request is on.
fn may_resolve(state: &State, login: &str, thread_id: &str) -> bool {
    let Some(root_id) = thread_id
        .strip_prefix("PRRT_")
        .and_then(|n| n.parse::<u64>().ok())
    else {
        return false;
    };
    for repo in state.repos.values() {
        for item in &repo.items {
            let holds = item.pr.as_ref().is_some_and(|pr| {
                pr.line_comments
                    .iter()
                    .any(|c| c.id == root_id && c.in_reply_to.is_none())
            });
            if holds {
                return item.user.eq_ignore_ascii_case(login) || repo.can_push(login);
            }
        }
    }
    false
}

/// Close the issues that the body of a merged pull request closes.
fn close_issues(state: &mut State, repo: &str, body: &str) {
    for (other, closed) in closes(body) {
        let in_repo = other.as_deref().unwrap_or(repo);
        let issue = state
            .repo_mut(in_repo)
            .and_then(|r| r.item_mut(closed))
            .filter(|i| i.pr.is_none());
        if let Some(issue) = issue {
            issue.open = false;
        }
    }
}

/// Merge a pull request into its base and close the issues its body closes.
pub async fn merge(hub: &Hub, repo: &str, number: u64) -> Result<()> {
    let item = hub.lock().repo(repo).and_then(|r| r.item(number).cloned());
    let item = item.context("no such pull request")?;
    let pr = item.pr.clone().context("not a pull request")?;
    anyhow::ensure!(item.open, "pull request #{number} is closed");
    let base = hub.path(repo);
    let head_repo = hub.path(&pr.head_repo);
    let refs = hub.refs.lock().await;
    let head = git::fetch_head(&base, &head_repo, &pr.head_ref, number).await?;
    let message = format!("Merge pull request #{number}");
    let commit = git::merge(&base, &pr.base, &head, &message).await?;
    drop(refs);
    let mut state = hub.lock();
    close_issues(&mut state, repo, &item.body);
    let r = state.repo_mut(repo).context("no such repository")?;
    let merged = r.item_mut(number).context("no such pull request")?;
    merged.open = false;
    merged.touch();
    if let Some(pr) = merged.pr.as_mut() {
        pr.merged = true;
        pr.merge_commit = commit;
        pr.merged_at = model::now();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Simhub;
    use axum::http::HeaderValue;

    #[test]
    fn reads_basic_auth() {
        let with = |value: &'static str| {
            let mut headers = HeaderMap::new();
            headers.insert("authorization", HeaderValue::from_static(value));
            basic(&headers)
        };
        let bot = Some(("bot".to_owned(), "s3cret".to_owned()));
        assert_eq!(with("Basic Ym90OnMzY3JldA=="), bot);
        assert_eq!(with("Bearer x"), None);
    }

    /// Answer a request as `login`, through the same routing the server uses.
    async fn ask(sim: &Simhub, login: &str, method: Method, path: &str, body: Value) -> Answer {
        let uri: Uri = path.parse().unwrap();
        let bytes = Bytes::from(body.to_string());
        let req = read(method, &uri, &bytes, login.to_owned());
        // The route's future is too large to keep on the stack of every test.
        Box::pin(route(
            &sim.hub,
            &req,
            false,
            format!("{} {path}", req.method),
        ))
        .await
    }

    async fn post(sim: &Simhub, login: &str, path: &str, body: Value) -> Answer {
        ask(sim, login, Method::POST, path, body).await
    }

    async fn patch(sim: &Simhub, login: &str, path: &str, body: Value) -> Answer {
        ask(sim, login, Method::PATCH, path, body).await
    }

    async fn get(sim: &Simhub, path: &str) -> Answer {
        ask(sim, "bot", Method::GET, path, Value::Null).await
    }

    /// A simhub with `org/app` and the bot's fork `bot/app`.
    async fn hub() -> (tempfile::TempDir, Simhub) {
        let dir = tempfile::tempdir().unwrap();
        let sim = Simhub::start(dir.path()).await.unwrap();
        let readme = [("README", "hi\n")];
        sim.create_repo("org/app", &readme).await.unwrap();
        sim.fork("org/app", "bot").await.unwrap();
        (dir, sim)
    }

    fn by(user: &str) -> Item {
        Item {
            title: "Title".into(),
            user: user.into(),
            ..Item::default()
        }
    }

    /// A commit for a claim on `main`'s tree, made by `login`.
    async fn claim_commit(sim: &Simhub, login: &str) -> Answer {
        let (status, head) = get(sim, "/repos/bot/app/commits/main").await;
        assert_eq!(status, StatusCode::OK);
        let tree = head["commit"]["tree"]["sha"].as_str().unwrap().to_owned();
        let commit = json!({ "message": "amaru claim github-1\n", "tree": tree });
        post(sim, login, "/repos/bot/app/git/commits", commit).await
    }

    #[tokio::test]
    async fn creates_a_ref_only_when_it_is_not_there() {
        let (_dir, sim) = hub().await;
        assert_eq!(claim_commit(&sim, "ann").await.0, StatusCode::FORBIDDEN);
        let (status, made) = claim_commit(&sim, "bot").await;
        assert_eq!(status, StatusCode::CREATED);
        let sha = made["sha"].as_str().unwrap().to_owned();
        let claim = json!({ "ref": "refs/amaru/claims/github-1", "sha": sha });
        let (status, _) = post(&sim, "bot", "/repos/bot/app/git/refs", claim.clone()).await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, again) = post(&sim, "bot", "/repos/bot/app/git/refs", claim).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(again["message"], "Reference already exists");
        let (_, found) = get(&sim, "/repos/bot/app/git/ref/amaru/claims/github-1").await;
        assert_eq!(found["object"]["sha"].as_str(), Some(sha.as_str()));
        let (_, read) = get(&sim, &format!("/repos/bot/app/git/commits/{sha}")).await;
        assert_eq!(read["message"], "amaru claim github-1\n");
    }

    #[tokio::test]
    async fn lists_and_deletes_refs_that_are_not_branches() {
        let (_dir, sim) = hub().await;
        let (_, made) = claim_commit(&sim, "bot").await;
        let claim = json!({ "ref": "refs/amaru/claims/github-1", "sha": made["sha"] });
        post(&sim, "bot", "/repos/bot/app/git/refs", claim).await;
        let (_, listed) = get(&sim, "/repos/bot/app/git/matching-refs/amaru/claims").await;
        let names: Vec<_> = listed
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["ref"].clone())
            .collect();
        assert_eq!(names, [json!("refs/amaru/claims/github-1")]);
        let gone = "/repos/bot/app/git/refs/amaru/claims/github-1";
        let (status, _) = ask(&sim, "ann", Method::DELETE, gone, Value::Null).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = ask(&sim, "bot", Method::DELETE, gone, Value::Null).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, again) = ask(&sim, "bot", Method::DELETE, gone, Value::Null).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(again["message"], "Reference does not exist");
        let (status, _) = get(&sim, "/repos/bot/app/git/ref/amaru/claims/github-1").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn creates_issues_but_not_on_a_fork_until_they_are_turned_on() {
        let (_dir, sim) = hub().await;
        let body = json!({ "title": "Bug", "body": "It breaks" });
        let (status, value) = post(&sim, "bot", "/repos/org/app/issues", body.clone()).await;
        assert_eq!(status, StatusCode::CREATED);
        let created = (value["number"].as_u64(), value["state"].as_str());
        assert_eq!(created, (Some(1), Some("open")));
        assert_eq!(sim.item("org/app", 1).unwrap().user, "bot");
        let (status, _) = post(&sim, "bot", "/repos/bot/app/issues", body.clone()).await;
        assert_eq!(status, StatusCode::GONE);
        assert_eq!(get(&sim, "/repos/bot/app").await.1["has_issues"], false);
        sim.enable_issues("bot/app").unwrap();
        let (status, _) = post(&sim, "bot", "/repos/bot/app/issues", body).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(get(&sim, "/repos/org/app").await.1["has_issues"], true);
        sim.check_no_unknown().unwrap();
    }

    #[tokio::test]
    async fn closes_a_pull_request_but_not_a_merged_one() {
        let (_dir, sim) = hub().await;
        let (one, two) = (("bot/app", "one"), ("bot/app", "two"));
        let open = sim
            .open_pull("org/app", one, by("bot"), &[("a", "a\n")])
            .await;
        let close = json!({ "state": "closed" });
        let path = format!("/repos/org/app/pulls/{}", open.unwrap());
        let (status, value) = patch(&sim, "bot", &path, close.clone()).await;
        assert_eq!(
            (status, value["state"].as_str()),
            (StatusCode::OK, Some("closed"))
        );
        assert_eq!(value["merged"], false);
        let merged = sim
            .open_pull("org/app", two, by("bot"), &[("b", "b\n")])
            .await;
        let merged = merged.unwrap();
        sim.merge("org/app", merged).await.unwrap();
        let path = format!("/repos/org/app/pulls/{merged}");
        let (status, _) = patch(&sim, "bot", &path, close.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let issue = sim.open_issue("org/app", by("org")).unwrap();
        let path = format!("/repos/org/app/pulls/{issue}");
        let (status, _) = patch(&sim, "org", &path, close).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "an issue is not a pull request"
        );
        sim.check_no_unknown().unwrap();
    }

    async fn sync(sim: &Simhub, login: &str, repo: &str) -> Answer {
        let path = format!("/repos/{repo}/merge-upstream");
        post(sim, login, &path, json!({ "branch": "main" })).await
    }

    async fn fork_main(sim: &Simhub) -> String {
        git::head_sha(&sim.repo_path("bot/app"), "main")
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn merge_upstream_fast_forwards_a_fork() {
        let (_dir, sim) = hub().await;
        let (status, value) = sync(&sim, "bot", "bot/app").await;
        assert_eq!(
            (status, value["merge_type"].as_str()),
            (StatusCode::OK, Some("none"))
        );
        let upstream = sim.push("org/app", "main", &[("new", "new\n")]).await;
        let (status, value) = sync(&sim, "bot", "bot/app").await;
        let kind = value["merge_type"].as_str();
        assert_eq!((status, kind), (StatusCode::OK, Some("fast-forward")));
        assert_eq!(fork_main(&sim).await, upstream.unwrap());
        // Only who can push to the fork may sync it, and only a fork syncs.
        assert_eq!(sync(&sim, "org", "bot/app").await.0, StatusCode::FORBIDDEN);
        let not_a_fork = sync(&sim, "org", "org/app").await.0;
        assert_eq!(not_a_fork, StatusCode::UNPROCESSABLE_ENTITY);
        sim.check_no_unknown().unwrap();
    }

    #[tokio::test]
    async fn merge_upstream_merges_a_diverged_fork_that_merges_cleanly() {
        let (_dir, sim) = hub().await;
        let ours = sim.push("bot/app", "main", &[("mine", "mine\n")]).await;
        // Ahead but not behind: nothing to merge.
        let (status, value) = sync(&sim, "bot", "bot/app").await;
        assert_eq!(
            (status, value["merge_type"].as_str()),
            (StatusCode::OK, Some("none"))
        );
        let theirs = sim.push("org/app", "main", &[("later", "later\n")]).await;
        let (status, value) = sync(&sim, "bot", "bot/app").await;
        assert_eq!(
            (status, value["merge_type"].as_str()),
            (StatusCode::OK, Some("merge"))
        );
        let fork = sim.repo_path("bot/app");
        let parents = git::git(&fork, &["rev-parse", "main^1", "main^2"])
            .await
            .unwrap();
        assert_eq!(parents, format!("{}\n{}", ours.unwrap(), theirs.unwrap()));
    }

    #[tokio::test]
    async fn compares_a_fork_with_its_parent_before_and_after_a_merge() {
        let (_dir, sim) = hub().await;
        let lag = async |sim: &Simhub| {
            let value = get(sim, "/repos/bot/app/compare/org:main...main").await.1;
            (value["ahead_by"].as_u64(), value["behind_by"].as_u64())
        };
        assert_eq!(lag(&sim).await, (Some(0), Some(0)));
        sim.push("bot/app", "main", &[("mine", "mine\n")])
            .await
            .unwrap();
        sim.push("org/app", "main", &[("later", "later\n")])
            .await
            .unwrap();
        assert_eq!(lag(&sim).await, (Some(1), Some(1)));
        // A clean merge-upstream leaves it no longer behind, but ahead.
        assert_eq!(sync(&sim, "bot", "bot/app").await.0, StatusCode::OK);
        assert_eq!(lag(&sim).await, (Some(2), Some(0)));
        let missing = get(&sim, "/repos/bot/app/compare/org:gone...main").await.0;
        assert_eq!(missing, StatusCode::NOT_FOUND);
        sim.check_no_unknown().unwrap();
        // A base outside the fork's network is a form simhub does not know.
        get(&sim, "/repos/bot/app/compare/else:main...main").await;
        assert!(sim.check_no_unknown().is_err());
    }

    #[tokio::test]
    async fn merge_upstream_refuses_a_conflicting_fork_and_keeps_its_commit() {
        let (_dir, sim) = hub().await;
        let ours = sim.push("bot/app", "main", &[("README", "fork\n")]).await;
        sim.push("org/app", "main", &[("README", "upstream\n")])
            .await
            .unwrap();
        let (status, _) = sync(&sim, "bot", "bot/app").await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(fork_main(&sim).await, ours.unwrap());
    }

    #[tokio::test]
    async fn retargets_a_pull_request_to_an_existing_branch() {
        let (_dir, sim) = hub().await;
        sim.push("org/app", "main", &[("x", "x\n")]).await.unwrap();
        let open = sim.open_pull("org/app", ("bot/app", "one"), by("bot"), &[("a", "a\n")]);
        let path = format!("/repos/org/app/pulls/{}", open.await.unwrap());
        let (status, _) = patch(&sim, "org", &path, json!({ "base": "nowhere" })).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        sim.push("org/app", "main", &[("y", "y\n")]).await.unwrap();
        let repo = sim.repo_path("org/app");
        git::git(&repo, &["branch", "release", "main"])
            .await
            .unwrap();
        let (status, value) = patch(&sim, "org", &path, json!({ "base": "release" })).await;
        assert_eq!(
            (status, value["base"]["ref"].as_str()),
            (StatusCode::OK, Some("release"))
        );
        let number = path.rsplit('/').next().unwrap().parse().unwrap();
        assert_eq!(
            sim.item("org/app", number).unwrap().pr.unwrap().base,
            "release"
        );
        sim.check_no_unknown().unwrap();
    }
}
