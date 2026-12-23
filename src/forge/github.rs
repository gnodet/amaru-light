//! GitHub through the `gh` CLI, authenticated by the `GH_TOKEN` of the bot.

use super::{
    Feedback, FeedbackKind, Forge, ForkError, Issue, IssueComment, NewPullRequest, NotAnIssue,
    PullRequest, Reaction, RefKind, ResolvedRef, Selector, Target, TicketSource, body_closes,
    body_dependencies, pr_addresses,
};
use crate::process;
use crate::scheduler::lock;
use crate::ticket::IssueRef;
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How many conditional-GET responses the ETag cache keeps, and the total size
/// of the bodies it holds, before it evicts the least recently used one. A
/// long-running daemon must stay flat in both: per-commit check-run URLs would
/// grow the entry count without bound, and a handful of large bodies (a check
/// run's output summary runs to tens of KB, an intake page carries 100 issue
/// bodies) would grow memory even under the entry cap. Whichever limit a store
/// crosses first triggers eviction.
const CACHE_CAP: usize = 1000;
const CACHE_BYTES: usize = 8 * 1024 * 1024;

/// How long the review-threads gate trusts a stored result before it queries
/// again, even when the pull request looks unchanged. Ten minutes bounds how
/// long any change the `updated_at`/head gate might miss can go unseen.
const THREAD_REFRESH: Duration = Duration::from_secs(600);

/// Talks to GitHub with `gh api`.
#[derive(Clone, Debug)]
pub struct GitHub {
    program: String,
    timeout: Duration,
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
}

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

/// One cached response: the raw JSON text as `gh` returned it, parsed only on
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
    /// even if a concurrent `store` evicts this entry while `gh` runs.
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
        blocked_by: Vec::new(),
    })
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
        maintainer_can_modify: raw["maintainer_can_modify"] == true,
        mergeable: raw["mergeable"].as_bool(),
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
        thread_resolved: false,
        on_pr: None,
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
        thread_resolved: resolved,
        on_pr: None,
    }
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

/// The `reviewThreads` query. Values go through GraphQL variables rather than
/// being spliced into the text; `state` and `__typename` let the daemon skip
/// the viewer's unsubmitted comments and restore a bot's `[bot]` suffix.
const REVIEW_THREADS_QUERY: &str = "query=query($owner: String!, $name: String!, $number: Int!) \
    { repository(owner: $owner, name: $name) { pullRequest(number: $number) \
    { reviewThreads(first: 100) { nodes { id isResolved comments(first: 100) \
    { nodes { databaseId id body path line state author { __typename login } } } } } } } }";

/// The feedback of one review thread: every comment, skipping only the
/// viewer's unsubmitted (`PENDING`) ones, which REST never returned.
///
/// Resolved threads are kept, not dropped: a reviewer may add a follow-up to
/// a thread while the agent works, and that comment can land before the
/// thread is resolved. `handled_feedback` (keyed on each comment's id) drops
/// the ones already answered, exactly as it did when the list came from REST,
/// so resolving a thread only signals that its feedback was addressed. Each
/// comment carries its thread's `isResolved`, which `review.resolve_threads`
/// uses to stop offering a skipped comment once a person resolves its thread.
fn thread_feedback(thread: &Value) -> Vec<Feedback> {
    let thread_id = thread["id"].as_str();
    let resolved = thread["isResolved"] == true;
    items(&thread["comments"]["nodes"])
        .iter()
        .filter(|c| c["state"] != "PENDING")
        .map(|c| line_feedback(thread_id, resolved, c))
        .collect()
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
        "{fork} exists but is {what}, not a fork of {upstream}; delete or rename it, or set `fork` to the bot's fork of {upstream}"
    ))
    .into())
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

