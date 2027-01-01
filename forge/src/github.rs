//! GitHub through its API, as the bot. [`GitHubApi`] carries the calls.

use super::{
    Build, BuildResult, CiRun, CiStatus, FailedJob, Feedback, FeedbackKind, Forge, ForkError,
    Identity, Issue, IssueComment, LineNote, Merged, NewPullRequest, NewReview, NotAnIssue,
    OldLines, OpenedIssue, Pull, PullCommit, PullRequest, Reaction, Received, RefKind, Repository,
    ResolvedRef, ReviewState, Rights, Selector, Submitted, Target, TicketSource, Verdict,
    body_closes, body_dependencies, pr_addresses,
};
use crate::IssueRef;
use amaru_support::lock;
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod api;
use api::is_missing_ref;
pub use api::{Answer, GhCli, GitHubApi, Method, Refused, Request, is_no_answer, is_not_found};

/// How many conditional-GET responses the ETag cache keeps, and the total size
/// of the bodies it holds, before it evicts the least recently used one. A
/// long-running daemon must stay flat in both: per-commit check-run URLs would
/// grow the entry count without bound, and a handful of large bodies (a check
/// run's output summary runs to tens of KB, an intake page carries 100 issue
/// bodies) would grow memory even under the entry cap. Whichever limit a store
/// crosses first triggers eviction.
const CACHE_CAP: usize = 1000;
const CACHE_BYTES: usize = 8 * 1024 * 1024;

/// The most items GitHub gives in one page of a list.
const PAGE: usize = 100;

/// How long the review-threads gate trusts a stored result before it queries
/// again, even when the pull request looks unchanged. Ten minutes bounds how
/// long any change the `updated_at`/head gate might miss can go unseen.
const THREAD_REFRESH: Duration = Duration::from_secs(600);

/// The issues and pull requests of GitHub.
#[derive(Clone, Debug)]
pub struct GitHub {
    api: Arc<dyn GitHubApi>,
    /// How long to wait for a new fork, which GitHub creates in the
    /// background, and how often to look.
    fork_wait: Duration,
    fork_poll: Duration,
    /// Take pull requests as tickets too, not only issues.
    pull_requests: bool,
    /// The GitHub instance's web address, `https://github.com`, which
    /// issue URLs in pull request bodies start with.
    web: String,
    /// How long the review-threads gate reuses a stored result.
    thread_refresh: Duration,
    /// Conditional-GET responses by argument list: the ETag to revalidate
    /// with and the body to return on a 304. Held behind an `Arc` so clones
    /// (the forge and the ticket tracker) share one cache.
    cache: Arc<Mutex<EtagCache>>,
    /// The review threads last read per `(repo, pr)`, to skip the GraphQL
    /// query while the pull request has not changed.
    threads: Arc<Mutex<ThreadGates>>,
    /// Each is logged once, and not at every poll of the issue that names it.
    dead: Arc<Mutex<DeadReferences>>,
    /// The accounts looked up so far, by login in lowercase: a turn that names
    /// them in its commits then costs no call. Kept until the daemon restarts.
    people: Arc<Mutex<HashMap<String, Identity>>>,
}

/// The dependencies that do not exist, as `(repo, issue, dependency)`.
type DeadReferences = HashSet<(String, u64, u64)>;

/// The review-threads gate, keyed by `(repo, pr)`.
type ThreadGates = HashMap<(String, u64), ThreadGate>;

/// An LRU cache of conditional-GET responses, bounded by entry count and by
/// the total size of the bodies it stores.
#[derive(Debug, Default)]
struct EtagCache {
    entries: HashMap<String, CacheEntry>,
    /// Bumps on every store and hit; the smallest marks the least recently
    /// used entry.
    tick: u64,
    /// The sum of every entry's stored bytes, kept in step with `entries` so
    /// eviction does not re-measure.
    bytes: usize,
}

/// One cached response: the raw JSON text as GitHub returned it, parsed only on
/// a hit. Storing the text rather than a parsed `serde_json::Value` keeps the
/// footprint close to the wire size, which a `Value` would multiply, and makes
/// the byte budget an accurate bound.
#[derive(Debug)]
struct CacheEntry {
    etag: String,
    body: String,
    used: u64,
}

impl CacheEntry {
    const fn size(&self) -> usize {
        self.etag.len() + self.body.len()
    }
}

impl EtagCache {
    /// The cached `(etag, body)` for `key`, marked most recently used. The
    /// caller carries both into the request, so a 304 can return the body
    /// even if a concurrent `store` evicts this entry meanwhile.
    fn peek(&mut self, key: &str) -> Option<(String, String)> {
        self.tick += 1;
        let used = self.tick;
        let entry = self.entries.get_mut(key)?;
        entry.used = used;
        Some((entry.etag.clone(), entry.body.clone()))
    }

    /// Store a fresh response, evicting least-recently-used entries while
    /// either the entry cap or the byte budget is exceeded.
    fn store(&mut self, key: String, etag: String, body: String) {
        self.tick += 1;
        let used = self.tick;
        let entry = CacheEntry { etag, body, used };
        // A body larger than the whole budget would evict every other entry and
        // then itself, emptying the cache on every fetch. Leave it uncached, and
        // drop any stale entry for its key rather than keep a mismatched one.
        if entry.size() > CACHE_BYTES {
            if let Some(old) = self.entries.remove(&key) {
                self.bytes -= old.size();
            }
            return;
        }
        self.bytes += entry.size();
        if let Some(old) = self.entries.insert(key, entry) {
            self.bytes -= old.size();
        }
        while self.entries.len() > CACHE_CAP || self.bytes > CACHE_BYTES {
            let lru = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| k.clone());
            match lru.and_then(|k| self.entries.remove(&k)) {
                Some(old) => self.bytes -= old.size(),
                None => break,
            }
        }
    }
}

