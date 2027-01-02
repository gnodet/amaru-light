//! The client that runs on a remote host (a Mac, say): it says hello to the
//! daemon, polls for calls and runs each one in its own task, on this
//! machine, inside one root directory.
//!
//! The host only ever connects out. Every request is a `POST` with a JSON
//! body and a bearer token. A call is listed in `running` from when it is
//! received until its `done` is acknowledged, so the daemon can tell what the
//! host has and redeliver what a lost answer dropped.
//!
//! Statuses: `401`, `403`, `413` and `426` stop the program with the daemon's
//! reason, but only when the daemon itself wrote the answer: its JSON body
//! `{"error": "..."}`. The same status from something in between (a reverse
//! proxy's HTML page, an empty body) is a lost connection, retried with a
//! growing pause, except a `413`, which gives up on that one answer. `409`
//! waits and tries again; `410` means the daemon forgot the session, so every
//! call is killed and the host says hello again; anything else is retried
//! with a growing pause.

use super::protocol::{
    Answer, Call, Done, Hello, Lines, Op, PROTOCOL, Poll, PollAnswer, RunOp, Welcome,
};
use crate::{
    process::{Cancel, Spec},
    site::{LocalSite, Site},
};
use anyhow::{Context, Result, bail};
use base64::Engine;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
};

/// How long a poll may take: the daemon holds it open while it has no work.
const POLL_TIMEOUT: Duration = Duration::from_secs(40);
/// How long any other request may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
const RETRY_MIN: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(30);
const CONFLICT_WAIT: Duration = Duration::from_secs(5);
/// How long Ctrl-C waits for killed processes to report before giving up.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);
/// The most output lines sent in one request.
const LINES_PER_REQUEST: usize = 200;
/// The most bytes sent in one `lines` request.
const LINES_SIZE_LIMIT: usize = 512 * 1024;

/// The pauses and time limits. The defaults are the protocol's; tests shorten
/// them.
#[derive(Clone, Copy, Debug)]
pub struct Tuning {
    pub poll_timeout: Duration,
    pub call_timeout: Duration,
    pub retry_min: Duration,
    pub retry_max: Duration,
    pub conflict_wait: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            poll_timeout: POLL_TIMEOUT,
            call_timeout: CALL_TIMEOUT,
            retry_min: RETRY_MIN,
            retry_max: RETRY_MAX,
            conflict_wait: CONFLICT_WAIT,
        }
    }
}

/// What `amaru host` was asked to do.
#[derive(Clone, Debug)]
pub struct Config {
    pub url: String,
    pub name: String,
    pub root: PathBuf,
    pub token: String,
    pub tuning: Tuning,
}

impl Config {
    /// Check the URL and the token, and expand a leading `~` in the root.
    pub fn new(url: &str, name: &str, root: &Path, token: &str) -> Result<Self> {
        check_url(url)?;
        if token.trim().is_empty() {
            bail!("AMARU_HOST_TOKEN is empty");
        }
        Ok(Self {
            url: url.trim_end_matches('/').to_owned(),
            name: name.to_owned(),
            root: expand_home(root),
            token: token.trim().to_owned(),
            tuning: Tuning::default(),
        })
    }
}

fn expand_home(path: &Path) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match (path.strip_prefix("~"), home) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => path.to_path_buf(),
    }
}

/// Refuse a URL that would send the token in the clear, except to this
/// machine.
fn check_url(url: &str) -> Result<()> {
    if url.starts_with("https://") {
        return Ok(());
    }
    let Some(rest) = url.strip_prefix("http://") else {
        bail!("the URL {url} must start with https://");
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let authority = authority.rsplit('@').next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    let loopback = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if !loopback {
        bail!("refusing {url}: http:// is only allowed for a loopback address; use https://");
    }
    Ok(())
}

/// The one directory this host works in. Every path a call names must stay
/// inside it, also through symbolic links.
#[derive(Clone, Debug)]
struct Root(PathBuf);

impl Root {
    /// Create the root when it is missing, and resolve its symbolic links.
    async fn open(path: &Path) -> Result<Self> {
        tokio::fs::create_dir_all(path)
            .await
            .with_context(|| format!("cannot create the root {}", path.display()))?;
        let real = tokio::fs::canonicalize(path)
            .await
            .with_context(|| format!("cannot resolve the root {}", path.display()))?;
        Ok(Self(real))
    }

    /// The real path `path` stands for: an empty path is the root, a relative
    /// one starts at the root, and one that leaves the root (with `..`, or
    /// through a symbolic link, existing or not yet) is an error.
    async fn resolve(&self, path: &Path) -> Result<PathBuf> {
        if path.as_os_str().is_empty() {
            return Ok(self.0.clone());
        }
        if path.components().any(|c| c == Component::ParentDir) {
            bail!("{} has `..` in it", path.display());
        }
        let joined: PathBuf = self
            .0
            .join(path)
            .components()
            .filter(|c| *c != Component::CurDir)
            .collect();
        let real = real_path(&joined).await?;
        if !real.starts_with(&self.0) {
            bail!(
                "{} is outside the host root {}",
                path.display(),
                self.0.display()
            );
        }
        Ok(real)
    }

    /// Like [`Root::resolve`], and never the root itself.
    async fn resolve_inside(&self, path: &Path) -> Result<PathBuf> {
        let real = self.resolve(path).await?;
        if real == self.0 {
            bail!("{} is the host root itself", path.display());
        }
        Ok(real)
    }
}

/// Canonicalize the longest existing prefix of `path` and append the rest.
async fn real_path(path: &Path) -> Result<PathBuf> {
    let mut rest = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        match tokio::fs::canonicalize(&current).await {
            Ok(mut real) => {
                real.extend(rest.iter().rev());
                return Ok(real);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // A dangling link also reads as missing, and a write would
                // follow it to wherever it points.
                if tokio::fs::symlink_metadata(&current).await.is_ok() {
                    bail!("{} is a dangling symbolic link", current.display());
                }
                let name = current.file_name().map(ToOwned::to_owned);
                let (Some(name), true) = (name, current.pop()) else {
                    bail!("{} has no existing parent", path.display());
                };
                rest.push(name);
            }
            Err(e) => return Err(e).with_context(|| format!("cannot resolve {}", path.display())),
        }
    }
}

/// Why a request did not succeed.
#[derive(Debug)]
enum Failure {
    /// Try again after a pause: no answer, an answer that is not the
    /// daemon's own refusal (a proxy's `401`, `403` or `426`), or any other
    /// status.
    Retry(String),
    /// `409`: wait, then try again.
    Conflict,
    /// `410`: the daemon does not know the session.
    Gone,
    /// A `413` the daemon did not write (a proxy's body limit, or an older
    /// daemon's plain-text answer): sending the same body again cannot work.
    TooLarge(String),
    /// The daemon itself refused the host (`401`, `403`, `413` or `426`
    /// with its JSON error): stop the program with this reason.
    Fatal(String),
}