/// Whether a `gh api` error says the branch to delete is not there: GitHub
/// answers 422 "Reference does not exist". A 404 is not taken for that: GitHub
/// also answers it to a token that may not see the repository.
fn is_missing_ref(error: &str) -> bool {
    error.contains("Reference does not exist")
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// The HTTP status code from the first line of `gh api --include` output, for
/// example `304` from `HTTP/2.0 304 Not Modified`. `gh` prints only the final
/// response's headers, so there is a single status line to read.
fn status_code(output: &str) -> Option<u16> {
    let mut parts = output.lines().next()?.split_whitespace();
    if !parts.next()?.starts_with("HTTP/") {
        return None;
    }
    parts.next()?.parse().ok()
}

/// Split `gh api --include` output into its `ETag` header, if any, and the
/// body after the blank line that ends the headers. `gh` ends each header with
/// `\r\n`, but `process::run`'s line reader and `str::lines` both strip the
/// trailing `\r`, so lines here carry none.
fn split_headers(output: &str) -> (Option<String>, String) {
    let mut etag = None;
    let mut lines = output.lines();
    for line in lines.by_ref() {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("etag")
        {
            etag = Some(value.trim().to_owned());
        }
    }
    (etag, lines.collect::<Vec<_>>().join("\n"))
}

/// The error for a `gh api` call that neither returned a 2xx nor a 304: `gh`'s
/// own stderr, or its exit when stderr is empty.
fn gh_failed(key: &str, output: &process::Output) -> anyhow::Error {
    let stderr = output.stderr.trim();
    let detail = if stderr.is_empty() {
        format!("{:?}", output.exit)
    } else {
        stderr.to_owned()
    };
    anyhow::anyhow!("gh api {key} failed: {detail}")
}

impl GitHub {
    pub fn new(program: String) -> Self {
        Self {
            program,
            timeout: Duration::from_secs(120),
            fork_wait: Duration::from_secs(300),
            fork_poll: Duration::from_secs(5),
            pull_requests: false,
            web: "https://github.com".into(),
            thread_refresh: THREAD_REFRESH,
            cache: Arc::default(),
            threads: Arc::default(),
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

    /// A repository, or `None` when GitHub says it does not exist.
    async fn repository(&self, repo: &str) -> Result<Option<Value>> {
        match self.api(&[&format!("repos/{repo}")]).await {
            Ok(value) => Ok(Some(value)),
            Err(e) if format!("{e:#}").contains("HTTP 404") => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Fork `upstream` as `fork`: into the bot's account, or into the
    /// organization that owns `fork`.
    async fn create_fork(&self, upstream: &str, fork: &str) -> Result<()> {
        let (owner, name) = fork.split_once('/').context("fork is not owner/name")?;
        let me = self.api(&["user"]).await?;
        let login = text(&me["login"]);
        let path = format!("repos/{upstream}/forks");
        let name_field = format!("name={name}");
        let org_field = format!("organization={owner}");
        let mut args = vec!["-X", "POST", path.as_str(), "-f", name_field.as_str()];
        if !owner.eq_ignore_ascii_case(&login) {
            args.extend(["-f", org_field.as_str()]);
        }
        let created = self
            .api(&args)
            .await
            .with_context(|| format!("cannot create the fork {fork} of {upstream}"))?;
        // GitHub answers with the fork the account already has, under its
        // own name, instead of making a second one.
        let full_name = text(&created["full_name"]);
        if !full_name.eq_ignore_ascii_case(fork) {
            return Err(ForkError(format!(
                "GitHub made or kept the fork of {upstream} as {full_name}, not {fork}; set `fork: {full_name}` in the project file"
            ))
            .into());
        }
        Ok(())
    }

    /// Wait until GitHub serves a fork it is still creating.
    async fn wait_for_fork(&self, fork: &str) -> Result<Value> {
        let start = tokio::time::Instant::now();
        loop {
            if let Some(repo) = self.repository(fork).await? {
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

    async fn api(&self, args: &[&str]) -> Result<Value> {
        let mut full = vec!["api"];
        full.extend_from_slice(args);
        let out =
            process::capture(&self.program, &full, &std::env::temp_dir(), self.timeout).await?;
        if out.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&out).context("gh api returned invalid JSON")
    }

    /// Run `gh` capturing stdout and the tail of stderr, without failing on a
    /// non-zero exit: `get` reads a 304 from the response itself, which `gh`
    /// reports with exit status 1.
    async fn run_raw(&self, args: &[&str]) -> Result<(process::Output, String)> {
        let spec = process::Spec {
            program: self.program.clone(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: std::env::temp_dir(),
            timeout: self.timeout,
            ..process::Spec::default()
        };
        let mut stdout = String::new();
        let output = process::run(&spec, None, &mut |line| {
            stdout.push_str(line);
            stdout.push('\n');
        })
        .await?;
        Ok((output, stdout))
    }

    /// A GET through `gh api --include`, cached by ETag. Sends
    /// `If-None-Match` when the argument list is already cached; on a 304 it
    /// returns the cached body, on a 200 it stores the new ETag and body. A
    /// 304 on an authenticated request does not count against GitHub's
    /// primary rate limit, so an idle poll is almost free.
    ///
    /// Writes, GraphQL and `repository()` keep using [`Self::api`]: the fork
    /// wait loop needs a fresh answer, not a cached one.
    async fn get(&self, args: &[&str]) -> Result<Value> {
        let key = args.join(" ");
        // Take the ETag and its body together, up front: a 304 returns this
        // body whatever the cache holds by the time `gh` comes back, so a
        // concurrent `store` that evicted the entry cannot turn a 304 into an
        // error.
        let cached = lock(&self.cache).peek(&key);
        let mut full = vec!["api".to_owned(), "--include".to_owned()];
        full.extend(args.iter().map(|a| (*a).to_owned()));
        if let Some((etag, _)) = &cached {
            full.push("-H".to_owned());
            full.push(format!("If-None-Match: {etag}"));
        }
        let argv: Vec<&str> = full.iter().map(String::as_str).collect();
        let (output, stdout) = self.run_raw(&argv).await?;
        self.interpret(key, cached, &output, &stdout)
    }

    /// Turn a `gh api --include` result into a value, updating the cache: a 304
    /// parses and returns the body text captured before the request (an error
    /// when none was cached) and re-stores it to keep the entry warm, a 2xx
    /// stores the fresh ETag and body text, and anything else surfaces `gh`'s
    /// own error.
    fn interpret(
        &self,
        key: String,
        cached: Option<(String, String)>,
        output: &process::Output,
        stdout: &str,
    ) -> Result<Value> {
        match status_code(stdout) {
            Some(304) => {
                let (etag, body) = cached.with_context(|| {
                    format!("gh api {key}: 304 Not Modified but the cache has no body")
                })?;
                // Parse the cached text on the hit; it was validated when it was
                // stored, so this does not reject a response the cache accepted.
                let value: Value = serde_json::from_str(&body)
                    .context("a cached gh api response is not valid JSON")?;
                // Re-store so a long-lived, frequently-revalidated entry is not
                // the one a later `store` evicts.
                lock(&self.cache).store(key, etag, body);
                Ok(value)
            }
            // A 2xx only when `gh` exited 0. GitHub prints the status line and
            // headers before the body, so a connection dropped (or a timeout
            // fired) after the headers leaves a 200 status line with no body and
            // a non-zero exit. Caching that as `null` would serve it on every
            // later 304, hiding a failing check or a blocker until the resource
            // changes; so it must surface as an error instead, exactly as
            // `api()` (through `process::capture`) did before this cache.
            Some(code) if (200..300).contains(&code) && output.success() => {
                let (etag, body) = split_headers(stdout);
                // A successful GET through `get` always returns JSON (an object
                // or an array); an empty body is a truncated response, never a
                // real answer, so it is never cached.
                if body.trim().is_empty() {
                    bail!("gh api {key}: {code} with an empty body");
                }
                let value: Value =
                    serde_json::from_str(&body).context("gh api returned invalid JSON")?;
                if let Some(etag) = etag {
                    lock(&self.cache).store(key, etag, body);
                }
                Ok(value)
            }
            _ => Err(gh_failed(&key, output)),
        }
    }

    async fn list_issues(&self, repo: &str, filter: &[&str]) -> Result<Vec<Value>> {
        let path = format!("repos/{repo}/issues");
        let mut args = vec![
            "-X",
            "GET",
            path.as_str(),
            "-f",
            "state=open",
            "-f",
            "per_page=100",
        ];
        args.extend_from_slice(filter);
        Ok(items(&self.get(&args).await?).to_vec())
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
        let linked = match self.get(&[path.as_str()]).await {
            Ok(value) => value,
            Err(e) if format!("{e:#}").contains("HTTP 404") => Value::Null,
            Err(e) => return Err(e),
        };
        let mut open: Vec<u64> = items(&linked)
            .iter()
            .filter(|i| i["state"] == "open")
            .filter_map(|i| i["number"].as_u64())
            .collect();
        for number in body_dependencies(&issue.body) {
            if !open.contains(&number) && self.raw_issue(repo, number).await?["state"] == "open" {
                open.push(number);
            }
        }
        Ok(open)
    }

    async fn raw_issue(&self, repo: &str, number: u64) -> Result<Value> {
        self.get(&[&format!("repos/{repo}/issues/{number}")]).await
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
        let path = format!("repos/{repo}/milestones");
        let list = self
            .api(&["-X", "GET", &path, "-f", "state=open", "-f", "per_page=100"])
            .await?;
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
            raw.extend(
                self.list_issues(repo, &["-f", &format!("labels={label}")])
                    .await?,
            );
        }
        if let Some(login) = &selector.assignee {
            raw.extend(
                self.list_issues(repo, &["-f", &format!("assignee={login}")])
                    .await?,
            );
        }
        self.complete(repo, raw).await
    }

    async fn milestone(&self, repo: &str, milestone: &str) -> Result<Vec<Issue>> {
        let number = self.milestone_number(repo, milestone).await?;
        let raw = self
            .list_issues(repo, &["-f", &format!("milestone={number}")])
            .await?;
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
            body_closes(&text(&raw["body"]))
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
        self.api(&[&path, "-f", &format!("body={body}")]).await?;
        Ok(())
    }

    async fn add_label(&self, repo: &str, number: u64, label: &str) -> Result<()> {
        let path = format!("repos/{repo}/issues/{number}/labels");
        self.api(&[&path, "-f", &format!("labels[]={label}")])
            .await?;
        Ok(())
    }

    async fn remove_label(&self, repo: &str, number: u64, label: &str) -> Result<()> {
        let path = format!("repos/{repo}/issues/{number}/labels/{}", encode(label));
        match self.api(&["-X", "DELETE", &path]).await {
            Ok(_) => Ok(()),
            // Removing a label that is not there is not an error for the daemon.
            Err(e) if format!("{e:#}").contains("HTTP 404") => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn all_comments(&self, repo: &str, number: u64) -> Result<Vec<IssueComment>> {
        let path = format!("repos/{repo}/issues/{number}/comments");
        let args = ["-X", "GET", path.as_str(), "-f", "per_page=100"];
        Ok(items(&self.api(&args).await?)
            .iter()
            .map(|c| IssueComment {
                id: c["id"].to_string(),
                author: text(&c["user"]["login"]),
                body: text(&c["body"]),
                created_at: text(&c["created_at"]),
            })
            .collect())
    }

    async fn comments_since(
        &self,
        repo: &str,
        number: u64,
        since: &str,
    ) -> Result<Vec<IssueComment>> {
        let path = format!("repos/{repo}/issues/{number}/comments");
        let since = format!("since={since}");
        let args = [
            "-X",
            "GET",
            path.as_str(),
            "-f",
            since.as_str(),
            "-f",
            "per_page=100",
        ];
        Ok(items(&self.api(&args).await?)
            .iter()
            .map(|c| IssueComment {
                id: c["id"].to_string(),
                author: text(&c["user"]["login"]),
                body: text(&c["body"]),
                created_at: text(&c["created_at"]),
            })
            .collect())
    }

    async fn create_issue(&self, repo: &str, title: &str, body: &str) -> Result<Issue> {
        let path = format!("repos/{repo}/issues");
        let (title, body) = (format!("title={title}"), format!("body={body}"));
        let raw = self
            .api(&["-X", "POST", &path, "-f", &title, "-f", &body])
            .await
            .with_context(|| format!("cannot open an issue on {repo}"))?;
        to_issue(&raw, true).with_context(|| format!("GitHub answered no issue number on {repo}"))
    }

    async fn close_issue(&self, repo: &str, number: u64, comment: &str) -> Result<()> {
        self.comment(repo, number, comment).await?;
        let path = format!("repos/{repo}/issues/{number}");
        let args = [
            "-X",
            "PATCH",
            path.as_str(),
            "-f",
            "state=closed",
            "-f",
            "state_reason=completed",
        ];
        self.api(&args).await?;
        Ok(())
    }

    async fn find_issue(&self, repo: &str, marker: &str) -> Result<Option<Issue>> {
        let query = format!("q=repo:{repo} is:issue is:open in:body \"{marker}\"");
        let result = self
            .api(&["-X", "GET", "search/issues", "-f", &query])
            .await?;
        // The search matches words, not the exact text: keep only an issue
        // whose body really holds the marker.
        Ok(items(&result["items"])
            .iter()
            .filter_map(|raw| to_issue(raw, false))
            .find(|i| i.open && i.body.contains(marker)))
    }
}

#[async_trait]
impl Forge for GitHub {
    // `can_push` keeps the trait's default, through `repo_access`: a
    // repository the token cannot see (a private fork) is one it cannot
    // push to.
    async fn repo_access(&self, repo: &str) -> Result<Option<bool>> {
        Ok(self
            .repository(repo)
            .await?
            .map(|v| v["permissions"]["push"].as_bool().unwrap_or(false)))
    }

    async fn login(&self) -> Result<String> {
        let me = self.api(&["user"]).await?;
        let login = text(&me["login"]);
        anyhow::ensure!(!login.is_empty(), "gh api user gave no login");
        Ok(login)
    }

    async fn ensure_fork(&self, target: &Target) -> Result<()> {
        let Some(fork) = &target.fork else {
            return Ok(());
        };
        let repo = match self.repository(fork).await? {
            Some(repo) => repo,
            None => {
                crate::scheduler::log(&format!("creating the fork {fork} of {}", target.upstream));
                self.create_fork(&target.upstream, fork).await?;
                self.wait_for_fork(fork).await?
            }
        };
        check_fork(&repo, fork, &target.upstream)
    }

    async fn find_pr(&self, target: &Target, branch: &str) -> Result<Option<PullRequest>> {
        let path = format!("repos/{}/pulls", target.upstream);
        let head = format!("head={}", target.head(branch));
        let list = self
            .api(&["-X", "GET", &path, "-f", &head, "-f", "state=all"])
            .await?;
        items(&list).first().map(to_pr).transpose()
    }

    async fn open_pr(&self, target: &Target, pr: &NewPullRequest) -> Result<PullRequest> {
        let path = format!("repos/{}/pulls", target.upstream);
        let fields = [
            format!("title={}", pr.title),
            format!("head={}", target.head(&pr.branch)),
            format!("base={}", pr.base),
            format!("body={}", pr.body),
        ];
        let mut args = vec![path.as_str()];
        for field in &fields {
            args.extend(["-f", field.as_str()]);
        }
        to_pr(&self.api(&args).await?)
    }

    async fn pr(&self, repo: &str, number: u64) -> Result<PullRequest> {
        let pr = to_pr(&self.get(&[&format!("repos/{repo}/pulls/{number}")]).await?)?;
        // Once a pull request is closed or merged it is no longer polled, so
        // drop its review-threads gate entry: the map then holds only the open
        // pull requests still being watched, and a long-running daemon stays
        // flat instead of keeping one entry per pull request it ever saw.
        if !pr.open {
            lock(&self.threads).remove(&(repo.to_owned(), number));
        }
        Ok(pr)
    }

    async fn feedback(&self, repo: &str, pr: &PullRequest) -> Result<Vec<Feedback>> {
        let n = pr.number;
        let mut found = self.reviews(repo, n).await?;
        found.extend(self.review_threads_cached(repo, pr).await?);
        for c in self
            .list(&format!("repos/{repo}/issues/{n}/comments"))
            .await?
        {
            found.push(feedback(
                format!("comment-{}", c["id"]),
                FeedbackKind::Comment,
                &c,
            ));
        }
        found.extend(self.failed_checks(repo, &pr.head_sha).await?);
        Ok(found)
    }

    async fn reply(&self, repo: &str, pr: u64, to: &Feedback, body: &str) -> Result<()> {
        let body = format!("body={body}");
        if let (FeedbackKind::LineComment, Some(id)) = (to.kind, to.id.strip_prefix("line-")) {
            let path = format!("repos/{repo}/pulls/{pr}/comments/{id}/replies");
            self.api(&[&path, "-f", &body]).await?;
        } else {
            let path = format!("repos/{repo}/issues/{pr}/comments");
            self.api(&[&path, "-f", &body]).await?;
        }
        Ok(())
    }

    async fn comment_on_pr(&self, repo: &str, pr: u64, body: &str) -> Result<()> {
        // GitHub takes a pull request's comments as those of the issue with
        // its number, in its own repository.
        TicketSource::comment(self, repo, pr, body).await
    }

    async fn resolve_thread(&self, thread_node_id: &str) -> Result<()> {
        let query = "query=mutation($threadId: ID!) \
            { resolveReviewThread(input: {threadId: $threadId}) { thread { id isResolved } } }";
        self.api(&[
            "graphql",
            "-f",
            query,
            "-f",
            &format!("threadId={thread_node_id}"),
        ])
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
            "query=mutation($id: ID!) {{ addReaction(input: {{subjectId: $id, content: {content}}}) {{ reaction {{ content }} }} }}"
        );
        self.api(&["graphql", "-f", &query, "-f", &format!("id={id}")])
            .await?;
        Ok(())
    }

    async fn request_review(&self, repo: &str, pr: u64, reviewers: &[String]) -> Result<()> {
        if reviewers.is_empty() {
            return Ok(());
        }
        let path = format!("repos/{repo}/pulls/{pr}/requested_reviewers");
        let fields: Vec<String> = reviewers
            .iter()
            .map(|login| format!("reviewers[]={login}"))
            .collect();
        let mut args = vec!["-X", "POST", path.as_str()];
        for field in &fields {
            args.extend(["-f", field.as_str()]);
        }
        self.api(&args).await?;
        Ok(())
    }

    async fn retarget_pr(&self, repo: &str, pr_number: u64, new_base: &str) -> Result<()> {
        let path = format!("repos/{repo}/pulls/{pr_number}");
        let base = format!("base={new_base}");
        self.api(&["-X", "PATCH", &path, "-f", &base]).await?;
        Ok(())
    }

    async fn branch_head(&self, repo: &str, branch: &str) -> Result<Option<String>> {
        let path = format!("repos/{repo}/git/ref/heads/{branch}");
        match self.api(&[&path]).await {
            Ok(found) => Ok(Some(text(&found["object"]["sha"])).filter(|s| !s.is_empty())),
            Err(e) if format!("{e:#}").contains("HTTP 404") => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn delete_branch(&self, repo: &str, branch: &str) -> Result<bool> {
        let path = format!("repos/{repo}/git/refs/heads/{branch}");
        match self.api(&["-X", "DELETE", &path]).await {
            Ok(_) => Ok(true),
            Err(e) if is_missing_ref(&format!("{e:#}")) => Ok(false),
            Err(e) => Err(e),
        }
    }

    async fn prs_for_issue(&self, repo: &str, issue: &IssueRef) -> Result<Vec<PullRequest>> {
        let query = search_query(repo, issue);
        let result = self
            .api(&["-X", "GET", "search/issues", "-f", &query])
            .await?;
        let mut prs = Vec::new();
        for item in items(&result["items"]) {
            let title = text(&item["title"]);
            let body = text(&item["body"]);
            if pr_addresses(&title, &body, repo, issue, &self.web) {
                let number = item["number"].as_u64().unwrap_or(0);
                if number > 0 {
                    let raw = self.api(&[&format!("repos/{repo}/pulls/{number}")]).await?;
                    // A pull request GitHub describes oddly is left out;
                    // the others can still be used.
                    match to_pr(&raw) {
                        Ok(pr) => prs.push(pr),
                        Err(e) => crate::scheduler::log(&format!(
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
            .get(&[&format!("repos/{repo}/issues/{pr_number}/labels")])
            .await?;
        Ok(items(&result)
            .iter()
            .filter_map(|l| l["name"].as_str().map(str::to_owned))
            .collect())
    }

    async fn close_pr(&self, repo: &str, number: u64, comment: &str) -> Result<()> {
        self.comment(repo, number, comment).await?;
        let path = format!("repos/{repo}/pulls/{number}");
        self.api(&["-X", "PATCH", &path, "-f", "state=closed"])
            .await?;
        Ok(())
    }

    async fn sync_fork(&self, fork: &str, branch: &str) -> Result<()> {
        let path = format!("repos/{fork}/merge-upstream");
        let field = format!("branch={branch}");
        match self.api(&["-X", "POST", &path, "-f", &field]).await {
            // A fork branch with its own commits that merges cleanly gets a
            // merge commit: it is no longer upstream's branch.
            Ok(answer) if answer["merge_type"] == "merge" => {
                Err(super::fork_diverged(fork, branch, true))
            }
            Ok(_) => Ok(()),
            // GitHub answers 409 when merging upstream into it conflicts.
            Err(e) if format!("{e:#}").contains("HTTP 409") => {
                Err(super::fork_diverged(fork, branch, false))
            }
            Err(e) => Err(e),
        }
    }

    async fn issues_enabled(&self, repo: &str) -> Result<bool> {
        let found = self
            .repository(repo)
            .await?
            .with_context(|| format!("{repo} does not exist or the token cannot see it"))?;
        found["has_issues"]
            .as_bool()
            .with_context(|| format!("GitHub did not say whether {repo} has issues"))
    }
}

/// The GitHub code search that finds candidate pull requests for an issue: by
/// its number for a GitHub or `tickets_from` issue, by its key (in the title or
/// the body) for a Jira issue. [`pr_addresses`] then matches each candidate
/// precisely.
fn search_query(repo: &str, issue: &IssueRef) -> String {
    match issue {
        IssueRef::GitHub(n) => format!("q=repo:{repo} type:pr is:open {n} in:body"),
        IssueRef::External { number, .. } | IssueRef::Fork { number, .. } => {
            format!("q=repo:{repo} type:pr is:open {number} in:body")
        }
        IssueRef::Jira(key) => format!("q=repo:{repo} type:pr is:open {key} in:title,body"),
    }
}

impl GitHub {
    async fn list(&self, path: &str) -> Result<Vec<Value>> {
        let value = self.get(&[&format!("{path}?per_page=100")]).await?;
        Ok(items(&value).to_vec())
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

    /// Reviews that carry feedback: a body, or "changes requested".
    async fn reviews(&self, repo: &str, pr: u64) -> Result<Vec<Feedback>> {
        let reviews = self
            .list(&format!("repos/{repo}/pulls/{pr}/reviews"))
            .await?;
        Ok(reviews
            .iter()
            .filter(|r| r["state"] == "CHANGES_REQUESTED" || !text(&r["body"]).trim().is_empty())
            .map(|r| feedback(format!("review-{}", r["id"]), FeedbackKind::Review, r))
            .collect())
    }

    /// Line-comment threads, read through GraphQL so one round trip gives both
    /// the comment data and the `PRRT_` thread node id that
    /// `resolveReviewThread` needs. `handled_feedback` drops comments already
    /// answered, so resolved threads need not be filtered here.
    /// `reviewThreads(first: 100)` covers all but the largest pull requests.
    async fn review_threads(&self, repo: &str, pr: u64) -> Result<Vec<Feedback>> {
        let (owner, name) = repo.split_once('/').context("repo is not owner/name")?;
        let value = self
            .api(&[
                "graphql",
                "-f",
                REVIEW_THREADS_QUERY,
                "-f",
                &format!("owner={owner}"),
                "-f",
                &format!("name={name}"),
                "-F",
                &format!("number={pr}"),
            ])
            .await?;
        let threads = &value["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"];
        Ok(items(threads).iter().flat_map(thread_feedback).collect())
    }

    async fn failed_checks(&self, repo: &str, sha: &str) -> Result<Vec<Feedback>> {
        if sha.is_empty() {
            return Ok(Vec::new());
        }
        let runs = self
            .get(&[&format!(
                "repos/{repo}/commits/{sha}/check-runs?per_page=100"
            )])
            .await?;
        Ok(items(&runs["check_runs"])
            .iter()
            .filter(|r| matches!(r["conclusion"].as_str(), Some("failure" | "timed_out")))
            .map(|r| check_feedback(sha, r))
            .collect())
    }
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
        thread_resolved: false,
        on_pr: None,
    }
}

#[cfg(test)]
mod tests;