/// What the review-threads gate remembers for one pull request.
#[derive(Debug)]
struct ThreadGate {
    updated_at: String,
    head_sha: String,
    review_comments: u64,
    fetched_at: Instant,
    threads: Vec<Feedback>,
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn names(list: &Value, key: &str) -> Vec<String> {
    list.as_array()
        .map(|items| items.iter().map(|i| text(&i[key])).collect())
        .unwrap_or_default()
}

fn to_issue(raw: &Value, pull_requests: bool) -> Option<Issue> {
    if !pull_requests && raw.get("pull_request").is_some() {
        return None;
    }
    Some(Issue {
        number: raw["number"].as_u64()?,
        key: None,
        title: text(&raw["title"]),
        body: text(&raw["body"]),
        labels: names(&raw["labels"], "name"),
        assignees: names(&raw["assignees"], "login"),
        milestone: raw["milestone"]["title"].as_str().map(str::to_owned),
        milestone_due: raw["milestone"]["due_on"].as_str().map(str::to_owned),
        open: raw["state"] == "open",
        created_at: text(&raw["created_at"]),
        author: text(&raw["user"]["login"]),
        blocked_by: Vec::new(),
    })
}

fn to_comment(raw: &Value) -> IssueComment {
    IssueComment {
        id: raw["id"].to_string(),
        author: text(&raw["user"]["login"]),
        body: text(&raw["body"]),
        created_at: text(&raw["created_at"]),
        author_is_bot: raw["user"]["type"] == "Bot",
    }
}

fn to_pr(raw: &Value) -> Result<PullRequest> {
    Ok(PullRequest {
        number: raw["number"]
            .as_u64()
            .context("pull request without number")?,
        url: text(&raw["html_url"]),
        open: raw["state"] == "open",
        merged: raw["merged_at"].is_string() || raw["merged"] == true,
        author: text(&raw["user"]["login"]),
        head_sha: text(&raw["head"]["sha"]),
        updated_at: text(&raw["updated_at"]),
        review_comments: raw["review_comments"].as_u64().unwrap_or(0),
        head_ref: text(&raw["head"]["ref"]),
        head_repo: text(&raw["head"]["repo"]["full_name"]),
        base_ref: text(&raw["base"]["ref"]),
        maintainer_can_modify: raw["maintainer_can_modify"] == true,
        mergeable: raw["mergeable"].as_bool(),
        requested_reviewers: requested_reviewers(raw),
        body: text(&raw["body"]),
    })
}

/// The people asked for a review of the pull request `raw`, without the teams.
fn requested_reviewers(raw: &Value) -> Vec<String> {
    let asked = items(&raw["requested_reviewers"]).iter();
    asked.map(|r| text(&r["login"])).collect()
}

fn to_pull(raw: &Value) -> Result<Pull> {
    Ok(Pull {
        number: raw["number"]
            .as_u64()
            .context("pull request without number")?,
        open: raw["state"] == "open",
        draft: raw["draft"] == true,
        title: text(&raw["title"]),
        body: text(&raw["body"]),
        author: text(&raw["user"]["login"]),
        labels: items(&raw["labels"])
            .iter()
            .map(|l| text(&l["name"]))
            .collect(),
        base_ref: text(&raw["base"]["ref"]),
        head_sha: text(&raw["head"]["sha"]),
        created_at: text(&raw["created_at"]),
        requested_reviewers: requested_reviewers(raw),
        merged: raw["merged_at"].as_str().map(|at| Merged {
            at: at.to_owned(),
            commit: text(&raw["merge_commit_sha"]),
        }),
    })
}

fn feedback(id: String, kind: FeedbackKind, raw: &Value) -> Feedback {
    Feedback {
        id,
        kind,
        author: text(&raw["user"]["login"]),
        author_is_bot: raw["user"]["type"] == "Bot",
        body: text(&raw["body"]),
        path: raw["path"].as_str().map(str::to_owned),
        line: raw["line"].as_u64(),
        node_id: raw["node_id"].as_str().map(str::to_owned),
        thread_node_id: None,
        outdated: None,
        thread_root: None,
        thread_resolved: false,
        on_pr: None,
        ci_run: None,
        review: None,
        url: raw["html_url"].as_str().map(str::to_owned),
        written_at: None,
    }
}

/// A line comment from the `reviewThreads` GraphQL query, tagged with its
/// `PRRT_` thread node id. `databaseId` is the REST id used to reply; `id` is
/// the `PRRC_` node id used to react.
fn line_feedback(thread_id: Option<&str>, resolved: bool, c: &Value) -> Feedback {
    Feedback {
        id: format!("line-{}", c["databaseId"]),
        kind: FeedbackKind::LineComment,
        author: gql_author(&c["author"]),
        author_is_bot: c["author"]["__typename"] == "Bot",
        body: text(&c["body"]),
        path: c["path"].as_str().map(str::to_owned),
        line: c["line"].as_u64(),
        node_id: c["id"].as_str().map(str::to_owned),
        thread_node_id: thread_id.map(str::to_owned),
        outdated: old_lines(c),
        thread_root: None,
        thread_resolved: resolved,
        on_pr: None,
        ci_run: None,
        review: Some(review_state(&c["pullRequestReview"]["state"])),
        url: c["url"].as_str().map(str::to_owned),
        written_at: c["createdAt"].as_str().map(str::to_owned),
    }
}

fn review_state(state: &Value) -> ReviewState {
    match state.as_str() {
        Some("APPROVED") => ReviewState::Approved,
        Some("CHANGES_REQUESTED") => ReviewState::ChangesRequested,
        Some("DISMISSED") => ReviewState::Dismissed,
        _ => ReviewState::Commented,
    }
}

/// What a review in this state says of the pull request. A dismissed one says
/// nothing any more.
const fn verdict(state: ReviewState) -> Verdict {
    match state {
        ReviewState::Approved => Verdict::Approve,
        ReviewState::ChangesRequested => Verdict::RequestChanges,
        ReviewState::Commented | ReviewState::Dismissed => Verdict::Comment,
    }
}

/// The reviews that carry feedback: a body, or "changes requested".
fn review_feedback(reviews: &[Value]) -> Vec<Feedback> {
    reviews
        .iter()
        .filter(|r| r["state"] == "CHANGES_REQUESTED" || !text(&r["body"]).trim().is_empty())
        .map(|r| Feedback {
            review: Some(review_state(&r["state"])),
            ..feedback(format!("review-{}", r["id"]), FeedbackKind::Review, r)
        })
        .collect()
}

/// Where the line comment `c` was written, when GitHub says that its lines
/// changed since: it gives no `line` then.
fn old_lines(c: &Value) -> Option<OldLines> {
    if !c["line"].is_null() {
        return None;
    }
    Some(OldLines {
        line: c["originalLine"].as_u64()?,
        start_line: c["originalStartLine"].as_u64(),
        commit: text(&c["originalCommit"]["oid"]),
    })
}

/// An author login as the REST API spells it. GraphQL names a bot `name`
/// where REST writes `name[bot]`, so append the suffix for a `Bot`: that
/// keeps reviewer matching (`review.reviewers`) and `bot_login` consistent
/// now that line comments come from GraphQL while reviews still come from REST.
fn gql_author(author: &Value) -> String {
    let login = text(&author["login"]);
    if !login.is_empty() && author["__typename"] == "Bot" {
        format!("{login}[bot]")
    } else {
        login
    }
}

/// The `reviewThreads` query, one page of it: `after` is the cursor the page
/// before ended at. Values go through GraphQL variables rather than being
/// spliced into the text. [`COMMENTS_PAGE`] completes it.
const REVIEW_THREADS_QUERY: &str = "query($owner: String!, $name: String!, $number: Int!, $after: String) \
    { repository(owner: $owner, name: $name) { pullRequest(number: $number) \
    { reviewThreads(first: 100, after: $after) { pageInfo { hasNextPage endCursor } \
    nodes { id isResolved comments(first: 100) { ...page } } } } } }";

/// One more page of one review thread's comments, for a thread that has more
/// than came with [`REVIEW_THREADS_QUERY`]. [`COMMENTS_PAGE`] completes it.
const THREAD_COMMENTS_QUERY: &str = "query($thread: ID!, $after: String) \
    { node(id: $thread) { ... on PullRequestReviewThread \
    { comments(first: 100, after: $after) { ...page } } } }";

/// What both queries read of a page of comments. The state of its review says
/// whether a comment came with an approval; `state` and `__typename` let
/// the daemon skip the viewer's unsubmitted comments and restore a bot's
/// `[bot]` suffix.
const COMMENTS_PAGE: &str = " fragment page on PullRequestReviewCommentConnection \
    { pageInfo { hasNextPage endCursor } \
    nodes { databaseId id body path line originalLine originalStartLine originalCommit { oid } \
    createdAt url pullRequestReview { state } state author { __typename login } } }";

/// Where the page after `connection`, a page of a GraphQL list, starts, or
/// `None` when it is the last one.
fn next_page(connection: &Value) -> Result<Option<String>> {
    let info = &connection["pageInfo"];
    if info["hasNextPage"] != true {
        return Ok(None);
    }
    let cursor = info["endCursor"].as_str().filter(|c| !c.is_empty());
    let cursor = cursor.context("GitHub says that a list goes on, but not from where")?;
    Ok(Some(cursor.to_owned()))
}

/// The feedback of one review thread: each of its `comments`, skipping only the
/// viewer's unsubmitted (`PENDING`) ones, which REST never returned.
///
/// Resolved threads are kept, not dropped: a reviewer may add a follow-up to
/// a thread while the agent works, and that comment can land before the
/// thread is resolved. `handled_feedback` (keyed on each comment's id) drops
/// the ones already answered, exactly as it did when the list came from REST,
/// so resolving a thread only signals that its feedback was addressed. Each
/// comment carries its thread's `isResolved`, which `review.resolve_threads`
/// uses to stop offering a skipped comment once a person resolves its thread.
fn thread_feedback(thread: &Value, comments: &[Value]) -> Vec<Feedback> {
    let thread_id = thread["id"].as_str();
    let resolved = thread["isResolved"] == true;
    let root = comments.first().and_then(|c| c["databaseId"].as_u64());
    comments
        .iter()
        .filter(|c| c["state"] != "PENDING")
        .map(|c| Feedback {
            thread_root: root,
            ..line_feedback(thread_id, resolved, c)
        })
        .collect()
}

/// The highest of the permissions GitHub lists for the account.
fn permission(permissions: &Value) -> Option<&'static str> {
    [
        ("admin", "ADMIN"),
        ("maintain", "MAINTAIN"),
        ("push", "WRITE"),
        ("triage", "TRIAGE"),
        ("pull", "READ"),
    ]
    .iter()
    .find(|(key, _)| permissions[key] == true)
    .map(|(_, name)| *name)
}