/// The body of every refusal the daemon writes (`web::error`).
#[derive(Deserialize)]
struct DaemonError {
    error: String,
}

/// The daemon's message, when `text` is its JSON error: a proxy's page or an
/// empty body is not.
fn daemon_error(text: &str) -> Option<String> {
    if !text.trim_start().starts_with('{') {
        return None;
    }
    serde_json::from_str::<DaemonError>(text)
        .ok()
        .map(|e| e.error)
}

/// The most characters of an answer a log line quotes.
const QUOTE_LIMIT: usize = 100;

/// A short account of an answer the daemon did not write: its content type,
/// its length, and its HTML title or first line, never the whole page.
fn summary(content_type: &str, text: &str) -> String {
    let kind = if content_type.is_empty() {
        "no content type"
    } else {
        content_type.split(';').next().unwrap_or_default().trim()
    };
    let body = text.trim();
    if body.is_empty() {
        return format!("{kind}, no body");
    }
    let quote = html_title(body)
        .or_else(|| body.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or_default();
    let mut quote: String = quote.split_whitespace().collect::<Vec<_>>().join(" ");
    if quote.chars().count() > QUOTE_LIMIT {
        quote = quote.chars().take(QUOTE_LIMIT).collect();
        quote.push_str("...");
    }
    format!("{kind}, {} bytes: {quote:?}", text.len())
}

/// The text between `<title>` and `</title>`, in any case.
fn html_title(text: &str) -> Option<&str> {
    // ASCII lowercasing keeps every byte where it was.
    let lower = text.to_ascii_lowercase();
    let start = lower.find("<title>")? + "<title>".len();
    let end = start + lower.get(start..)?.find("</title>")?;
    text.get(start..end)
        .map(str::trim)
        .filter(|t| !t.is_empty())
}

/// What an answer means for the request: `Ok` for a success.
fn classify(status: u16, content_type: &str, text: &str) -> Result<(), Failure> {
    let daemon = daemon_error(text);
    match (status, daemon) {
        (200..=299, _) => Ok(()),
        (409, _) => Err(Failure::Conflict),
        (410, _) => Err(Failure::Gone),
        (401 | 403 | 413 | 426, Some(message)) => Err(Failure::Fatal(format!(
            "the daemon refused the host ({status}): {message}"
        ))),
        (413, None) => Err(Failure::TooLarge(format!(
            "status 413 not from the daemon ({})",
            summary(content_type, text)
        ))),
        (401 | 403 | 426, None) => Err(Failure::Retry(format!(
            "status {status} not from the daemon ({})",
            summary(content_type, text)
        ))),
        (_, Some(message)) => Err(Failure::Retry(format!("status {status}: {message}"))),
        (_, None) => Err(Failure::Retry(format!(
            "status {status} ({})",
            summary(content_type, text)
        ))),
    }
}

/// Whether an answer ends the program: for the daemon's tests, which pin the
/// shape of its refusals to what hosts recognise.
#[cfg(test)]
pub fn stops_the_host(status: u16, content_type: &str, text: &str) -> bool {
    matches!(classify(status, content_type, text), Err(Failure::Fatal(_)))
}

/// The daemon's address and credentials, and the HTTP agent.
#[derive(Clone)]
struct Transport {
    agent: ureq::Agent,
    url: String,
    token: String,
}

impl Transport {
    fn new(config: &Config) -> Self {
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            agent,
            url: config.url.clone(),
            token: config.token.clone(),
        }
    }

    /// Say which proxy requests use: the macOS system settings are not read.
    fn log_proxy(&self) {
        match self.agent.config().proxy() {
            Some(proxy) => eprintln!(
                "host: using the proxy {}://{}:{} (from HTTPS_PROXY or ALL_PROXY)",
                proxy.protocol(),
                proxy.host(),
                proxy.port()
            ),
            None => eprintln!(
                "host: no proxy (HTTPS_PROXY is not set; the macOS proxy settings are not read)"
            ),
        }
    }

    /// `POST` `body` to `endpoint` and parse the answer.
    async fn ask<B: Serialize, A: DeserializeOwned>(
        &self,
        endpoint: &str,
        body: &B,
        timeout: Duration,
    ) -> Result<A, Failure> {
        let text = self.post(endpoint, body, timeout).await?;
        serde_json::from_str(&text).map_err(|e| Failure::Retry(format!("bad answer: {e}")))
    }

    /// `POST` `body` to `endpoint` and return the answer's text.
    async fn post<B: Serialize>(
        &self,
        endpoint: &str,
        body: &B,
        timeout: Duration,
    ) -> Result<String, Failure> {
        let json = serde_json::to_string(body).map_err(|e| Failure::Fatal(e.to_string()))?;
        let (agent, token) = (self.agent.clone(), self.token.clone());
        let url = format!("{}/host/v1/{endpoint}", self.url);
        let sent = tokio::task::spawn_blocking(move || send(&agent, &url, &token, json, timeout))
            .await
            .map_err(|e| Failure::Retry(e.to_string()))?;
        let (status, content_type, text) = sent.map_err(Failure::Retry)?;
        classify(status, &content_type, &text)?;
        Ok(text)
    }
}

/// The most bytes read from an answer, to match the server's body limit.
const ANSWER_LIMIT: u64 = 64 * 1024 * 1024;

/// One blocking request: the status, the content type and the text of the
/// answer.
fn send(
    agent: &ureq::Agent,
    url: &str,
    token: &str,
    body: String,
    timeout: Duration,
) -> Result<(u16, String, String), String> {
    let mut response = agent
        .post(url)
        .config()
        .timeout_global(Some(timeout))
        .build()
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .send(body)
        .map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let text = response
        .body_mut()
        .with_config()
        .limit(ANSWER_LIMIT)
        .read_to_string()
        .map_err(|e| e.to_string())?;
    Ok((status, content_type, text))
}

/// The pause between failed attempts: it doubles up to a limit and starts
/// over after a success.
#[derive(Debug)]
struct Backoff {
    next: Duration,
    tuning: Tuning,
}

impl Backoff {
    const fn new(tuning: Tuning) -> Self {
        Self {
            next: tuning.retry_min,
            tuning,
        }
    }

    fn failed(&mut self) -> Duration {
        let pause = self.next;
        self.next = (self.next * 2).min(self.tuning.retry_max);
        pause
    }

    const fn reset(&mut self) {
        self.next = self.tuning.retry_min;
    }
}

/// The state of the connection, to log each change once.
#[derive(Debug)]
struct Link {
    backoff: Backoff,
    up: bool,
}

impl Link {
    const fn new(tuning: Tuning) -> Self {
        Self {
            backoff: Backoff::new(tuning),
            up: true,
        }
    }

    fn worked(&mut self) {
        if !self.up {
            eprintln!("host: connection restored");
            self.up = true;
        }
        self.backoff.reset();
    }

