//! GitHub's API as the rest of the daemon needs it, and what carries it.
//!
//! [`GitHubApi`] takes a request and gives back the answer or a typed
//! [`Refused`]; [`super::GitHub`] builds the requests and reads the answers.
//! [`GhCli`] is the one implementation: everything about the `gh` command,
//! its flags and its output, stays in this file.

use amaru_support::process::{self, Exit, OutOfTime, Unreachable, says_no_connection};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde_json::Value;
use std::{collections::BTreeMap, fmt, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Patch,
    Delete,
}

impl Method {
    const fn name(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

/// One call of the API.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub method: Method,
    /// The path under the API's root, such as `repos/me/app/pulls/1`.
    pub path: String,
    /// The query of a GET, else the body: text, numbers, lists of text
    /// and lists of objects.
    pub fields: Vec<(&'static str, Value)>,
    /// Ask for the answer's `ETag`, to make the next request conditional.
    pub cached: bool,
    /// The `ETag` of the answer already held: GitHub then says when it still
    /// holds, which does not count against the rate limit.
    pub etag: Option<String>,
    /// The answer is plain text rather than JSON, and may have colours in it.
    pub plain: bool,
}

impl Request {
    fn new(method: Method, path: impl Into<String>) -> Self {
        Self {
            method,
            path: path.into(),
            fields: Vec::new(),
            cached: false,
            etag: None,
            plain: false,
        }
    }

    pub fn get(path: impl Into<String>) -> Self {
        Self::new(Method::Get, path)
    }

    /// Read something that is plain text, such as the log of a CI job.
    pub fn text(path: impl Into<String>) -> Self {
        Self {
            plain: true,
            ..Self::get(path)
        }
    }

    pub fn post(path: impl Into<String>) -> Self {
        Self::new(Method::Post, path)
    }

    pub fn patch(path: impl Into<String>) -> Self {
        Self::new(Method::Patch, path)
    }

    pub fn delete(path: impl Into<String>) -> Self {
        Self::new(Method::Delete, path)
    }

    /// A GraphQL call. The fields added to it are the query's variables.
    pub fn graphql(query: &str) -> Self {
        Self::post("graphql").field("query", query)
    }

    #[must_use]
    pub fn field(mut self, name: &'static str, value: impl Into<Value>) -> Self {
        self.fields.push((name, value.into()));
        self
    }

    /// What tells this request from another in a cache.
    pub(super) fn key(&self) -> String {
        let mut key = self.path.clone();
        for (name, value) in &self.fields {
            key.push_str(&format!(" {name}={value}"));
        }
        key
    }
}

/// A successful answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The answer with the request's `ETag` still holds.
    NotModified,
    /// The body is JSON, or empty when GitHub has nothing to say. For a
    /// [`Request::text`] it is that text.
    Fresh { etag: Option<String>, body: String },
}

/// GitHub answered with an error status. Any other error of
/// [`GitHubApi::send`] means that no whole answer came, and an
/// [`Unreachable`] one that there was no connection to GitHub; [`OutOfTime`]
/// does not tell which of the two it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub status: u16,
    pub message: String,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refused {}

/// The refusal behind `error`, if GitHub answered at all.
fn refusal(error: &anyhow::Error) -> Option<&Refused> {
    error.chain().find_map(|e| e.downcast_ref())
}

/// Whether GitHub answered 404, there is no such thing or the token may not
/// see it, or 410, as for a deleted issue.
pub fn is_not_found(error: &anyhow::Error) -> bool {
    refusal(error).is_some_and(|r| matches!(r.status, 404 | 410))
}

/// Whether the request says nothing of what it asked for: there is no connection,
/// or GitHub takes no more requests for now. The same one works later.
pub fn is_no_answer(error: &anyhow::Error) -> bool {
    let limited = |r: &Refused| {
        r.status == 429 || (r.status == 403 && r.message.to_lowercase().contains("rate limit"))
    };
    process::is_unreachable(error) || refusal(error).is_some_and(limited)
}

/// Whether GitHub answered 409: the request conflicts with the repository's
/// state, as `merge-upstream` does when merging upstream conflicts.
pub(super) fn is_conflict(error: &anyhow::Error) -> bool {
    refusal(error).is_some_and(|r| r.status == 409)
}

/// Whether GitHub says the branch to delete is not there: it answers 422
/// "Reference does not exist". A 404 is not taken for that: GitHub also
/// answers it to a token that may not see the repository.
pub(super) fn is_missing_ref(error: &anyhow::Error) -> bool {
    refusal(error).is_some_and(|r| r.message.contains("Reference does not exist"))
}

/// Calls GitHub's API as the bot.
#[async_trait]
pub trait GitHubApi: Send + Sync + fmt::Debug {
    async fn send(&self, request: &Request) -> Result<Answer>;
}

/// GitHub's API through `gh api`, which finds the token and the instance in
/// its environment.
#[derive(Clone)]
pub struct GhCli {
    program: String,
    /// Variables for `gh`, over those of this process.
    env: BTreeMap<String, String>,
    /// The variable, or stored secret, whose token `gh` signs in with instead
    /// of the bot's: read at each call, so that a new one counts at once.
    token_from: Option<String>,
    timeout: Duration,
}

/// Its variables can hold a token.
impl fmt::Debug for GhCli {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GhCli")
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

impl GhCli {
    pub const fn new(program: String) -> Self {
        Self {
            program,
            env: BTreeMap::new(),
            token_from: None,
            timeout: Duration::from_secs(120),
        }
    }