/// What the account may do, from the permissions GitHub lists for it.
fn rights(permissions: &Value) -> Rights {
    match permission(permissions) {
        None => Rights::Unknown,
        Some("READ") => Rights::Read,
        Some("TRIAGE") => Rights::Triage,
        Some(_) => Rights::Write,
    }
}

/// Accept `repo` as the fork `fork` only when GitHub says it is a fork of
/// `upstream`, directly or through another fork.
fn check_fork(repo: &Value, fork: &str, upstream: &str) -> Result<()> {
    let is = |key: &str| {
        repo[key]["full_name"]
            .as_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(upstream))
    };
    if repo["fork"] == true && (is("parent") || is("source")) {
        return Ok(());
    }
    let what = match repo["parent"]["full_name"].as_str() {
        Some(parent) => format!("a fork of {parent}"),
        None => "not a fork".to_owned(),
    };
    Err(ForkError(format!(
        "{fork} exists but is {what}, not a fork of {upstream}. The project works once that repository is deleted or renamed, or once `fork` names the bot's fork of {upstream}"
    ))
    .into())
}

/// How commits name an account of the instance at `web`: its public name, or
/// its login without one, and the address GitHub links to it.
fn to_identity(user: &Value, web: &str) -> Result<Identity> {
    let login = text(&user["login"]);
    let id = user["id"].as_u64().context("GitHub gave no account id")?;
    anyhow::ensure!(!login.is_empty(), "GitHub gave no login");
    let host = web.split_once("://").map_or(web, |(_, host)| host);
    let host = host.split(':').next().unwrap_or(host);
    // A person writes the name: keep it to what fits in one line of a commit.
    let mut name = text(&user["name"]);
    name.retain(|c| !c.is_control() && !matches!(c, '<' | '>'));
    let name = name.trim();
    let named = name.chars().any(char::is_alphanumeric);
    Ok(Identity {
        name: if named {
            name.to_owned()
        } else {
            login.clone()
        },
        email: format!("{id}+{login}@users.noreply.{host}"),
    })
}