    /// Log a lost connection once; the pause before the next attempt.
    fn failed(&mut self, why: &str) -> Duration {
        if self.up {
            eprintln!("host: connection lost ({why}); retrying");
            self.up = false;
        }
        self.backoff.failed()
    }
}

fn log_once(done: &mut bool, name: &str) {
    if !*done {
        eprintln!("host: another host named {name} was connected less than a minute ago; waiting");
        *done = true;
    }
}

/// A call task gives up: its session ended, or the daemon refused it.
#[derive(Debug)]
struct Stop;

/// A daemon session: the id, and a signal that it is over.
struct Session {
    id: String,
    over: watch::Sender<bool>,
}

type Calls = BTreeMap<String, watch::Sender<bool>>;

/// A running host client.
pub struct Host {
    name: String,
    instance: String,
    root: Root,
    transport: Transport,
    tuning: Tuning,
    /// The calls received and not yet acknowledged, with their cancel signal.
    calls: Mutex<Calls>,
    tasks: Mutex<JoinSet<()>>,
    /// Exclusive lock on the root directory: two hosts must not share it.
    _lock: nix::fcntl::Flock<std::fs::File>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A task that panicked left nothing half-done that matters here.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Connect to the daemon and run calls until a stop signal (Ctrl-C, SIGTERM,
/// SIGHUP) or the daemon refuses this host.
pub async fn run(config: Config) -> Result<()> {
    let host = Arc::new(Host::new(config).await?);
    host.transport.log_proxy();
    let outcome = tokio::select! {
        result = Box::pin(host.serve()) => result,
        _ = stop_signal() => {
            eprintln!("host: stopping");
            Ok(())
        }
    };
    host.shutdown().await;
    outcome
}

async fn stop_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let ctrl_c = tokio::signal::ctrl_c();
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        ctrl_c.await.ok();
        return;
    };
    let Ok(mut hup) = signal(SignalKind::hangup()) else {
        ctrl_c.await.ok();
        return;
    };
    tokio::select! {
        _ = ctrl_c => {},
        _ = term.recv() => {},
        _ = hup.recv() => {},
    }
}

