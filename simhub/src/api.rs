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
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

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
        let from_body = self.body[key].as_str().map(str::to_owned);
        from_body
            .or_else(|| self.query.get(key).cloned())
            .unwrap_or_default()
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
    // Boxed: the routes' futures together are too large for the stack.
    let response = Box::pin(respond_to(&hub, method, &uri, &headers, &body)).await;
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
    let fault = hub.lock().fault(method.as_str(), uri.path());
    if let Some(fault) = fault.as_ref().filter(|f| !f.after) {
        return json_response(faulted(fault));
    }
    let req = read(method, uri, body, login.unwrap_or_default());
    if uri.path().starts_with("/wanaku/") {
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
    let decoded = String::from_utf8(base64(encoded.trim())?).ok()?;
    let (user, password) = decoded.split_once(':')?;
    Some((user.to_owned(), password.to_owned()))
}

/// Decode standard base64, as Basic auth uses; `None` when it is not.
fn base64(text: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let (mut bits, mut count) = (0u32, 0u32);
    for byte in text.trim_end_matches('=').bytes() {
        let value = ALPHABET.iter().position(|&c| c == byte)?;
        bits = (bits << 6) | u32::try_from(value).ok()?;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push(u8::try_from((bits >> count) & 0xff).ok()?);
        }
    }
    Some(out)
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
    let get = req.method == Method::GET;
    let number = rest.get(1).and_then(|n| n.parse::<u64>().ok());
    let answer = match (rest, number) {
        ([], _) if get => with_repo(hub, repo, |s, r| {
            (StatusCode::OK, model::repo_json(s, r, &req.login))
        }),
        (["forks"], _) if req.method == Method::POST => fork(hub, req, repo).await?,
        (["milestones"], _) if get => (StatusCode::OK, json!([])),
        (["commits", sha, "check-runs"], _) if get => check_runs(hub, req, repo, sha),
        (["actions", "runs"], _) if get => list_runs(hub, req, repo),
        (["actions", "jobs", id, "logs"], _) if get => job_log(hub, repo, id),
        (["actions", "runs", id, call @ ..], _) => {
            return Ok(actions_run(hub, req, repo, id, call));
        }
        (["issues", ..], _) => return Ok(issues(hub, req, repo, &rest[1..], number)),
        (["pulls", ..], _) => return pulls(hub, req, repo, &rest[1..], number).await,
        (["git", "ref", "heads", branch @ ..], _) if get && !branch.is_empty() => {
            branch_ref(hub, repo, &branch.join("/")).await?
        }
        (["git", "refs", "heads", branch @ ..], _)
            if req.method == Method::DELETE && !branch.is_empty() =>
        {
            delete_branch(hub, req, repo, &branch.join("/")).await?
        }
        _ => return Ok(None),
    };
    Ok(Some(answer))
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
        ([_], Some(n)) if req.method == Method::PATCH => retarget(hub, req, repo, n).await?,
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
    // Read the ref before another caller moves it again.
    let _refs = hub.repo_lock(repo).await;
    let since = if pr.merged {
        format!("{}^1", pr.merge_commit)
    } else {
        fetch_pull_head(hub, repo, &pr, number).await?;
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
/// the repository, and refuse one without a title.
fn create_issue(hub: &Hub, req: &Req, repo: &str) -> Answer {
    let title = req.field("title");
    if title.is_empty() {
        return invalid("Validation Failed: title is missing");
    }
    let mut state = hub.lock();
    let Some(repo) = state.repo_mut(repo) else {
        return not_found();
    };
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
async fn pull(hub: &Hub, repo: &str, number: u64) -> Result<Option<Value>> {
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
    let mut mergeable = None;
    if item.open && !sha.is_empty() {
        mergeable = Some(mergeable_now(hub, &repo.full_name, &pr, number).await?);
    }
    Ok(Some(model::pr_json(&repo, &item, &sha, mergeable)))
}

/// Whether pull request `number` of `repo` merges into its base without a
/// conflict, with its head fetched first.
async fn mergeable_now(hub: &Hub, repo: &str, pr: &Pr, number: u64) -> Result<bool> {
    let _refs = hub.repo_lock(repo).await;
    let fetched = fetch_pull_head(hub, repo, pr, number).await?;
    let base_ref = format!("refs/heads/{}", pr.base);
    Ok(git::merge_tree(&hub.path(repo), &base_ref, &fetched)
        .await?
        .is_some())
}

/// A branch's reference, as `GET /repos/{repo}/git/ref/heads/{branch}`, or 404
/// when there is no such branch.
async fn branch_ref(hub: &Hub, repo: &str, branch: &str) -> Result<Answer> {
    let sha = git::head_sha(&hub.path(repo), branch).await?;
    if sha.is_empty() {
        return Ok(fail(StatusCode::NOT_FOUND, "Not Found"));
    }
    let name = format!("refs/heads/{branch}");
    let object = json!({ "sha": sha, "type": "commit" });
    Ok((StatusCode::OK, json!({ "ref": name, "object": object })))
}

/// Delete a branch, as `DELETE /repos/{repo}/git/refs/heads/{branch}`:
/// like GitHub, only for someone who may push, and 422 "Reference does not
/// exist" when there is no such branch.
async fn delete_branch(hub: &Hub, req: &Req, repo: &str, branch: &str) -> Result<Answer> {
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
    let _refs = hub.repo_lock(repo).await;
    if git::head_sha(&path, branch).await?.is_empty() {
        return Ok(invalid("Reference does not exist"));
    }
    let name = format!("refs/heads/{branch}");
    git::git(&path, &["update-ref", "-d", &name]).await?;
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

/// Change the base of an open pull request, as `PATCH /repos/{repo}/pulls/{n}`
/// with `base`: like GitHub, only for someone who may push, and 422 for a
/// base branch that does not exist.
async fn retarget(hub: &Hub, req: &Req, repo: &str, number: u64) -> Result<Answer> {
    let base = req.field("base");
    if git::head_sha(&hub.path(repo), &base).await?.is_empty() {
        return Ok(invalid("Validation Failed: base"));
    }
    {
        let mut state = hub.lock();
        let Some(r) = state.repo_mut(repo) else {
            return Ok(not_found());
        };
        if !r.can_push(&req.login) {
            return Ok(fail(
                StatusCode::FORBIDDEN,
                "Resource not accessible by integration",
            ));
        }
        let Some(item) = r.item_mut(number).filter(|i| i.open) else {
            return Ok(not_found());
        };
        let Some(pr) = item.pr.as_mut() else {
            return Ok(not_found());
        };
        pr.base = base;
        item.touch();
    }
    Ok(match pull(hub, repo, number).await? {
        Some(value) => (StatusCode::OK, value),
        None => not_found(),
    })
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
/// exist and a second open pull request for the same head.
async fn open_pull(hub: &Hub, req: &Req, repo: &str) -> Result<Answer> {
    let (owner, branch) = split_head(repo, &req.field("head"));
    let Some(holder) = head_repo(&hub.lock(), repo, &owner) else {
        return Ok(invalid("Validation Failed: head"));
    };
    if git::head_sha(&hub.path(&holder), &branch).await?.is_empty() {
        return Ok(invalid("Validation Failed: head"));
    }
    if git::head_sha(&hub.path(repo), &req.field("base"))
        .await?
        .is_empty()
    {
        return Ok(invalid("Validation Failed: base"));
    }
    let pr = Pr {
        head_repo: holder,
        head_ref: branch,
        base: req.field("base"),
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

/// Copy pull request `number` of `repo` to its `refs/pull/<number>/head`, as
/// [`git::fetch_head`]. The caller holds `repo`'s [`Hub::repo_lock`] until it
/// is done with the ref. Gives back the ref.
pub(crate) async fn fetch_pull_head(hub: &Hub, repo: &str, pr: &Pr, number: u64) -> Result<String> {
    let head = hub.path(&pr.head_repo);
    git::fetch_head(&hub.path(repo), &head, &pr.head_ref, number).await
}

/// Merge a pull request into its base and close the issues its body closes.
pub async fn merge(hub: &Hub, repo: &str, number: u64) -> Result<()> {
    let item = hub.lock().repo(repo).and_then(|r| r.item(number).cloned());
    let item = item.context("no such pull request")?;
    let pr = item.pr.clone().context("not a pull request")?;
    anyhow::ensure!(item.open, "pull request #{number} is closed");
    let base = hub.path(repo);
    let commit = {
        // Also one merge into a base branch at a time.
        let _refs = hub.repo_lock(repo).await;
        let head = fetch_pull_head(hub, repo, &pr, number).await?;
        let message = format!("Merge pull request #{number}");
        git::merge(&base, &pr.base, &head, &message).await?
    };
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
    use axum::http::HeaderValue;

    /// Answer `GET path` as `me`, as the server does; the status and body.
    async fn get(hub: &Hub, path: &str) -> Result<(StatusCode, String)> {
        let uri: Uri = path.parse()?;
        let mut headers = HeaderMap::new();
        headers.insert("authorization", HeaderValue::from_static("token me-token"));
        let response = Box::pin(respond_to(hub, Method::GET, &uri, &headers, &Bytes::new())).await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok((status, String::from_utf8_lossy(&body).into_owned()))
    }

    /// While a person pushes to its branch, the pull request and its commits
    /// are read many times at once and two other pull requests merge, as the
    /// daemon's polls and people do: each moves `refs/pull/<n>/head` or the
    /// base branch, and every one succeeds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn concurrent_reads_and_merges_of_pull_requests_all_succeed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let sim = crate::Simhub::start(dir.path()).await?;
        sim.add_user("me", "me-token");
        sim.create_repo("me/app", &[("README", "hi\n")]).await?;
        let number = open(&sim, "change", "a").await?;
        for round in 1..=10 {
            let mut others = Vec::new();
            for side in ["a", "b"] {
                let name = format!("{side}{round}");
                others.push(open(&sim, &name, &name).await?);
            }
            let pushed = all_at_once(&sim.hub, number, &others, round).await?;
            for side in ["a", "b"] {
                // Neither merge undid the other.
                let file = format!("refs/heads/main:{side}{round}");
                git::git(&sim.repo_path("me/app"), &["cat-file", "-e", &file]).await?;
            }
            // The last read may have come before the last push.
            get(&sim.hub, &format!("/repos/me/app/pulls/{number}")).await?;
            let pulled = git::pull_head(&sim.repo_path("me/app"), number).await?;
            assert_eq!(pulled, pushed, "round {round}");
        }
        Ok(())
    }

    /// Open a pull request on `me/app` from its new branch `branch`, which
    /// adds `file`.
    async fn open(sim: &crate::Simhub, branch: &str, file: &str) -> Result<u64> {
        let pull = Item {
            user: "me".into(),
            title: format!("Change {branch}"),
            ..Item::default()
        };
        sim.open_pull("me/app", ("me/app", branch), pull, &[(file, "x\n")])
            .await
    }

    /// Push to the branch of pull request `number`, then once more while 16
    /// callers each read it or its commits three times and `others` merge.
    /// Fails unless every call succeeds; gives back the last commit pushed.
    async fn all_at_once(
        hub: &Arc<Hub>,
        number: u64,
        others: &[u64],
        round: u32,
    ) -> Result<String> {
        // All the first reads find a new head to fetch.
        push(hub, &format!("{round}\n")).await?;
        let mut calls = tokio::task::JoinSet::new();
        for i in 0..16 {
            let hub = Arc::clone(hub);
            let path = match i % 2 {
                0 => format!("/repos/me/app/pulls/{number}"),
                _ => format!("/repos/me/app/pulls/{number}/commits"),
            };
            calls.spawn(async move { read_three_times(&hub, &path).await });
        }
        for &other in others {
            let merging = Arc::clone(hub);
            calls.spawn(async move { merge(&merging, "me/app", other).await });
        }
        let pushed = push(hub, &format!("{round}.1\n")).await?;
        while let Some(call) = calls.join_next().await {
            call??;
        }
        Ok(pushed)
    }

    async fn read_three_times(hub: &Hub, path: &str) -> Result<()> {
        for _ in 0..3 {
            let (status, body) = Box::pin(get(hub, path)).await?;
            anyhow::ensure!(status == StatusCode::OK, "GET {path}: {status} {body}");
        }
        Ok(())
    }

    /// Push a commit that writes `text` to `a` on `change` of `me/app`, as a
    /// person does; gives back the commit.
    async fn push(hub: &Hub, text: &str) -> Result<String> {
        let (work, bare) = (hub.remotes.join(".push-test"), hub.path("me/app"));
        git::push_files(&work, &bare, "change", &[("a", text)], "A change").await
    }

    #[test]
    fn reads_basic_auth() {
        assert_eq!(base64("Ym90OnMzY3JldA=="), Some(b"bot:s3cret".to_vec()));
        assert_eq!(base64("YQ"), Some(b"a".to_vec()));
        assert!(base64("not base64!").is_none());
        let with = |value: &'static str| {
            let mut headers = HeaderMap::new();
            headers.insert("authorization", HeaderValue::from_static(value));
            basic(&headers)
        };
        let bot = Some(("bot".to_owned(), "s3cret".to_owned()));
        assert_eq!(with("Basic Ym90OnMzY3JldA=="), bot);
        assert_eq!(with("Bearer x"), None);
    }
}