/// Percent-encode a path segment.
fn encode(segment: &str) -> String {
    segment
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// The bytes of a file GitHub gives as base64, in lines.
fn decoded(file: &Value) -> Result<Vec<u8>> {
    let mut content = text(&file["content"]);
    content.retain(|c| !c.is_ascii_whitespace());
    STANDARD
        .decode(content)
        .context("GitHub answered with a file that is no base64")
}

/// Read the JSON GitHub answered `request` with.
fn parse(request: &Request, body: &str) -> Result<Value> {
    serde_json::from_str(body)
        .with_context(|| format!("{}: GitHub answered with invalid JSON", request.path))
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

impl GitHub {
    /// GitHub through the `gh` command `program`.
    pub fn new(program: String) -> Self {
        Self::with_api(Arc::new(GhCli::new(program)))
    }

    /// GitHub through `program` as the account whose token is in the variable,
    /// or stored secret, `token_env`: the reviewing account.
    pub fn signed_in_from(program: String, token_env: String) -> Self {
        Self::with_api(Arc::new(GhCli::new(program).signed_in_from(token_env)))
    }

    pub fn with_api(api: Arc<dyn GitHubApi>) -> Self {
        Self {
            api,
            fork_wait: Duration::from_secs(300),
            fork_poll: Duration::from_secs(5),
            pull_requests: false,
            web: "https://github.com".into(),
            thread_refresh: THREAD_REFRESH,
            cache: Arc::default(),
            threads: Arc::default(),
            dead: Arc::default(),
            people: Arc::default(),
        }
    }

    #[must_use]
    pub const fn with_fork_wait(mut self, wait: Duration, poll: Duration) -> Self {
        self.fork_wait = wait;
        self.fork_poll = poll;
        self
    }

    /// Talk about a GitHub instance other than github.com: `web` is its
    /// address, such as `https://github.example.com`. `gh` gets the host
    /// from `GH_HOST`, which every child process gets.
    #[must_use]
    pub fn with_web(mut self, web: String) -> Self {
        self.web = web;
        self
    }

    /// Take pull requests as tickets as well as issues: GitHub lists both as
    /// issues.
    #[must_use]
    pub const fn with_pull_requests(mut self) -> Self {
        self.pull_requests = true;
        self
    }

    /// Open an issue: its number and web page.
    async fn post_issue(&self, repo: &str, title: &str, body: &str) -> Result<(u64, String)> {
        let request = Request::post(format!("repos/{repo}/issues"))
            .field("title", title)
            .field("body", body);
        let made = self.send(request).await?;
        let number = made["number"].as_u64();
        let number =
            number.with_context(|| format!("GitHub gave no number for the new issue in {repo}"))?;
        Ok((number, text(&made["html_url"])))
    }

    /// How many commits `branch` of the fork `fork` has that the same branch
    /// of its parent lacks, and how many it lacks, as `(ahead, behind)`.
    async fn fork_lag(&self, fork: &str, branch: &str) -> Result<(u64, u64)> {
        let found = self
            .raw_repository(fork)
            .await?
            .with_context(|| format!("{fork} does not exist or the token cannot see it"))?;
        let parent = text(&found["parent"]["full_name"]);
        let owner = parent.split('/').next().unwrap_or_default();
        anyhow::ensure!(!owner.is_empty(), "{fork} is not a fork");
        let path = format!("repos/{fork}/compare/{owner}:{branch}...{branch}");
        let compared = self.send(Request::get(path)).await?;
        let count = |key: &str| {
            compared[key]
                .as_u64()
                .with_context(|| format!("GitHub gave no {key} comparing {fork} with {parent}"))
        };
        Ok((count("ahead_by")?, count("behind_by")?))
    }

    /// A repository, or `None` when GitHub says it does not exist.
    async fn raw_repository(&self, repo: &str) -> Result<Option<Value>> {
        match self.send(Request::get(format!("repos/{repo}"))).await {
            Ok(value) => Ok(Some(value)),
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Fork `upstream` as `fork`: into the bot's account, or into the
    /// organization that owns `fork`.
    async fn create_fork(&self, upstream: &str, fork: &str) -> Result<()> {
        let (owner, name) = fork.split_once('/').context("fork is not owner/name")?;
        let me = self.send(Request::get("user")).await?;
        let login = text(&me["login"]);
        let mut request = Request::post(format!("repos/{upstream}/forks")).field("name", name);
        if !owner.eq_ignore_ascii_case(&login) {
            request = request.field("organization", owner);
        }
        let created = self
            .send(request)
            .await
            .with_context(|| format!("cannot create the fork {fork} of {upstream}"))?;
        // GitHub answers with the fork the account already has, under its
        // own name, instead of making a second one.
        let full_name = text(&created["full_name"]);
        if !full_name.eq_ignore_ascii_case(fork) {
            return Err(ForkError(format!(
                "GitHub made or kept the fork of {upstream} as {full_name}, not {fork}. The project works with `fork: {full_name}` in its file"
            ))
            .into());
        }
        Ok(())
    }

    /// Wait until GitHub serves a fork it is still creating.
    async fn wait_for_fork(&self, fork: &str) -> Result<Value> {
        let start = tokio::time::Instant::now();
        loop {
            if let Some(repo) = self.raw_repository(fork).await? {
                return Ok(repo);
            }
            if start.elapsed() >= self.fork_wait {
                bail!(
                    "the fork {fork} was not ready after {}s",
                    self.fork_wait.as_secs()
                );
            }
            tokio::time::sleep(self.fork_poll).await;
        }
    }

    /// Send a request and read the JSON it answers, `null` when it has none.
    async fn send(&self, request: Request) -> Result<Value> {
        match self.api.send(&request).await? {
            Answer::Fresh { body, .. } if body.trim().is_empty() => Ok(Value::Null),
            Answer::Fresh { body, .. } => parse(&request, &body),
            Answer::NotModified => bail!("{}: 304 Not Modified to a plain request", request.path),
        }
    }

    /// A GET, cached by ETag. Sends the ETag when the request is already
    /// cached; when GitHub says that it still holds it returns the cached
    /// body, else it stores the new ETag and body. A 304 on an authenticated
    /// request does not count against GitHub's primary rate limit, so an idle
    /// poll is almost free.
    ///
    /// Writes, GraphQL and `raw_repository()` keep using [`Self::send`]: the
    /// fork wait loop needs a fresh answer, not a cached one.
    async fn get(&self, mut request: Request) -> Result<Value> {
        let key = request.key();
        // Take the ETag and its body together, up front: a 304 returns this
        // body whatever the cache holds by the time the answer comes, so a
        // concurrent `store` that evicted the entry cannot turn a 304 into an
        // error.
        let cached = lock(&self.cache).peek(&key);
        request.cached = true;
        request.etag = cached.as_ref().map(|(etag, _)| etag.clone());
        let (etag, body) = match self.api.send(&request).await? {
            Answer::NotModified => {
                let (etag, body) = cached.with_context(|| {
                    format!(
                        "{}: 304 Not Modified but the cache has no body",
                        request.path
                    )
                })?;
                (Some(etag), body)
            }
            // A successful GET always returns JSON (an object or an array);
            // an empty body is a truncated response, never a real answer, so
            // it is never cached: every later 304 would serve it, hiding a
            // failing check or a blocker until the resource changes.
            Answer::Fresh { body, .. } if body.trim().is_empty() => {
                bail!("{}: GitHub answered with an empty body", request.path);
            }
            Answer::Fresh { etag, body } => (etag, body),
        };
        let value = parse(&request, &body)?;
        // Stored again after a 304 too, so a long-lived entry that is often
        // revalidated is not the one a later `store` evicts.
        if let Some(etag) = etag {
            lock(&self.cache).store(key, etag, body);
        }
        Ok(value)
    }

    /// The open issues whose `filter` is `value`.
    async fn list_issues(
        &self,
        repo: &str,
        filter: &'static str,
        value: &str,
    ) -> Result<Vec<Value>> {
        let request = Request::get(format!("repos/{repo}/issues"))
            .field("state", "open")
            .field("per_page", "100")
            .field(filter, value);
        Ok(items(&self.get(request).await?).to_vec())
    }

    /// Open issues this one is blocked by, from GitHub and from its body.
    async fn blockers(&self, repo: &str, issue: &Issue) -> Result<Vec<u64>> {
        let path = format!(
            "repos/{repo}/issues/{}/dependencies/blocked_by",
            issue.number
        );
        // Cached so an idle poll of a ticket in review stays conditional.
        // Older GitHub servers have no dependency API: a 404 means "no linked
        // blockers", the body still counts. Any other error propagates, so a
        // failed call never silently reads as unblocked.
        let linked = match self.get(Request::get(path)).await {
            Ok(value) => value,
            Err(e) if is_not_found(&e) => Value::Null,
            Err(e) => return Err(e),
        };
        let mut open: Vec<u64> = items(&linked)
            .iter()
            .filter(|i| i["state"] == "open")
            .filter_map(|i| i["number"].as_u64())
            .collect();
        for number in body_dependencies(&issue.body, repo, &self.web) {
            if !open.contains(&number) && self.is_open(repo, number, issue.number).await? {
                open.push(number);
            }
        }
        Ok(open)
    }

    /// Whether `number`, which the body of issue `named_in` depends on, is
    /// open. A number that does not exist, such as a typo or a deleted issue,
    /// blocks nothing: failing on it would stop the intake of every issue.
    async fn is_open(&self, repo: &str, number: u64, named_in: u64) -> Result<bool> {
        match self.raw_issue(repo, number).await {
            Ok(raw) => Ok(raw["state"] == "open"),
            Err(e) if is_not_found(&e) => {
                if lock(&self.dead).insert((repo.to_owned(), named_in, number)) {
                    amaru_support::log(&format!(
                        "{repo}#{named_in} depends on #{number}, which does not exist: ignored"
                    ));
                }
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    async fn raw_issue(&self, repo: &str, number: u64) -> Result<Value> {
        self.get(Request::get(format!("repos/{repo}/issues/{number}")))
            .await
    }

    async fn complete(&self, repo: &str, raw: Vec<Value>) -> Result<Vec<Issue>> {
        let mut issues = Vec::new();
        for mut issue in raw.iter().filter_map(|r| to_issue(r, self.pull_requests)) {
            if !issues.iter().any(|i: &Issue| i.number == issue.number) {
                issue.blocked_by = self.blockers(repo, &issue).await?;
                issues.push(issue);
            }
        }
        Ok(issues)
    }

    async fn milestone_number(&self, repo: &str, wanted: &str) -> Result<String> {
        let request = Request::get(format!("repos/{repo}/milestones"))
            .field("state", "open")
            .field("per_page", "100");
        let list = self.send(request).await?;
        let found = items(&list).iter().find(|m| {
            let title = m["title"].as_str().unwrap_or_default();
            title.eq_ignore_ascii_case(wanted) || wanted.parse::<u64>().ok() == m["number"].as_u64()
        });
        match found.and_then(|m| m["number"].as_u64()) {
            Some(number) => Ok(number.to_string()),
            None => bail!("no open milestone '{wanted}' in {repo}"),
        }
    }
}

#[async_trait]
impl TicketSource for GitHub {
    async fn eligible(&self, repo: &str, selector: &Selector) -> Result<Vec<Issue>> {
        let mut raw = Vec::new();
        for label in &selector.labels {
            raw.extend(self.list_issues(repo, "labels", label).await?);
        }
        if let Some(login) = &selector.assignee {
            raw.extend(self.list_issues(repo, "assignee", login).await?);
        }
        self.complete(repo, raw).await
    }

    async fn milestone(&self, repo: &str, milestone: &str) -> Result<Vec<Issue>> {
        let number = self.milestone_number(repo, milestone).await?;
        let raw = self.list_issues(repo, "milestone", &number).await?;
        self.complete(repo, raw).await
    }

    async fn issue(&self, repo: &str, number: u64) -> Result<Issue> {
        let raw = self.raw_issue(repo, number).await?;
        let mut issue = to_issue(&raw, self.pull_requests)
            .ok_or_else(|| NotAnIssue(format!("{repo}#{number}")))?;
        issue.blocked_by = self.blockers(repo, &issue).await?;
        Ok(issue)
    }

    async fn resolve(&self, repo: &str, number: u64) -> Result<ResolvedRef> {
        let raw = self.raw_issue(repo, number).await?;
        let is_pr = raw.get("pull_request").is_some();
        let closes = if is_pr {
            body_closes(&text(&raw["body"]), repo, &self.web)
        } else {
            Vec::new()
        };
        Ok(ResolvedRef {
            kind: if is_pr {
                RefKind::PullRequest
            } else {
                RefKind::Issue
            },
            title: text(&raw["title"]),
            author: text(&raw["user"]["login"]),
            open: raw["state"] == "open",
            closes,
            ..Default::default()
        })
    }

    async fn comment(&self, repo: &str, number: u64, body: &str) -> Result<()> {
        let path = format!("repos/{repo}/issues/{number}/comments");
        self.send(Request::post(path).field("body", body)).await?;
        Ok(())
    }

    async fn create_issue(&self, repo: &str, title: &str, body: &str) -> Result<OpenedIssue> {
        let (number, url) = self.post_issue(repo, title, body).await?;
        Ok(OpenedIssue {
            name: format!("{repo}#{number}"),
            url,
        })
    }

    async fn add_label(&self, repo: &str, number: u64, label: &str) -> Result<()> {
        let path = format!("repos/{repo}/issues/{number}/labels");
        self.send(Request::post(path).field("labels", vec![label]))
            .await?;
        Ok(())
    }

    async fn remove_label(&self, repo: &str, number: u64, label: &str) -> Result<()> {
        let path = format!("repos/{repo}/issues/{number}/labels/{}", encode(label));
        match self.send(Request::delete(path)).await {
            Ok(_) => Ok(()),
            // Removing a label that is not there is not an error for the daemon.
            Err(e) if is_not_found(&e) => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn all_comments(&self, repo: &str, number: u64) -> Result<Vec<IssueComment>> {
        let request = Request::get(format!("repos/{repo}/issues/{number}/comments"));
        let found = self.every(request, |page| page).await?;
        Ok(found.iter().map(to_comment).collect())
    }

    async fn comments_since(
        &self,
        repo: &str,
        number: u64,
        since: &str,
    ) -> Result<Vec<IssueComment>> {
        let path = format!("repos/{repo}/issues/{number}/comments");
        let request = Request::get(path).field("since", since);
        let found = self.every(request, |page| page).await?;
        Ok(found.iter().map(to_comment).collect())
    }
}

#[async_trait]
impl Forge for GitHub {
    // `can_push` keeps the trait's default, through `repo_access`: a
    // repository the token cannot see (a private fork) is one it cannot
    // push to.
    async fn repo_access(&self, repo: &str) -> Result<Option<Rights>> {
        let found = self.raw_repository(repo).await?;
        Ok(found.map(|v| rights(&v["permissions"])))
    }

    async fn repository(&self, repo: &str) -> Result<Repository> {
        let raw = self.send(Request::get(format!("repos/{repo}"))).await?;
        Ok(Repository {
            name: text(&raw["full_name"]),
            default_branch: raw["default_branch"].as_str().map(str::to_owned),
            permission: permission(&raw["permissions"]).map(str::to_owned),
            private: raw["private"] == true,
            url: text(&raw["html_url"]),
        })
    }

    async fn login(&self) -> Result<String> {
        let me = self.send(Request::get("user")).await?;
        let login = text(&me["login"]);
        anyhow::ensure!(!login.is_empty(), "GitHub gave no login");
        Ok(login)
    }

    async fn file(&self, repo: &str, path: &str, max: u64) -> Result<Option<Vec<u8>>> {
        let segments: Vec<String> = path.split('/').map(encode).collect();
        let request = Request::get(format!("repos/{repo}/contents/{}", segments.join("/")));
        let found = match self.send(request).await {
            Ok(found) => found,
            Err(e) if is_not_found(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        if found["type"] != "file" {
            return Ok(None);
        }
        if found["size"].as_u64().is_none_or(|size| size > max) {
            bail!("{path} of {repo} is larger than {} KB", max >> 10);
        }
        // GitHub leaves the content of a file over 1 MB out.
        if found["encoding"] == "base64" {
            return decoded(&found).map(Some);
        }
        let blob = format!("repos/{repo}/git/blobs/{}", text(&found["sha"]));
        decoded(&self.send(Request::get(blob)).await?).map(Some)
    }

    async fn identity(&self, login: &str) -> Result<Option<Identity>> {
        let key = login.to_lowercase();
        if let Some(known) = lock(&self.people).get(&key) {
            return Ok(Some(known.clone()));
        }
        let request = Request::get(format!("users/{}", encode(login)));
        let user = match self.send(request).await {
            Ok(user) => user,
            Err(e) if is_not_found(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        let found = to_identity(&user, &self.web)?;
        lock(&self.people).insert(key, found.clone());
        Ok(Some(found))
    }

    async fn ensure_fork(&self, target: &Target) -> Result<()> {
        let Some(fork) = &target.fork else {
            return Ok(());
        };
        let repo = match self.raw_repository(fork).await? {
            Some(repo) => repo,
            None => {
                amaru_support::log(&format!("creating the fork {fork} of {}", target.upstream));
                self.create_fork(&target.upstream, fork).await?;
                self.wait_for_fork(fork).await?
            }
        };
        check_fork(&repo, fork, &target.upstream)
    }

    async fn find_pr(&self, target: &Target, branch: &str) -> Result<Option<PullRequest>> {
        let path = format!("repos/{}/pulls", target.upstream);
        let request = Request::get(path)
            .field("head", target.head(branch))
            .field("state", "all");
        let list = self.send(request).await?;
        items(&list).first().map(to_pr).transpose()
    }

    async fn open_pr(&self, target: &Target, pr: &NewPullRequest) -> Result<PullRequest> {
        let request = Request::post(format!("repos/{}/pulls", target.upstream))
            .field("title", pr.title.as_str())
            .field("head", target.head(&pr.branch))
            .field("base", pr.base.as_str())
            .field("body", pr.body.as_str());
        to_pr(&self.send(request).await?)
    }

    async fn pr(&self, repo: &str, number: u64) -> Result<PullRequest> {
        let pr = to_pr(
            &self
                .get(Request::get(format!("repos/{repo}/pulls/{number}")))
                .await?,
        )?;
        // Once a pull request is closed or merged it is no longer polled, so
        // drop its review-threads gate entry: the map then holds only the open
        // pull requests still being watched, and a long-running daemon stays
        // flat instead of keeping one entry per pull request it ever saw.
        if !pr.open {
            lock(&self.threads).remove(&(repo.to_owned(), number));
        }
        Ok(pr)
    }

    async fn feedback(&self, repo: &str, pr: &PullRequest) -> Result<Received> {
        let n = pr.number;
        let reviews = self.review_list(repo, n).await?;
        let mut found = review_feedback(&reviews);
        found.extend(self.review_threads_cached(repo, pr).await?);
        for c in self
            .every(
                Request::get(format!("repos/{repo}/issues/{n}/comments")),
                |page| page,
            )
            .await?
        {
            found.push(feedback(
                format!("comment-{}", c["id"]),
                FeedbackKind::Comment,
                &c,
            ));
        }
        found.extend(self.failed_checks(repo, &pr.head_sha).await?);
        Ok(Received {
            feedback: found,
            reviews: reviews.iter().map(submitted).collect(),
        })
    }

    /// One GraphQL query, none while the pull request did not change.
    async fn line_threads(&self, repo: &str, pr: &PullRequest) -> Result<Vec<Feedback>> {
        self.review_threads_cached(repo, pr).await
    }

    async fn ci_run(&self, repo: &str, run: u64) -> Result<CiRun> {
        let path = format!("repos/{repo}/actions/runs/{run}");
        Ok(to_run(&self.get(Request::get(path)).await?))
    }

    async fn rerun_failed_jobs(&self, repo: &str, run: u64) -> Result<()> {
        let path = format!("repos/{repo}/actions/runs/{run}/rerun-failed-jobs");
        self.send(Request::post(path)).await?;
        Ok(())
    }

    /// One request for each of [`BUILD_EVENTS`], free while nothing changed.
    async fn builds(&self, repo: &str, branch: &str) -> Result<Vec<Build>> {
        let mut runs = Vec::new();
        for event in BUILD_EVENTS {
            let request = Request::get(format!("repos/{repo}/actions/runs"))
                .field("branch", branch)
                .field("event", event)
                .field("exclude_pull_requests", "true")
                .field("per_page", "100");
            let page = self.get(request).await?;
            runs.extend(items(&page["workflow_runs"]).iter().filter_map(to_build));
        }
        runs.sort_by_key(|b| std::cmp::Reverse(b.id));
        let mut seen = HashSet::new();
        runs.retain(|b| seen.insert(b.workflow));
        Ok(runs)
    }

    async fn build(&self, repo: &str, run: u64) -> Result<Option<Build>> {
        let path = format!("repos/{repo}/actions/runs/{run}");
        Ok(to_build(&self.get(Request::get(path)).await?))
    }

    async fn failed_jobs(&self, repo: &str, run: u64, limit: usize) -> Result<Vec<FailedJob>> {
        let request = Request::get(format!("repos/{repo}/actions/runs/{run}/jobs"));
        let jobs = self.every(request, |page| &page["jobs"]).await?;
        let mut failed = Vec::new();
        for job in jobs.iter().filter(|j| has_failed(j)).take(limit) {
            let path = format!("repos/{repo}/actions/jobs/{}/logs", job["id"]);
            // Too large to keep.
            let log = match self.api.send(&Request::text(path)).await {
                Ok(Answer::Fresh { body, .. }) => Ok(body),
                Ok(Answer::NotModified) => Ok(String::new()),
                // GitHub deletes logs after a while, and has none of a job
                // that never started.
                Err(e) if is_not_found(&e) => Ok(String::new()),
                Err(e) if is_no_answer(&e) => return Err(e),
                Err(e) => Err(format!("{e:#}")),
            };
            failed.push(FailedJob {
                name: text(&job["name"]),
                url: text(&job["html_url"]),
                log,
            });
        }
        Ok(failed)
    }

    async fn open_issue(&self, repo: &str, (title, body): (&str, &str), mark: &str) -> Result<u64> {
        let login = self.login().await?;
        let mine = self.list_issues(repo, "creator", &login).await?;
        let marked = |i: &&Value| i["body"].as_str().is_some_and(|b| b.contains(mark));
        let mut issues = mine.iter().filter(|i| i.get("pull_request").is_none());
        let open = issues.find(marked);
        if let Some(number) = open.and_then(|i| i["number"].as_u64()) {
            return Ok(number);
        }
        Ok(self.post_issue(repo, title, body).await?.0)
    }

    async fn close_issue(&self, repo: &str, number: u64) -> Result<()> {
        let request =
            Request::patch(format!("repos/{repo}/issues/{number}")).field("state", "closed");
        self.send(request).await?;
        Ok(())
    }

    async fn reply(&self, repo: &str, pr: u64, to: &Feedback, body: &str) -> Result<()> {
        let path = match (to.kind, to.id.strip_prefix("line-")) {
            (FeedbackKind::LineComment, Some(own)) => {
                // Feedback stored before it named its root has only its own id.
                let id = to
                    .thread_root
                    .map_or_else(|| own.to_owned(), |r| r.to_string());
                format!("repos/{repo}/pulls/{pr}/comments/{id}/replies")
            }
            _ => format!("repos/{repo}/issues/{pr}/comments"),
        };
        self.send(Request::post(path).field("body", body)).await?;
        Ok(())
    }

    async fn comment_on_pr(&self, repo: &str, pr: u64, body: &str) -> Result<()> {
        // GitHub takes a pull request's comments as those of the issue with
        // its number, in its own repository.
        TicketSource::comment(self, repo, pr, body).await
    }

    async fn resolve_thread(&self, thread_node_id: &str) -> Result<()> {
        let query = "mutation($threadId: ID!) \
            { resolveReviewThread(input: {threadId: $threadId}) { thread { id isResolved } } }";
        self.send(Request::graphql(query).field("threadId", thread_node_id))
            .await?;
        Ok(())
    }

    async fn react(&self, to: &Feedback, reaction: Reaction) -> Result<()> {
        let Some(content) = reaction.github_name() else {
            return Ok(());
        };
        let id = to
            .node_id
            .as_deref()
            .with_context(|| format!("{} has no node id to react to", to.id))?;
        // GraphQL, because reviews have no REST endpoint for reactions.
        let query = format!(
            "mutation($id: ID!) {{ addReaction(input: {{subjectId: $id, content: {content}}}) {{ reaction {{ content }} }} }}"
        );
        self.send(Request::graphql(&query).field("id", id)).await?;
        Ok(())
    }

    async fn request_review(&self, repo: &str, pr: u64, reviewers: &[String]) -> Result<()> {
        if reviewers.is_empty() {
            return Ok(());
        }
        let path = format!("repos/{repo}/pulls/{pr}/requested_reviewers");
        let request = Request::post(path).field("reviewers", reviewers.to_vec());
        self.send(request).await?;
        Ok(())
    }

    async fn edit_pr_body(&self, repo: &str, pr: u64, body: &str) -> Result<()> {
        let path = format!("repos/{repo}/pulls/{pr}");
        self.send(Request::patch(path).field("body", body)).await?;
        Ok(())
    }

    async fn retarget_pr(&self, repo: &str, pr_number: u64, new_base: &str) -> Result<()> {
        let path = format!("repos/{repo}/pulls/{pr_number}");
        self.send(Request::patch(path).field("base", new_base))
            .await?;
        Ok(())
    }

    async fn branch_head(&self, repo: &str, branch: &str) -> Result<Option<String>> {
        let path = format!("repos/{repo}/git/ref/heads/{branch}");
        match self.send(Request::get(path)).await {
            Ok(found) => Ok(Some(text(&found["object"]["sha"])).filter(|s| !s.is_empty())),
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn delete_branch(&self, repo: &str, branch: &str) -> Result<bool> {
        let path = format!("repos/{repo}/git/refs/heads/{branch}");
        match self.send(Request::delete(path)).await {
            Ok(_) => Ok(true),
            Err(e) if is_missing_ref(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    async fn prs_for_issue(&self, repo: &str, issue: &IssueRef) -> Result<Vec<PullRequest>> {
        let query = search_query(repo, issue);
        let request = Request::get("search/issues").field("q", query);
        let result = self.send(request).await?;
        let mut prs = Vec::new();
        for item in items(&result["items"]) {
            let title = text(&item["title"]);
            let body = text(&item["body"]);
            if pr_addresses(&title, &body, repo, issue, &self.web) {
                let number = item["number"].as_u64().unwrap_or(0);
                if number > 0 {
                    let raw = self
                        .send(Request::get(format!("repos/{repo}/pulls/{number}")))
                        .await?;
                    // A pull request GitHub describes oddly is left out;
                    // the others can still be used.
                    match to_pr(&raw) {
                        Ok(pr) => prs.push(pr),
                        Err(e) => amaru_support::log(&format!(
                            "{repo}#{number}: cannot read the pull request: {e:#}"
                        )),
                    }
                }
            }
        }
        Ok(prs)
    }

    async fn pr_labels(&self, repo: &str, pr_number: u64) -> Result<Vec<String>> {
        let result = self
            .get(Request::get(format!(
                "repos/{repo}/issues/{pr_number}/labels"
            )))
            .await?;
        Ok(items(&result)
            .iter()
            .filter_map(|l| l["name"].as_str().map(str::to_owned))
            .collect())
    }

    async fn open_pulls(&self, repo: &str) -> Result<Vec<Pull>> {
        let request = Request::get(format!("repos/{repo}/pulls")).field("state", "open");
        let found = self.every(request, |page| page).await?;
        found.iter().map(to_pull).collect()
    }

    async fn closed_pulls(&self, repo: &str) -> Result<Vec<Pull>> {
        let request = Request::get(format!("repos/{repo}/pulls"))
            .field("state", "closed")
            .field("sort", "updated")
            .field("direction", "desc")
            .field("per_page", PAGE.to_string());
        items(&self.get(request).await?)
            .iter()
            .map(to_pull)
            .collect()
    }

    async fn pull_commits(&self, repo: &str, number: u64) -> Result<Vec<PullCommit>> {
        let request = Request::get(format!("repos/{repo}/pulls/{number}/commits"));
        let found = self.every(request, |page| page).await?;
        let commit = |raw: &Value| PullCommit {
            sha: text(&raw["sha"]),
            author_email: text(&raw["commit"]["author"]["email"]),
            authored_at: text(&raw["commit"]["author"]["date"]),
        };
        Ok(found.iter().map(commit).collect())
    }

    async fn pull(&self, repo: &str, number: u64) -> Result<Pull> {
        let path = format!("repos/{repo}/pulls/{number}");
        to_pull(&self.get(Request::get(path)).await?)
    }

    async fn submit_review(
        &self,
        repo: &str,
        pr: u64,
        review: &NewReview,
    ) -> Result<Option<String>> {
        let event = match review.verdict {
            Verdict::Comment => "COMMENT",
            Verdict::Approve => "APPROVE",
            Verdict::RequestChanges => "REQUEST_CHANGES",
        };
        let mut request = Request::post(format!("repos/{repo}/pulls/{pr}/reviews"))
            .field("event", event)
            .field("body", review.body.as_str())
            .field("commit_id", review.commit.as_str());
        if !review.comments.is_empty() {
            let comments: Vec<Value> = review.comments.iter().map(line_comment).collect();
            request = request.field("comments", comments);
        }
        let sent = self.send(request).await?;
        Ok(sent["html_url"].as_str().map(str::to_owned))
    }

    async fn submitted_reviews(&self, repo: &str, pr: u64) -> Result<Vec<Submitted>> {
        let reviews = self.review_list(repo, pr).await?;
        Ok(reviews.iter().map(submitted).collect())
    }

    async fn review_requested_at(
        &self,
        repo: &str,
        pr: u64,
        login: &str,
    ) -> Result<Option<String>> {
        let request = Request::get(format!("repos/{repo}/issues/{pr}/events"));
        let events = self.every(request, |page| page).await?;
        let mut asked = events.iter().rev().filter(|e| {
            let who = text(&e["requested_reviewer"]["login"]);
            e["event"] == "review_requested" && who.eq_ignore_ascii_case(login)
        });
        Ok(asked.next().map(|e| text(&e["created_at"])))
    }

    async fn close_pr(&self, repo: &str, number: u64) -> Result<()> {
        let path = format!("repos/{repo}/pulls/{number}");
        self.send(Request::patch(path).field("state", "closed"))
            .await?;
        Ok(())
    }

    async fn sync_fork(&self, fork: &str, branch: &str) -> Result<()> {
        // Decided from the branch, not from what `merge-upstream` did: a
        // clean merge of a diverged fork leaves it ahead and no longer behind,
        // and a second `merge-upstream` would answer that all is well.
        let (ahead, behind) = self.fork_lag(fork, branch).await?;
        if ahead > 0 {
            return Err(super::ForkDiverged::error(fork, branch));
        }
        if behind == 0 {
            return Ok(());
        }
        let path = format!("repos/{fork}/merge-upstream");
        match self.send(Request::post(path).field("branch", branch)).await {
            // A commit pushed to the fork since the compare: GitHub merged
            // upstream in with a merge commit, or refused on a conflict (409).
            Ok(answer) if answer["merge_type"] == "merge" => {
                Err(super::ForkDiverged::error(fork, branch))
            }
            Ok(_) => Ok(()),
            Err(e) if api::is_conflict(&e) => Err(super::ForkDiverged::error(fork, branch)),
            Err(e) => Err(e),
        }
    }

    async fn issues_enabled(&self, repo: &str) -> Result<bool> {
        let found = self
            .raw_repository(repo)
            .await?
            .with_context(|| format!("{repo} does not exist or the token cannot see it"))?;
        found["has_issues"]
            .as_bool()
            .with_context(|| format!("GitHub did not say whether {repo} has issues"))
    }
}

/// A comment of a review to submit, on the changed side of the diff.
fn line_comment(note: &LineNote) -> Value {
    let mut comment = json!({
        "path": note.path,
        "line": note.line,
        "side": "RIGHT",
        "body": note.body,
    });
    if let Some(start) = note.start_line {
        comment["start_line"] = start.into();
        comment["start_side"] = "RIGHT".into();
    }
    comment
}

fn submitted(raw: &Value) -> Submitted {
    let state = review_state(&raw["state"]);
    Submitted {
        author: text(&raw["user"]["login"]),
        body: text(&raw["body"]),
        verdict: verdict(state),
        dismissed: state == ReviewState::Dismissed,
        commit: text(&raw["commit_id"]),
    }
}

/// The GitHub search that finds candidate pull requests for an issue, by what
/// its tracker says they mention. [`pr_addresses`] then matches each candidate
/// precisely.
fn search_query(repo: &str, issue: &IssueRef) -> String {
    let terms = issue.link().search_terms();
    format!("repo:{repo} type:pr is:open {terms}")
}

impl GitHub {
    /// Every item of the list `request` asks for, page after page: GitHub
    /// gives at most 100 at a time, and comments and reviews oldest first, so
    /// one page would leave out the newest. `list` finds the items in a page.
    /// Each page is a request of its own in the `ETag` cache, and a list of
    /// fewer than 100 items takes one request.
    async fn every(&self, request: Request, list: fn(&Value) -> &Value) -> Result<Vec<Value>> {
        let request = request.field("per_page", PAGE.to_string());
        let mut all = Vec::new();
        for number in 1_u32.. {
            let page = match number {
                1 => request.clone(),
                n => request.clone().field("page", n.to_string()),
            };
            let answer = self.get(page).await?;
            let found = items(list(&answer));
            all.extend_from_slice(found);
            if found.len() < PAGE {
                break;
            }
        }
        Ok(all)
    }

    /// Every node of a GraphQL list, page after page, from the cursor `after` or
    /// from the start. `query` takes the cursor as `$after`, and `list` finds
    /// the list in an answer.
    async fn every_node(
        &self,
        query: Request,
        mut after: Option<String>,
        list: fn(&Value) -> &Value,
    ) -> Result<Vec<Value>> {
        let mut all = Vec::new();
        loop {
            let page = match after {
                Some(cursor) => query.clone().field("after", cursor),
                None => query.clone(),
            };
            let answer = self.send(page).await?;
            let found = list(&answer);
            all.extend_from_slice(items(&found["nodes"]));
            after = next_page(found)?;
            if after.is_none() {
                return Ok(all);
            }
        }
    }

    /// Line-comment threads, reusing the last read while the pull request has
    /// not changed: GraphQL has no ETag, so an idle poll would pay full cost
    /// otherwise. The gate keys on `updated_at`, the head sha and the
    /// line-comment count, and expires after `thread_refresh`; it only ever
    /// reuses the GraphQL result, never a REST call, so a comment, a review, a
    /// failing check or a conflict is still seen on the next tick. The entry is
    /// recorded only after the query succeeds, so a failed query leaves the
    /// gate as it was.
    ///
    /// The `review_comments` count catches a line-comment reply that GitHub
    /// does not always reflect in `updated_at`; the `thread_refresh` ceiling
    /// still bounds anything neither signal moves, such as a person resolving a
    /// thread (which leaves both unchanged).
    async fn review_threads_cached(&self, repo: &str, pr: &PullRequest) -> Result<Vec<Feedback>> {
        let key = (repo.to_owned(), pr.number);
        let reuse = lock(&self.threads).get(&key).and_then(|gate| {
            let fresh = gate.updated_at == pr.updated_at
                && gate.head_sha == pr.head_sha
                && gate.review_comments == pr.review_comments
                && gate.fetched_at.elapsed() < self.thread_refresh;
            fresh.then(|| gate.threads.clone())
        });
        if let Some(threads) = reuse {
            return Ok(threads);
        }
        let threads = self.review_threads(repo, pr.number).await?;
        if !pr.open {
            // Read once more at its end, and never again: nothing to keep.
            return Ok(threads);
        }
        lock(&self.threads).insert(
            key,
            ThreadGate {
                updated_at: pr.updated_at.clone(),
                head_sha: pr.head_sha.clone(),
                review_comments: pr.review_comments,
                fetched_at: Instant::now(),
                threads: threads.clone(),
            },
        );
        Ok(threads)
    }

    async fn review_list(&self, repo: &str, pr: u64) -> Result<Vec<Value>> {
        let list = Request::get(format!("repos/{repo}/pulls/{pr}/reviews"));
        self.every(list, |page| page).await
    }

    /// Line-comment threads, read through GraphQL so one round trip gives both
    /// the comment data and the `PRRT_` thread node id that
    /// `resolveReviewThread` needs. `handled_feedback` drops comments already
    /// answered, so resolved threads need not be filtered here.
    /// One query covers 100 threads with up to 100 comments each. A longer list
    /// takes one more for every 100 threads, and a longer thread one more for
    /// every 100 of its comments.
    async fn review_threads(&self, repo: &str, pr: u64) -> Result<Vec<Feedback>> {
        let (owner, name) = repo.split_once('/').context("repo is not owner/name")?;
        let query = Request::graphql(&format!("{REVIEW_THREADS_QUERY}{COMMENTS_PAGE}"))
            .field("owner", owner)
            .field("name", name)
            .field("number", pr);
        let threads = self
            .every_node(query, None, |answer| {
                &answer["data"]["repository"]["pullRequest"]["reviewThreads"]
            })
            .await?;
        let mut found = Vec::new();
        for thread in &threads {
            let mut comments = items(&thread["comments"]["nodes"]).to_vec();
            if let Some(after) = next_page(&thread["comments"])? {
                let query = Request::graphql(&format!("{THREAD_COMMENTS_QUERY}{COMMENTS_PAGE}"))
                    .field("thread", text(&thread["id"]));
                let later = self
                    .every_node(
                        query,
                        Some(after),
                        |answer| &answer["data"]["node"]["comments"],
                    )
                    .await?;
                comments.extend(later);
            }
            found.extend(thread_feedback(thread, &comments));
        }
        Ok(found)
    }

    async fn failed_checks(&self, repo: &str, sha: &str) -> Result<Vec<Feedback>> {
        if sha.is_empty() {
            return Ok(Vec::new());
        }
        let request = Request::get(format!("repos/{repo}/commits/{sha}/check-runs"));
        let runs = self.every(request, |page| &page["check_runs"]).await?;
        Ok(runs
            .iter()
            .filter(|r| matches!(r["conclusion"].as_str(), Some("failure" | "timed_out")))
            .map(|r| Feedback {
                ci_run: actions_run(&self.web, repo, &text(&r["details_url"])),
                ..check_feedback(sha, r)
            })
            .collect())
    }
}

/// What starts a run that builds a branch itself. A run for a pull request can
/// name the same branch: a fork's `main` is called so too.
const BUILD_EVENTS: [&str; 3] = ["push", "schedule", "workflow_dispatch"];

fn to_run(raw: &Value) -> CiRun {
    CiRun {
        status: match raw["status"].as_str() {
            Some("completed") => CiStatus::Completed,
            Some("queued" | "in_progress" | "pending" | "requested") => CiStatus::Running,
            _ => CiStatus::Held,
        },
        attempt: raw["run_attempt"].as_u64().unwrap_or(1),
    }
}

/// Whether a run or a job of one ended without doing its work.
fn has_failed(raw: &Value) -> bool {
    matches!(
        raw["conclusion"].as_str(),
        Some("failure" | "timed_out" | "startup_failure")
    )
}

/// `None` for a run that says nothing about the branch, such as a cancelled one.
fn to_build(raw: &Value) -> Option<Build> {
    let run = to_run(raw);
    let result = if run.status != CiStatus::Completed {
        BuildResult::Open
    } else if raw["conclusion"] == "success" {
        BuildResult::Passed
    } else if has_failed(raw) {
        BuildResult::Failed
    } else {
        return None;
    };
    Some(Build {
        workflow: raw["workflow_id"].as_u64()?,
        name: text(&raw["name"]),
        id: raw["id"].as_u64()?,
        run,
        result,
        commit: text(&raw["head_sha"]),
        url: text(&raw["html_url"]),
        created_at: text(&raw["created_at"]),
    })
}

/// The GitHub Actions run of `repo` behind a check, from the address of its
/// job: `<web>/<repo>/actions/runs/<id>/job/<id>`. Another app's check links
/// elsewhere.
fn actions_run(web: &str, repo: &str, details_url: &str) -> Option<u64> {
    let runs = format!("{web}/{repo}/actions/runs/");
    let start = details_url.get(..runs.len())?;
    if !start.eq_ignore_ascii_case(&runs) {
        return None;
    }
    details_url[runs.len()..].split('/').next()?.parse().ok()
}

/// A failing check run as feedback for the agent to act on.
fn check_feedback(sha: &str, r: &Value) -> Feedback {
    Feedback {
        id: format!("check-{}-{sha}", r["id"]),
        kind: FeedbackKind::FailedCheck,
        author: "ci".into(),
        author_is_bot: false,
        body: format!(
            "Check '{}' failed: {}\n{}",
            text(&r["name"]),
            text(&r["output"]["title"]),
            text(&r["output"]["summary"])
        ),
        path: None,
        line: None,
        node_id: None,
        thread_node_id: None,
        outdated: None,
        thread_root: None,
        thread_resolved: false,
        on_pr: None,
        ci_run: None,
        review: None,
        url: r["html_url"].as_str().map(str::to_owned),
        written_at: None,
    }
}

#[cfg(test)]
mod tests;