fn lock_root(root: &Path) -> Result<nix::fcntl::Flock<std::fs::File>> {
    let path = root.join(".lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    nix::fcntl::Flock::lock(file, nix::fcntl::FlockArg::LockExclusiveNonblock)
        .map_err(|(_, e)| anyhow::anyhow!("another host is using {}: {e}", root.display()))
}

async fn load_or_create_instance(root: &Path) -> Result<String> {
    let path = root.join(".instance");
    if let Ok(id) = tokio::fs::read_to_string(&path).await {
        let id = id.trim().to_owned();
        if !id.is_empty() {
            return Ok(id);
        }
    }
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no random: {e}"))?;
    let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    tokio::fs::write(&path, &id).await?;
    Ok(id)
}

impl Host {
    /// Create the root when it is missing.
    pub async fn new(config: Config) -> Result<Self> {
        let root = Root::open(&config.root).await?;
        let lock = lock_root(&root.0)?;
        let instance = load_or_create_instance(&root.0).await?;
        Ok(Self {
            name: config.name.clone(),
            instance,
            root,
            transport: Transport::new(&config),
            tuning: config.tuning,
            calls: Mutex::new(Calls::new()),
            tasks: Mutex::new(JoinSet::new()),
            _lock: lock,
        })
    }

    /// Say hello, poll, and say hello again whenever the daemon forgets the
    /// session. Only an error ends it.
    pub async fn serve(self: &Arc<Self>) -> Result<()> {
        loop {
            let session = self.hello().await?;
            eprintln!("host: connected as {} (session {})", self.name, session.id);
            self.poll_loop(&session).await?;
            eprintln!("host: the daemon forgot the session; starting over");
            self.reset(&session).await;
        }
    }

    fn greeting(&self) -> Hello {
        Hello {
            protocol: PROTOCOL,
            name: self.name.clone(),
            instance: self.instance.clone(),
            root: self.root.0.clone(),
            platform: format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }

    async fn hello(&self) -> Result<Session> {
        let hello = self.greeting();
        let mut link = Link::new(self.tuning);
        let mut conflict_logged = false;
        loop {
            let asked = self
                .transport
                .ask::<_, Welcome>("hello", &hello, self.tuning.call_timeout)
                .await;
            let pause = match asked {
                Ok(welcome) => {
                    let (over, _) = watch::channel(false);
                    return Ok(Session {
                        id: welcome.session,
                        over,
                    });
                }
                Err(Failure::Fatal(why)) => bail!("{why}"),
                Err(Failure::Conflict) => {
                    log_once(&mut conflict_logged, &self.name);
                    self.tuning.conflict_wait
                }
                Err(Failure::Gone) => link.failed("the daemon does not accept the hello"),
                Err(Failure::Retry(why) | Failure::TooLarge(why)) => link.failed(&why),
            };
            tokio::time::sleep(pause).await;
        }
    }

    /// Poll until the daemon forgets the session (`Ok`) or refuses the host.
    async fn poll_loop(self: &Arc<Self>, session: &Session) -> Result<()> {
        let mut link = Link::new(self.tuning);
        loop {
            let poll = Poll {
                session: session.id.clone(),
                running: locked(&self.calls).keys().cloned().collect(),
            };
            let asked = self
                .transport
                .ask::<_, PollAnswer>("poll", &poll, self.tuning.poll_timeout)
                .await;
            let pause = match asked {
                Ok(answer) => {
                    link.worked();
                    self.apply(session, answer);
                    continue;
                }
                Err(Failure::Gone) => return Ok(()),
                Err(Failure::Fatal(why)) => bail!("{why}"),
                Err(Failure::Conflict) => self.tuning.conflict_wait,
                Err(Failure::Retry(why) | Failure::TooLarge(why)) => link.failed(&why),
            };
            tokio::time::sleep(pause).await;
        }
    }

    /// Cancel what the daemon no longer wants, and start the new calls.
    fn apply(self: &Arc<Self>, session: &Session, answer: PollAnswer) {
        for id in &answer.cancel {
            if let Some(cancel) = locked(&self.calls).get(id) {
                cancel.send_replace(true);
            }
        }
        for call in answer.calls {
            self.start(session, call);
        }
    }

    /// Start a call in its own task, unless this id was received before.
    fn start(self: &Arc<Self>, session: &Session, call: Call) {
        let (cancel_tx, cancel) = watch::channel(false);
        {
            let mut calls = locked(&self.calls);
            if calls.contains_key(&call.id) {
                return;
            }
            calls.insert(call.id.clone(), cancel_tx);
        }
        let lane = Lane {
            host: Arc::clone(self),
            session: session.id.clone(),
            call: call.id,
            over: session.over.subscribe(),
        };
        let mut tasks = locked(&self.tasks);
        // Finished tasks leave nothing to collect.
        while tasks.try_join_next().is_some() {}
        tasks.spawn(Box::pin(lane.run(call.op, cancel)));
    }

    /// Kill every call and forget its results, so nothing of the old session
    /// reaches the daemon after the next hello.
    async fn reset(&self, session: &Session) {
        session.over.send_replace(true);
        self.kill_all();
        let mut tasks = std::mem::take(&mut *locked(&self.tasks));
        while tasks.join_next().await.is_some() {}
        locked(&self.calls).clear();
    }

    fn kill_all(&self) {
        for cancel in locked(&self.calls).values() {
            cancel.send_replace(true);
        }
    }

    /// Ctrl-C: kill the running processes, give them a moment to end.
    async fn shutdown(&self) {
        self.kill_all();
        let mut tasks = std::mem::take(&mut *locked(&self.tasks));
        let ended = tokio::time::timeout(SHUTDOWN_GRACE, async {
            while tasks.join_next().await.is_some() {}
        })
        .await;
        if ended.is_err() {
            tasks.abort_all();
        }
    }
}

/// One call: its task ships its output lines, then its answer.
#[derive(Clone)]
struct Lane {
    host: Arc<Host>,
    session: String,
    call: String,
    over: watch::Receiver<bool>,
}

impl Lane {
    async fn run(mut self, op: Op, cancel: Cancel) {
        let (lines, queue) = mpsc::unbounded_channel();
        let work = self.host.execute(op, cancel, lines);
        let shipped = self.clone().ship(queue);
        let (result, shipped) = tokio::join!(Box::pin(work), Box::pin(shipped));
        let result = if shipped.is_ok() {
            result
        } else {
            Err("output delivery failed".into())
        };
        self.finish_call(result).await;
        locked(&self.host.calls).remove(&self.call);
    }

    async fn finish_call(&mut self, result: Result<Answer, String>) {
        let done = Done {
            session: self.session.clone(),
            call: self.call.clone(),
            result,
        };
        if self.deliver("done", &done).await.is_ok() {
            return;
        }
        let fallback = Done {
            session: self.session.clone(),
            call: self.call.clone(),
            result: Err("the result was too large to deliver".into()),
        };
        let _ = self.deliver("done", &fallback).await;
    }

    /// Send the output lines in order, in batches, each until acknowledged.
    async fn ship(mut self, mut queue: mpsc::UnboundedReceiver<String>) -> Result<(), Stop> {
        let mut seq = 0;
        while let Some(first) = queue.recv().await {
            let mut lines = vec![first];
            let mut size: usize = lines[0].len();
            while lines.len() < LINES_PER_REQUEST && size < LINES_SIZE_LIMIT {
                let Ok(line) = queue.try_recv() else { break };
                size += line.len();
                lines.push(line);
            }
            let batch = Lines {
                session: self.session.clone(),
                call: self.call.clone(),
                seq,
                lines,
            };
            self.deliver("lines", &batch).await?;
            seq += 1;
        }
        Ok(())
    }

    /// Sleep, unless the session ends first.
    async fn nap(&mut self, pause: Duration) -> Result<(), Stop> {
        tokio::select! {
            biased;
            _ = self.over.wait_for(|over| *over) => Err(Stop),
            () = tokio::time::sleep(pause) => Ok(()),
        }
    }

    /// Send until the daemon acknowledges, or the session ends.
    async fn deliver<B: Serialize>(&mut self, endpoint: &str, body: &B) -> Result<(), Stop> {
        let tuning = self.host.tuning;
        let mut backoff = Backoff::new(tuning);
        loop {
            let attempt = self
                .host
                .transport
                .post(endpoint, body, tuning.call_timeout);
            let failure = tokio::select! {
                biased;
                _ = self.over.wait_for(|over| *over) => return Err(Stop),
                sent = attempt => match sent {
                    Ok(_) => return Ok(()),
                    Err(failure) => failure,
                },
            };
            let pause = pause_after(endpoint, failure, tuning, &mut backoff)?;
            self.nap(pause).await?;
        }
    }
}

/// How long a call task waits before it sends again, or `Stop` when sending
/// again cannot work.
fn pause_after(
    endpoint: &str,
    failure: Failure,
    tuning: Tuning,
    backoff: &mut Backoff,
) -> Result<Duration, Stop> {
    match failure {
        Failure::Gone => Err(Stop),
        Failure::Fatal(why) => {
            eprintln!("host: {endpoint} refused: {why}");
            Err(Stop)
        }
        // The same body can never pass: give up on it.
        Failure::TooLarge(why) => {
            eprintln!("host: {endpoint} too large: {why}");
            Err(Stop)
        }
        Failure::Conflict => Ok(tuning.conflict_wait),
        Failure::Retry(_) => Ok(backoff.failed()),
    }
}

impl Host {
    /// Run one operation; a failure is the call's answer, not the host's.
    async fn execute(
        &self,
        op: Op,
        cancel: Cancel,
        lines: mpsc::UnboundedSender<String>,
    ) -> Result<Answer, String> {
        let done = match op {
            Op::Run(run) => self.run_process(run, cancel, lines).await,
            other => self.files(other).await,
        };
        done.map_err(|e| format!("{e:#}"))
    }

    async fn run_process(
        &self,
        run: Box<RunOp>,
        cancel: Cancel,
        lines: mpsc::UnboundedSender<String>,
    ) -> Result<Answer> {
        let cwd = self.root.resolve(&run.cwd).await?;
        let spec = spec(*run, cwd);
        // Agent turns and checks are worth a line; Git commands are not.
        let logged = spec.program != "git";
        if logged {
            eprintln!("host: running {}", spec.program);
        }
        let output = LocalSite
            .run_watched(&spec, Some(cancel), &mut |line| {
                // Nobody reads the lines once the session is over.
                let _ = lines.send(line.to_owned());
                crate::process::Line::Progress
            })
            .await?;
        if logged {
            eprintln!("host: {} ended: {:?}", spec.program, output.exit);
        }
        Ok(Answer::Exited {
            exit: output.exit,
            stderr: output.stderr,
        })
    }

    async fn files(&self, op: Op) -> Result<Answer> {
        let site = LocalSite;
        Ok(match op {
            Op::Run(_) => bail!("not a file operation"),
            Op::Exists { path } => {
                Answer::Exists(site.exists(&self.root.resolve(&path).await?).await?)
            }
            Op::Read { path } => {
                let data = site.read(&self.root.resolve(&path).await?).await?;
                Answer::Data(data.map(|d| base64::engine::general_purpose::STANDARD.encode(d)))
            }
            Op::Subdirs { path } => {
                Answer::Paths(site.subdirs(&self.root.resolve(&path).await?).await?)
            }
            other => self.changes(other).await?,
        })
    }

    /// The operations that change files.
    async fn changes(&self, op: Op) -> Result<Answer> {
        let site = LocalSite;
        match op {
            Op::Write { path, data, mode } => {
                let path = self.root.resolve_inside(&path).await?;
                site.write(&path, &decode(&data)?, mode).await?;
            }
            Op::Remove { path } => site.remove(&self.root.resolve_inside(&path).await?).await?,
            Op::MakeDir { path } => site.make_dir(&self.root.resolve(&path).await?).await?,
            Op::ReplaceDir { path, files } => {
                let dir = self.root.resolve_inside(&path).await?;
                let mut named = Vec::new();
                for file in files {
                    self.root.resolve_inside(&dir.join(&file.name)).await?;
                    named.push((file.name, decode(&file.data)?));
                }
                site.replace_dir(&dir, named).await?;
            }
            _ => bail!("not a change to files"),
        }
        Ok(Answer::Unit)
    }
}

fn decode(data: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .context("the data is not base64")
}

/// The process a hub's call asks for, run in `cwd` on this machine.
fn spec(run: RunOp, cwd: PathBuf) -> Spec {
    Spec {
        cwd,
        program: run.program,
        args: run.args,
        env: run.env,
        stdin: run.stdin,
        timeout: Duration::from_millis(run.timeout_ms),
        idle: run.idle_ms.map(Duration::from_millis),
        without: run.without,
        lossy: run.lossy,
        max_stdout: run.max_stdout,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::State,
        http::{HeaderMap, StatusCode, header},
        response::{IntoResponse, Response},
        routing::post,
    };
    use std::{
        collections::VecDeque,
        sync::atomic::{AtomicUsize, Ordering},
    };

    const TOKEN: &str = "secret";

    /// What the scripted daemon answers to the next poll.
    enum Step {
        /// Hand out calls.
        Calls(Vec<Call>),
        /// Hand out calls, then answer too late for the host to hear it.
        Dropped(Vec<Call>),
        /// Ask to cancel calls once a file exists.
        CancelWhen(PathBuf, Vec<String>),
        /// Answer `410` once a file exists.
        GoneWhen(PathBuf),
    }

    /// Something the host sent that the daemon accepted or refused.
    #[derive(Debug)]
    enum Seen {
        Hello,
        Poll(Vec<String>),
        Lines(u64, Vec<String>),
        Done(String, Result<Answer, String>),
    }

    #[derive(Default)]
    struct Script {
        steps: Mutex<VecDeque<Step>>,
        seen: Mutex<Vec<Seen>>,
        /// Sessions handed out so far; the last one is the live one.
        sessions: AtomicUsize,
        /// How many `done` requests to answer with `500` first.
        done_failures: AtomicUsize,
        /// Every `done` and `lines` request that reached the daemon, also
        /// the ones it refused.
        attempts: Mutex<Vec<(String, String)>>,
        /// How many requests to each endpoint (`hello`, `poll`, `done`) a
        /// proxy in front of the daemon refuses first, with its own `403`.
        refusals: Mutex<BTreeMap<&'static str, usize>>,
        /// When each refused request came, by endpoint.
        refused: Mutex<Vec<(&'static str, std::time::Instant)>>,
    }

    /// What nginx answers when it refuses a request.
    const PROXY_PAGE: &str = "<html>\r\n<head><title>403 Forbidden</title></head>\r\n<body>\r\n\
        <center><h1>403 Forbidden</h1></center>\r\n<hr><center>nginx</center>\r\n</body>\r\n</html>\r\n";

    /// The proxy's `403`, when it still refuses requests to `endpoint`.
    fn proxy_refuses(s: &Script, endpoint: &'static str) -> Option<Response> {
        {
            let mut refusals = locked(&s.refusals);
            let left = refusals.get_mut(endpoint).filter(|n| **n > 0)?;
            *left -= 1;
        }
        locked(&s.refused).push((endpoint, std::time::Instant::now()));
        let html = [(header::CONTENT_TYPE, "text/html")];
        Some((StatusCode::FORBIDDEN, html, PROXY_PAGE).into_response())
    }

    fn refused(s: &Script, endpoint: &str) -> Vec<std::time::Instant> {
        let refused = locked(&s.refused);
        let at = refused.iter().filter(|(e, _)| *e == endpoint);
        at.map(|(_, when)| *when).collect()
    }

    type Shared = Arc<Script>;

    fn authorized(headers: &HeaderMap) -> bool {
        headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == format!("Bearer {TOKEN}"))
    }

    async fn hello(State(s): State<Shared>, headers: HeaderMap) -> Response {
        if let Some(refusal) = proxy_refuses(&s, "hello") {
            return refusal;
        }
        if !authorized(&headers) {
            // As the real daemon answers it (`web::host::guard`).
            let body = serde_json::json!({"error": "a valid host token is required"});
            return (StatusCode::UNAUTHORIZED, Json(body)).into_response();
        }
        locked(&s.seen).push(Seen::Hello);
        let n = s.sessions.fetch_add(1, Ordering::SeqCst) + 1;
        Json(Welcome {
            session: format!("s{n}"),
        })
        .into_response()
    }

    async fn poll(State(s): State<Shared>, Json(poll): Json<Poll>) -> Response {
        // A step that waits for a file stays queued until the file is
        // there: waiting inside the poll could outlast the host's poll
        // timeout, and the host would never hear the answer. The proxy's
        // refusals are checked under the same lock, so a test can queue
        // refusals and a step together.
        let step = {
            let mut steps = locked(&s.steps);
            if let Some(refusal) = proxy_refuses(&s, "poll") {
                return refusal;
            }
            locked(&s.seen).push(Seen::Poll(poll.running.clone()));
            match steps.front() {
                Some(Step::CancelWhen(file, _) | Step::GoneWhen(file)) if !file_ready(file) => None,
                _ => steps.pop_front(),
            }
        };
        let mut answer = PollAnswer {
            calls: vec![],
            cancel: vec![],
        };
        match step {
            None => tokio::time::sleep(Duration::from_millis(30)).await,
            Some(Step::Calls(calls)) => answer.calls = calls,
            Some(Step::Dropped(calls)) => {
                // Longer than the host's poll timeout: it has given up.
                tokio::time::sleep(Duration::from_secs(4)).await;
                answer.calls = calls;
            }
            Some(Step::CancelWhen(_, ids)) => answer.cancel = ids,
            Some(Step::GoneWhen(_)) => return StatusCode::GONE.into_response(),
        }
        Json(answer).into_response()
    }

    /// Whether the process wrote its pid to `file`: it is written before
    /// the newline.
    fn file_ready(file: &Path) -> bool {
        std::fs::read_to_string(file).is_ok_and(|t| t.ends_with('\n'))
    }

    fn live(s: &Script, session: &str) -> bool {
        session == format!("s{}", s.sessions.load(Ordering::SeqCst))
    }

    async fn lines(State(s): State<Shared>, Json(l): Json<Lines>) -> StatusCode {
        locked(&s.attempts).push(("lines".into(), l.session.clone()));
        if !live(&s, &l.session) {
            return StatusCode::GONE;
        }
        locked(&s.seen).push(Seen::Lines(l.seq, l.lines));
        StatusCode::OK
    }

    async fn done(State(s): State<Shared>, Json(d): Json<Done>) -> Response {
        locked(&s.attempts).push((format!("done {}", d.call), d.session.clone()));
        if let Some(refusal) = proxy_refuses(&s, "done") {
            return refusal;
        }
        if !live(&s, &d.session) {
            return StatusCode::GONE.into_response();
        }
        let failed = s
            .done_failures
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if failed {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        locked(&s.seen).push(Seen::Done(d.call, d.result));
        StatusCode::OK.into_response()
    }

    type Started = (Shared, Arc<Host>, tokio::task::JoinHandle<Result<()>>);

    /// Start the scripted daemon and a host working in `dir/root`.
    async fn start(steps: Vec<Step>, dir: &Path) -> Started {
        start_refused(steps, &[], dir).await
    }

    /// Like [`start`], with a proxy that first refuses requests to some
    /// endpoints.
    async fn start_refused(
        steps: Vec<Step>,
        refusals: &[(&'static str, usize)],
        dir: &Path,
    ) -> Started {
        let script = Shared::default();
        *locked(&script.steps) = steps.into();
        locked(&script.refusals).extend(refusals.iter().copied());
        let app = Router::new()
            .route("/host/v1/hello", post(hello))
            .route("/host/v1/poll", post(poll))
            .route("/host/v1/lines", post(lines))
            .route("/host/v1/done", post(done))
            .with_state(Arc::clone(&script));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let mut config = Config::new(&url, "mac1", &dir.join("root"), TOKEN).unwrap();
        config.tuning = Tuning {
            // Well above an idle poll (30 ms): a poll the host gives up on
            // loses the calls this scripted daemon handed out, so a busy
            // machine must not reach it.
            poll_timeout: Duration::from_secs(3),
            call_timeout: Duration::from_secs(5),
            retry_min: Duration::from_millis(10),
            retry_max: Duration::from_millis(40),
            conflict_wait: Duration::from_millis(20),
        };
        let host = Arc::new(Host::new(config).await.unwrap());
        let serving = Arc::clone(&host);
        let handle = tokio::spawn(async move { Box::pin(serving.serve()).await });
        (script, host, handle)
    }

    async fn until(what: &str, mut ready: impl FnMut() -> bool) {
        // Real processes start and die here: on a loaded machine that takes
        // well over ten seconds, so wait by the clock rather than a count.
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !ready() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    fn sh(id: &str, script: &str) -> Call {
        let run = RunOp {
            program: "sh".into(),
            args: vec!["-c".into(), script.into()],
            env: BTreeMap::new(),
            cwd: PathBuf::new(),
            stdin: None,
            without: Vec::new(),
            lossy: false,
            max_stdout: None,
            timeout_ms: 20_000,
            idle_ms: None,
        };
        Call {
            id: id.into(),
            op: Op::Run(Box::new(run)),
        }
    }

    type Finished = Vec<(String, Result<Answer, String>)>;

    fn dones(s: &Script) -> Finished {
        let seen = locked(&s.seen);
        let done = seen.iter().filter_map(|seen| match seen {
            Seen::Done(id, result) => Some((id.clone(), result.clone())),
            _ => None,
        });
        done.collect()
    }

    fn output(s: &Script) -> Vec<(u64, Vec<String>)> {
        let seen = locked(&s.seen);
        let lines = seen.iter().filter_map(|seen| match seen {
            Seen::Lines(seq, lines) => Some((*seq, lines.clone())),
            _ => None,
        });
        lines.collect()
    }

    fn polls(s: &Script) -> Vec<Vec<String>> {
        let seen = locked(&s.seen);
        let polls = seen.iter().filter_map(|seen| match seen {
            Seen::Poll(running) => Some(running.clone()),
            _ => None,
        });
        polls.collect()
    }

    /// The polls of the live session: those after the last hello.
    fn polls_since_hello(s: &Script) -> Vec<Vec<String>> {
        let seen = locked(&s.seen);
        let start = seen.iter().rposition(|seen| matches!(seen, Seen::Hello));
        let polls = seen[start.map_or(0, |i| i + 1)..].iter();
        let polls = polls.filter_map(|seen| match seen {
            Seen::Poll(running) => Some(running.clone()),
            _ => None,
        });
        polls.collect()
    }

    fn hellos(s: &Script) -> usize {
        locked(&s.seen)
            .iter()
            .filter(|seen| matches!(seen, Seen::Hello))
            .count()
    }

    fn attempts(s: &Script, kind: &str) -> usize {
        let attempts = locked(&s.attempts);
        attempts.iter().filter(|(k, _)| k == kind).count()
    }

    fn alive(pid: i32) -> bool {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
    }

    fn pid_in(file: &Path) -> i32 {
        std::fs::read_to_string(file)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn exited(answer: &Result<Answer, String>) -> Option<crate::process::Exit> {
        match answer {
            Ok(Answer::Exited { exit, .. }) => Some(*exit),
            _ => None,
        }
    }

    async fn stop(host: &Host, handle: tokio::task::JoinHandle<Result<()>>) {
        handle.abort();
        host.shutdown().await;
    }

    #[tokio::test]
    async fn an_answer_dropped_on_the_way_is_delivered_once() {
        let dir = tempfile::tempdir().unwrap();
        let call = || sh("c1", "echo hi; sleep 0.5");
        // The first poll hands out c1 but the host never hears it; the daemon
        // hands it out again, and once more while it still runs.
        let steps = vec![
            Step::Dropped(vec![call()]),
            Step::Calls(vec![call()]),
            Step::Calls(vec![call()]),
        ];
        let (script, host, handle) = start(steps, dir.path()).await;
        until("done", || !dones(&script).is_empty()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let finished = dones(&script);
        assert_eq!(finished.len(), 1, "{finished:?}");
        assert_eq!(exited(&finished[0].1), Some(crate::process::Exit::Code(0)));
        assert_eq!(output(&script), vec![(0, vec!["hi".to_owned()])]);
        // The call is listed while it runs.
        assert!(polls(&script).contains(&vec!["c1".to_owned()]));
        stop(&host, handle).await;
    }

    #[tokio::test]
    async fn a_failing_done_is_retried_and_follows_the_lines() {
        let dir = tempfile::tempdir().unwrap();
        let steps = vec![Step::Calls(vec![sh("c1", "echo one")])];
        let (script, host, handle) = start(steps, dir.path()).await;
        script.done_failures.store(3, Ordering::SeqCst);
        until("done", || !dones(&script).is_empty()).await;
        assert_eq!(attempts(&script, "done c1"), 4, "three 500s, then an ack");
        {
            let seen = locked(&script.seen);
            let order: Vec<_> = seen
                .iter()
                .filter(|s| matches!(s, Seen::Lines(..) | Seen::Done(..)))
                .collect();
            assert!(matches!(order[0], Seen::Lines(0, l) if l == &["one"]));
            assert!(matches!(order[1], Seen::Done(..)) && order.len() == 2);
        }
        // Once acknowledged, the call is no longer listed.
        until("an empty running list", || {
            polls(&script).last().is_some_and(Vec::is_empty)
        })
        .await;
        stop(&host, handle).await;
    }

    #[tokio::test]
    async fn a_gone_session_kills_every_call_and_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let pid = dir.path().join("pid");
        let text = format!(
            "echo $$ > {0}.tmp; mv {0}.tmp {0}; echo up; sleep 60",
            pid.display()
        );
        let steps = vec![
            Step::Calls(vec![sh("c1", &text)]),
            Step::GoneWhen(pid.clone()),
        ];
        let (script, host, handle) = start(steps, dir.path()).await;
        until("a second hello", || hellos(&script) == 2).await;
        let pid = pid_in(&pid);
        until("the process to die", || !alive(pid)).await;
        until("a poll of the new session", || {
            !polls_since_hello(&script).is_empty()
        })
        .await;
        // The killed call sent no result, and the new session lists none.
        assert!(dones(&script).is_empty());
        assert_eq!(attempts(&script, "done c1"), 0);
        assert!(polls_since_hello(&script).iter().all(Vec::is_empty));
        assert!(locked(&host.calls).is_empty());
        stop(&host, handle).await;
    }

    #[tokio::test]
    async fn a_cancel_kills_the_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("child");
        let text = format!("sleep 60 & echo $! > {}; wait", file.display());
        let steps = vec![
            Step::Calls(vec![sh("c1", &text)]),
            Step::CancelWhen(file.clone(), vec!["c1".into()]),
        ];
        let (script, host, handle) = start(steps, dir.path()).await;
        until("done", || !dones(&script).is_empty()).await;
        let exit = exited(&dones(&script)[0].1);
        assert_eq!(exit, Some(crate::process::Exit::Cancelled));
        let child = pid_in(&file);
        until("the background process to die", || !alive(child)).await;
        stop(&host, handle).await;
    }

    fn write(id: &str, path: &Path) -> Call {
        let op = Op::Write {
            path: path.to_path_buf(),
            data: "aGk=".into(),
            mode: 0o644,
        };
        Call { id: id.into(), op }
    }

    fn escapes(dir: &Path) -> Vec<Call> {
        let outside = dir.join("outside");
        let mut run = sh("cwd", &format!("touch {}/marker", outside.display()));
        if let Op::Run(op) = &mut run.op {
            op.cwd.clone_from(&outside);
        }
        let read = Op::Read {
            path: PathBuf::from("/etc/passwd"),
        };
        vec![
            run,
            Call {
                id: "read".into(),
                op: read,
            },
            write("dots", Path::new("../outside/dots")),
            write("link", &dir.join("root/link/through")),
            write("inside", Path::new("a/b/c.txt")),
        ]
    }

    #[tokio::test]
    async fn a_path_outside_the_root_is_answered_with_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(dir.path().join("root")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.path().join("root/link")).unwrap();
        let steps = vec![Step::Calls(escapes(dir.path()))];
        let (script, host, handle) = start(steps, dir.path()).await;
        until("five answers", || dones(&script).len() == 5).await;
        let answers: BTreeMap<_, _> = dones(&script).into_iter().collect();
        for id in ["cwd", "read", "dots", "link"] {
            let why = answers[id].clone().unwrap_err();
            assert!(
                why.contains("outside") || why.contains("`..`"),
                "{id}: {why}"
            );
        }
        assert!(answers["inside"].is_ok());
        let written = dir.path().join("root/a/b/c.txt");
        assert_eq!(std::fs::read_to_string(written).unwrap(), "hi");
        let leftovers = std::fs::read_dir(&outside).unwrap().count();
        assert_eq!(leftovers, 0, "nothing was created outside the root");
        stop(&host, handle).await;
    }

    #[tokio::test]
    async fn a_wrong_token_stops_the_host_with_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        let (_script, daemon, handle) = start(vec![], dir.path()).await;
        handle.abort();
        // The aborted task holds the first host, and its lock on the root, until
        // it ends: the second host must not start before that.
        let _ = handle.await;
        let url = daemon.transport.url.clone();
        assert_eq!(Arc::strong_count(&daemon), 1, "nothing else holds the host");
        drop(daemon);
        let mut config = Config::new(&url, "mac1", &dir.path().join("root"), "wrong").unwrap();
        config.tuning.retry_min = Duration::from_millis(5);
        let host = Arc::new(Host::new(config).await.unwrap());
        let error = Box::pin(host.serve()).await.unwrap_err().to_string();
        assert!(error.contains("401"), "{error}");
        assert!(error.contains("a valid host token is required"), "{error}");
    }

    #[tokio::test]
    async fn a_proxy_403_during_the_poll_is_a_lost_connection() {
        let dir = tempfile::tempdir().unwrap();
        let (script, host, handle) = start(vec![], dir.path()).await;
        until("a first poll", || !polls(&script).is_empty()).await;
        {
            // Under the steps' lock, so no poll takes the call before the
            // proxy has refused five.
            let mut steps = locked(&script.steps);
            locked(&script.refusals).insert("poll", 5);
            steps.push_back(Step::Calls(vec![sh("c1", "echo hi")]));
        }
        until("done", || !dones(&script).is_empty()).await;
        assert!(!handle.is_finished(), "the host goes on");
        assert_eq!(
            exited(&dones(&script)[0].1),
            Some(crate::process::Exit::Code(0))
        );
        let at = refused(&script, "poll");
        assert_eq!(at.len(), 5);
        assert!(polls(&script).len() >= 2, "polled again after the refusals");
        assert_eq!(hellos(&script), 1, "the same session goes on");
        // Spaced by the growing pause, not one request after the other:
        // 10 + 20 + 40 + 40 ms at the least.
        let spread = at[4] - at[0];
        assert!(spread >= Duration::from_millis(100), "{spread:?}");
        stop(&host, handle).await;
    }

    #[tokio::test]
    async fn a_proxy_403_during_hello_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let (script, host, handle) = start_refused(vec![], &[("hello", 3)], dir.path()).await;
        until("a poll", || !polls(&script).is_empty()).await;
        assert!(!handle.is_finished(), "the host goes on");
        assert_eq!(refused(&script, "hello").len(), 3);
        assert_eq!(hellos(&script), 1);
        stop(&host, handle).await;
    }

    #[tokio::test]
    async fn a_proxy_403_while_a_result_is_sent_still_delivers_it() {
        let dir = tempfile::tempdir().unwrap();
        let steps = vec![Step::Calls(vec![sh("c1", "echo one")])];
        let (script, host, handle) = start_refused(steps, &[("done", 3)], dir.path()).await;
        until("done", || !dones(&script).is_empty()).await;
        let finished = dones(&script);
        assert_eq!(finished.len(), 1, "{finished:?}");
        // The real result, not the "too large to deliver" fallback.
        assert_eq!(exited(&finished[0].1), Some(crate::process::Exit::Code(0)));
        assert_eq!(
            attempts(&script, "done c1"),
            4,
            "three refusals, then an ack"
        );
        assert!(!handle.is_finished());
        stop(&host, handle).await;
    }

    /// Which way an answer goes, and what the log says about it.
    fn verdict(status: u16, content_type: &str, text: &str) -> (&'static str, String) {
        match classify(status, content_type, text) {
            Ok(()) => ("ok", String::new()),
            Err(Failure::Retry(why)) => ("retry", why),
            Err(Failure::Conflict) => ("conflict", String::new()),
            Err(Failure::Gone) => ("gone", String::new()),
            Err(Failure::TooLarge(why)) => ("too large", why),
            Err(Failure::Fatal(why)) => ("fatal", why),
        }
    }

    #[test]
    fn only_the_daemons_own_refusal_stops_the_host() {
        let json = "application/json";
        let token = r#"{"error":"a valid host token is required"}"#;
        let protocol = r#"{"error":"protocol 2 is not supported, use 1"}"#;
        let limit = "Failed to buffer the request body: length limit exceeded";
        let json_limit = format!(r#"{{"error":"{limit}"}}"#);
        let cases = [
            (200, json, "{}", "ok"),
            (401, json, token, "fatal"),
            (426, json, protocol, "fatal"),
            (413, json, json_limit.as_str(), "fatal"),
            (403, "text/html", PROXY_PAGE, "retry"),
            (401, "", "", "retry"),
            (426, "text/plain", "upgrade", "retry"),
            (413, "text/plain; charset=utf-8", limit, "too large"),
            (409, json, protocol, "conflict"),
            (410, json, protocol, "gone"),
            // JSON that is not the daemon's error is not its refusal.
            (403, json, r#"["x"]"#, "retry"),
            (403, json, r#"{"message":"denied"}"#, "retry"),
        ];
        for (status, content_type, text, expected) in cases {
            let (kind, _) = verdict(status, content_type, text);
            assert_eq!(kind, expected, "{status} {content_type} {text}");
        }
    }

    #[test]
    fn the_log_says_whose_refusal_it_was() {
        let token = r#"{"error":"a valid host token is required"}"#;
        let (_, why) = verdict(401, "application/json", token);
        assert_eq!(
            why,
            "the daemon refused the host (401): a valid host token is required"
        );
        let (_, why) = verdict(403, "text/html", PROXY_PAGE);
        assert_eq!(
            why,
            format!(
                "status 403 not from the daemon (text/html, {} bytes: \"403 Forbidden\")",
                PROXY_PAGE.len()
            )
        );
        let page = format!(
            "<html><head><title>502 Bad Gateway</title></head><body>{}</body></html>",
            "x".repeat(10_000)
        );
        let (kind, why) = verdict(502, "text/html", &page);
        assert_eq!(kind, "retry");
        assert!(why.contains("502 Bad Gateway") && why.len() < 150, "{why}");
        assert!(!why.contains("xxxx"), "{why}");
    }

    #[test]
    fn a_long_refusal_is_quoted_short() {
        let line = "y".repeat(500);
        let said = summary("text/plain", &line);
        assert!(said.len() < 150, "{said}");
        assert!(said.starts_with("text/plain, 500 bytes: "), "{said}");
    }

    #[test]
    fn a_long_outage_waits_the_longest_pause() {
        let mut link = Link::new(Tuning::default());
        let pauses: Vec<_> = (0..20).map(|_| link.failed("refused")).collect();
        assert!(pauses.iter().all(|p| *p <= RETRY_MAX));
        assert!(pauses[10..].iter().all(|p| *p == RETRY_MAX));
    }

    #[tokio::test]
    async fn the_root_is_created_and_symbolic_links_are_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, dir.path().join("alias")).unwrap();
        let root = Root::open(&dir.path().join("alias/new")).await.unwrap();
        assert!(real.join("new").is_dir());
        assert_eq!(root.resolve(Path::new("")).await.unwrap(), root.0);
        let nested = root.resolve(Path::new("x/y")).await.unwrap();
        assert_eq!(nested, root.0.join("x/y"));
        assert!(root.resolve(Path::new("/")).await.is_err());
        assert!(root.resolve(Path::new("x/../y")).await.is_err());
        std::os::unix::fs::symlink("/nonexistent-target", root.0.join("dangling")).unwrap();
        assert!(root.resolve(Path::new("dangling/f")).await.is_err());
        assert!(root.resolve_inside(Path::new("")).await.is_err());
    }

    #[test]
    fn plain_http_is_only_for_loopback() {
        let ok = [
            "https://amaru.example.com",
            "http://localhost:8765",
            "http://127.0.0.1/x",
            "http://[::1]:80",
        ];
        for url in ok {
            assert!(check_url(url).is_ok(), "{url}");
        }
        let bad = [
            "http://amaru.example.com",
            "http://10.0.0.1",
            "http://localhost@evil.com",
            "ftp://x",
        ];
        for url in bad {
            assert!(check_url(url).is_err(), "{url}");
        }
    }

    #[tokio::test]
    async fn a_long_line_is_sent_alone() {
        let dir = tempfile::tempdir().unwrap();
        // The long line is printed by the shell, not passed as an argument:
        // `execve` refuses a single argument above MAX_ARG_STRLEN (128 KiB),
        // well under `LINES_SIZE_LIMIT`.
        let script = format!(
            "printf '%*s\\n' {} '' | tr ' ' x; echo short",
            LINES_SIZE_LIMIT + 1
        );
        let steps = vec![Step::Calls(vec![sh("c1", &script)])];
        let (script_state, host, handle) = start(steps, dir.path()).await;
        until("done", || !dones(&script_state).is_empty()).await;
        let exit = exited(&dones(&script_state)[0].1);
        assert_eq!(exit, Some(crate::process::Exit::Code(0)), "the shell ran");
        let out = output(&script_state);
        let big_alone = out
            .iter()
            .any(|(_, lines)| lines.len() == 1 && lines[0].len() > LINES_SIZE_LIMIT);
        assert!(
            big_alone,
            "expected the long line in a batch by itself: {out:?}"
        );
        stop(&host, handle).await;
    }

    #[test]
    fn transport_uses_the_platform_certificate_store() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::new("https://example.com", "mac1", dir.path(), "tok").unwrap();
        let transport = Transport::new(&config);
        let tls = transport.agent.config().tls_config();
        assert!(
            matches!(tls.root_certs(), ureq::tls::RootCerts::PlatformVerifier),
            "expected PlatformVerifier, got {:?}",
            tls.root_certs()
        );
    }

    #[test]
    fn the_pause_doubles_up_to_the_limit_and_starts_over() {
        let mut backoff = Backoff::new(Tuning::default());
        let pauses: Vec<_> = (0..7).map(|_| backoff.failed().as_secs()).collect();
        assert_eq!(pauses, [1, 2, 4, 8, 16, 30, 30]);
        backoff.reset();
        assert_eq!(backoff.failed().as_secs(), 1);
    }
}