    /// Sign in with the token in the variable or stored secret `name`, on every
    /// GitHub instance, instead of the bot's.
    #[must_use]
    pub fn signed_in_from(mut self, name: String) -> Self {
        self.token_from = Some(name);
        self
    }

    /// The variables `gh` gets: those given, and the token to sign in with.
    fn env(&self) -> Result<BTreeMap<String, String>> {
        let mut env = self.env.clone();
        if let Some(name) = &self.token_from {
            let token = process::env_var(name)
                .with_context(|| format!("{name}, the reviewing account's token, is not set"))?;
            // `gh` reads the second on GitHub Enterprise Server, the first elsewhere.
            for var in ["GH_TOKEN", "GH_ENTERPRISE_TOKEN"] {
                env.insert(var.to_owned(), token.clone());
            }
        }
        Ok(env)
    }

    /// Give `gh` these variables too, such as the token to sign in with.
    #[must_use]
    pub fn with_env(mut self, env: BTreeMap<String, String>) -> Self {
        self.env = env;
        self
    }

    /// Wait only this long for one answer.
    #[must_use]
    pub const fn within(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

/// The body of `request` as JSON, when it has a list of objects: `gh` can put
/// their fields together in another order than its arguments have.
fn input(request: &Request) -> Option<String> {
    let nested = |v: &Value| {
        v.as_array()
            .is_some_and(|all| all.iter().any(Value::is_object))
    };
    if request.method == Method::Get || !request.fields.iter().any(|(_, v)| nested(v)) {
        return None;
    }
    let fields = request.fields.iter();
    let body: serde_json::Map<_, _> = fields
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();
    Some(Value::Object(body).to_string())
}

/// Has `gh` 2.97 and newer print plain text with terminal escape sequences in it,
/// which they refuse otherwise. Older ones print it, and do not know the flag.
const ALLOW_ESCAPES: &str = "--allow-escape-sequences";
const UNKNOWN_ESCAPES: &str = "unknown flag: --allow-escape-sequences";

/// The arguments of `gh` for one request, whose [`input`] is its body if
/// `piped`.
fn args(request: &Request, piped: bool) -> Vec<String> {
    let mut args = vec!["api".to_owned()];
    if request.cached {
        args.push("--include".into());
    }
    if request.plain {
        args.push(ALLOW_ESCAPES.into());
    }
    // `gh` takes a request with fields for a POST unless told otherwise.
    if request.method != Method::Get || !request.fields.is_empty() {
        args.extend(["-X".into(), request.method.name().into()]);
    }
    args.push(request.path.clone());
    if piped {
        args.extend(["--input".into(), "-".into()]);
    }
    for (name, value) in request.fields.iter().filter(|_| !piped) {
        match value {
            Value::String(text) => args.extend(["-f".into(), format!("{name}={text}")]),
            Value::Array(all) => {
                for text in all.iter().filter_map(Value::as_str) {
                    args.extend(["-f".into(), format!("{name}[]={text}")]);
                }
            }
            // `-F` sends a number as one, not as text.
            other => args.extend(["-F".into(), format!("{name}={other}")]),
        }
    }
    if let Some(etag) = &request.etag {
        args.extend(["-H".into(), format!("If-None-Match: {etag}")]);
    }
    args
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

/// The status in what `gh` says of a refused call: `gh: Not Found (HTTP 404)`,
/// or `gh: HTTP 502` when GitHub gave no message. The message may take several
/// lines, and a hint may follow it.
fn told_status(stderr: &str) -> Option<u16> {
    stderr.lines().rev().find_map(|line| {
        let line = line.trim_end();
        let status = line.strip_prefix("gh: HTTP ").or_else(|| {
            let (_, status) = line.strip_suffix(')')?.rsplit_once("(HTTP ")?;
            Some(status)
        })?;
        status.parse().ok()
    })
}

/// Whether `gh` reports an answer of GitHub's, which it starts with `gh: `. A
/// GraphQL error has no status there: `gh: Could not resolve to a node ...`.
fn told_answer(stderr: &str) -> bool {
    stderr.lines().any(|line| line.starts_with("gh: "))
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

/// Read what `gh` did with `request`.
fn answer(request: &Request, output: &process::Output, stdout: String) -> Result<Answer> {
    let status = if request.cached {
        status_code(&stdout)
    } else {
        None
    };
    // `gh` reports a 304 with exit status 1.
    if status == Some(304) {
        return Ok(Answer::NotModified);
    }
    // GitHub prints the status line and headers before the body, so a
    // connection dropped (or a timeout fired) after the headers leaves a 200
    // status line with no body and a non-zero exit: an error, not an answer.
    if output.success() {
        let (etag, body) = if request.cached {
            split_headers(&stdout)
        } else {
            (None, stdout)
        };
        return Ok(Answer::Fresh { etag, body });
    }
    let stderr = output.stderr.trim();
    let detail = if stderr.is_empty() {
        format!("{:?}", output.exit)
    } else {
        stderr.to_owned()
    };
    let message = format!("gh api {} failed: {detail}", request.path);
    match status.or_else(|| told_status(stderr)) {
        Some(status) if status >= 400 => Err(Refused { status, message }.into()),
        _ if !told_answer(stderr) && says_no_connection(stderr) => Err(Unreachable(message).into()),
        // One request may be slow every time while GitHub answers the others.
        _ if output.exit == Exit::TimedOut => Err(OutOfTime(message).into()),
        _ => bail!("{message}"),
    }
}

#[async_trait]
impl GitHubApi for GhCli {
    async fn send(&self, request: &Request) -> Result<Answer> {
        let stdin = input(request);
        let mut spec = process::Spec {
            program: self.program.clone(),
            args: args(request, stdin.is_some()),
            stdin,
            env: self.env()?,
            cwd: std::env::temp_dir(),
            timeout: self.timeout,
            ..process::Spec::default()
        };
        let (mut output, mut stdout) = run(&spec).await?;
        // An older `gh` stops at the flag, before it sends anything.
        if request.plain && !output.success() && output.stderr.contains(UNKNOWN_ESCAPES) {
            spec.args.retain(|arg| arg != ALLOW_ESCAPES);
            (output, stdout) = run(&spec).await?;
        }
        answer(request, &output, stdout)
    }
}

/// What `gh` did, and what it printed.
async fn run(spec: &process::Spec) -> Result<(process::Output, String)> {
    let mut stdout = String::new();
    let output = process::run(spec, None, &mut |line| {
        stdout.push_str(line);
        stdout.push('\n');
    })
    .await?;
    Ok((output, stdout))
}

#[cfg(test)]
mod tests;
