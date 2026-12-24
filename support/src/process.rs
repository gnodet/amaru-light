//! Running child processes with streaming output, timeouts and cancellation.
//!
//! Each child runs in its own process group. On timeout, cancellation or
//! exit the whole group is killed, so tools an agent started in the
//! background cannot outlive it.

use anyhow::{Context, Result};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdout, Command},
    sync::{Notify, watch},
};

/// Environment variables set on the web page (secrets), given to every
/// process the daemon starts. The daemon's own environment wins: a variable
/// it was started with is never replaced.
static SHARED_ENV: RwLock<BTreeMap<String, String>> = RwLock::new(BTreeMap::new());

/// Replace the variables every child process gets.
pub fn share_env(vars: BTreeMap<String, String>) {
    // A writer that panicked cannot leave the map half-written: the
    // whole map is replaced at once.
    *SHARED_ENV.write().unwrap_or_else(PoisonError::into_inner) = vars;
}

/// A variable of the daemon's environment, else one set on the web page.
/// Empty values count as unset.
pub fn env_var(name: &str) -> Option<String> {
    let own = std::env::var(name).ok();
    let shared = SHARED_ENV.read().unwrap_or_else(PoisonError::into_inner);
    pick(own, shared.get(name))
}

/// The daemon's own value when it has one, else the shared one.
fn pick(own: Option<String>, shared: Option<&String>) -> Option<String> {
    let set = |v: &String| !v.trim().is_empty();
    own.filter(set)
        .or_else(|| shared.filter(|v| set(v)).cloned())
}

/// The host of public GitHub.
pub const DEFAULT_GITHUB_HOST: &str = "github.com";

/// The GitHub instance that every `gh` the daemon or an agent starts talks
/// to, when it is not github.com. Set once, at the start, from
/// `github_host`.
static GITHUB_HOST: RwLock<Option<String>> = RwLock::new(None);

/// Point every `gh` that child processes run at `host`.
pub fn share_github_host(host: &str) {
    let host = (!host.eq_ignore_ascii_case(DEFAULT_GITHUB_HOST)).then(|| host.to_owned());
    *GITHUB_HOST.write().unwrap_or_else(PoisonError::into_inner) = host;
}

/// What `gh` needs to reach the GitHub instance set with
/// [`share_github_host`]: nothing for github.com.
fn github_env() -> BTreeMap<String, String> {
    let host = GITHUB_HOST
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    host.map(|host| github_env_for(&host, &env_var))
        .unwrap_or_default()
}

/// `GH_HOST`, and for a GitHub Enterprise Server host the bot's token as
/// `GH_ENTERPRISE_TOKEN`: `gh` reads `GH_TOKEN` only for github.com and
/// `*.ghe.com`. A token set for the enterprise host itself wins.
fn github_env_for(host: &str, var: &dyn Fn(&str) -> Option<String>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([("GH_HOST".to_owned(), host.to_owned())]);
    let has_own = ["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]
        .iter()
        .any(|name| var(name).is_some());
    if is_enterprise_server(host)
        && !has_own
        && let Some(token) = var("GH_TOKEN").or_else(|| var("GITHUB_TOKEN"))
    {
        env.insert("GH_ENTERPRISE_TOKEN".to_owned(), token);
    }
    env
}

/// Whether `gh` treats `host` as GitHub Enterprise Server, as it does every
/// host but github.com, `*.ghe.com` and `github.localhost`.
fn is_enterprise_server(host: &str) -> bool {
    let name = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    !(name == "github.com" || name == "github.localhost" || name.ends_with(".ghe.com"))
}

/// What every child process gets on top of the daemon's environment: the
/// shared variables, then what `gh` needs for the GitHub instance.
pub fn child_env() -> BTreeMap<String, String> {
    let mut env = shared_env();
    env.extend(github_env());
    env
}

/// The shared variables the daemon's environment does not already set.
fn shared_env() -> BTreeMap<String, String> {
    SHARED_ENV
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|(name, _)| std::env::var_os(name).is_none())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Bytes of stderr kept for error messages.
pub const STDERR_TAIL: usize = 32_000;

/// How long output is still read once the process has ended. A descendant
/// that left the process group (with `setsid`, for example) can keep the
/// pipes open for as long as it lives; the run must not wait for it.
const DRAIN: Duration = Duration::from_secs(2);

/// How long a process may stay after its last word ([`Line::Last`]).
const LINGER: Duration = Duration::from_secs(10);

/// What a line of a process says about how far it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    /// It works.
    Progress,
    /// It is still there, and no further: `Spec::idle` goes on counting.
    Waiting,
    /// It prints something that says neither. It is not silent.
    Noise,
    /// It is done, and only has to exit. Something it started may keep it from
    /// that, so it is stopped after [`LINGER`] and counts as ended well. A
    /// line that shows progress or waiting takes this back: it goes on.
    Last,
}

/// What to run.
#[derive(Clone, Debug, Default)]
pub struct Spec {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Variables the process does not get, whoever sets them.
    pub without: Vec<String>,
    pub cwd: PathBuf,
    /// Written to stdin, which is then closed.
    pub stdin: Option<String>,
    pub timeout: Duration,
    /// Stop the process once it prints nothing on stdout for this long.
    pub idle: Option<Duration>,
    /// Replace what is not UTF-8 on stdout instead of failing. Only for text
    /// that is read, never for a name or a value that is used.
    pub lossy: bool,
    /// The most bytes of stdout to read. A process that prints more is killed,
    /// and the run fails with [`TooLong`].
    pub max_stdout: Option<u64>,
}

/// A process printed more than [`Spec::max_stdout`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooLong(pub u64);

impl std::fmt::Display for TooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the output is larger than {} bytes", self.0)
    }
}

impl std::error::Error for TooLong {}

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Exit {
    Code(i32),
    /// Killed by a signal.
    Signal,
    TimedOut,
    /// Printed nothing for longer than `Spec::idle`.
    Stalled,
    Cancelled,
}

#[derive(Clone, Debug)]
pub struct Output {
    pub exit: Exit,
    /// The last part of stderr.
    pub stderr: String,
}

impl Output {
    pub const fn success(&self) -> bool {
        matches!(self.exit, Exit::Code(0))
    }
}

/// The server a command talks to could not be reached, or never answered: no
/// name resolution, no route, a refused or dropped connection. It
/// says nothing about what was asked, so asking again later is right however
/// often it happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unreachable(pub String);

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unreachable {}

/// Whether `error` comes from an [`Unreachable`] server.
pub fn is_unreachable(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|e| e.downcast_ref::<Unreachable>().is_some())
}

/// A command that calls a server ran out of its time limit. That may be the
/// network or one slow request, so it is not [`Unreachable`] by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutOfTime(pub String);

impl std::fmt::Display for OutOfTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OutOfTime {}

/// Whether `error` comes from a command that ran [`OutOfTime`].
pub fn is_out_of_time(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|e| e.downcast_ref::<OutOfTime>().is_some())
}

/// How `gh` (Go), git, ssh and curl say that they got no connection, in lower
/// case.
const NO_CONNECTION: [&str; 17] = [
    "error connecting to",
    "could not resolve host",
    "could not resolve proxy",
    "no such host",
    "name or service not known",
    "temporary failure in name resolution",
    "failed to connect",
    "could not connect",
    "connection refused",
    "connection reset",
    "connection timed out",
    "operation timed out",
    "timeout was reached",
    "i/o timeout",
    "handshake timeout",
    "network is unreachable",
    "no route to host",
];

/// Whether a network tool's own error text says that it got no connection.
/// Only for text the tool wrote itself: a server's answer or a hook's output
/// may hold the same words about something else.
pub fn says_no_connection(text: &str) -> bool {
    let text = text.to_lowercase();
    NO_CONNECTION.iter().any(|said| text.contains(said))
}

/// A cancellation signal shared by everything working on one ticket.
pub type Cancel = watch::Receiver<bool>;

/// Keep the last `limit` bytes of `text`, on a character boundary.
pub fn tail(text: &str, limit: usize) -> String {
    let start = text.len().saturating_sub(limit);
    let start = (start..=text.len())
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(text.len());
    text[start..].to_owned()
}

/// The process group of a child of [`spawn`], for signals to all of it.
#[derive(Clone, Copy)]
struct Group(Option<Pid>);

impl Group {
    /// To be asked before the child is waited for: its id is gone after that,
    /// while others of its group can still run.
    fn of(child: &Child) -> Self {
        let id = child.id().and_then(|id| i32::try_from(id).ok());
        Self(id.map(Pid::from_raw))
    }

    fn signal(self, signal: Signal) {
        if let Some(group) = self.0 {
            // The group may already be gone; there is nothing to do then.
            let _ = killpg(group, signal);
        }
    }
}

/// Kills a process group when it is dropped, also when that is because nobody
/// waits for the run any more: `kill_on_drop` ends only the child itself.
struct KillOnDrop(Group);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        self.0.signal(Signal::SIGKILL);
    }
}

/// Kill a child that still runs, and all of its process group.
pub fn kill_group(child: &Child) {
    Group::of(child).signal(Signal::SIGKILL);
}

/// End a process that stays open: ask its group first, so that it can stop what
/// it started in another group, and kill what is left of the group soon after.
async fn end_group(child: &mut Child) {
    let group = Group::of(child);
    group.signal(Signal::SIGTERM);
    let _ = tokio::time::timeout(DRAIN, child.wait()).await;
    group.signal(Signal::SIGKILL);
}

async fn spawn(spec: &Spec) -> Result<Child> {
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .envs(child_env())
        .envs(&spec.env)
        .env_remove("AMARU_HOST_TOKEN")
        .current_dir(&spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    for name in &spec.without {
        command.env_remove(name);
    }
    start(&mut command, &spec.program).await
}

/// Where `command` is: itself when it is a path, or else the first program with
/// that name in the folders of `path`. `None` when there is none to start.
pub fn find(command: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    if command.contains('/') {
        return is_program(Path::new(command)).then(|| command.into());
    }
    let folders = path.map(std::env::split_paths).into_iter().flatten();
    folders
        .map(|folder| folder.join(command))
        .find(|file| is_program(file))
}

fn is_program(file: &Path) -> bool {
    // One that cannot be read cannot be started either.
    file.metadata()
        .is_ok_and(|found| found.is_file() && found.permissions().mode() & 0o111 != 0)
}

/// The variable a system may need to find the libraries of a program.
const LIBRARIES: &str = "LD_LIBRARY_PATH";

/// Start a process that is not trusted with anything: it gets none of the
/// daemon's environment and no secret. The caller talks to it over its stdin
/// and stdout; it is killed when the child is dropped.
pub async fn spawn_bare(program: &str, args: &[&str]) -> Result<Child> {
    let mut command = Command::new(program);
    command
        .args(args)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    if let Some(path) = std::env::var_os(LIBRARIES) {
        command.env(LIBRARIES, path);
    }
    start(&mut command, program).await
}

/// Start the process. A script that was just written can still be open for
/// writing in a child forked meanwhile by another thread (until that child
/// execs), and `exec` then fails with "Text file busy"; that passes, so it is
/// retried a few times.
async fn start(command: &mut Command, program: &str) -> Result<Child> {
    let mut attempt = 0;
    loop {
        match command.spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 5 => {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(20 * attempt)).await;
            }
            other => return other.with_context(|| format!("cannot start {program}")),
        }
    }
}

async fn pump(
    stdout: ChildStdout,
    spec: &Spec,
    on_line: &mut (dyn FnMut(&str) + Send),
) -> Result<()> {
    // One byte more tells a full output from one that goes on.
    let most = spec
        .max_stdout
        .map_or(u64::MAX, |max| max.saturating_add(1));
    let mut reader = BufReader::new(stdout.take(most));
    let mut read = Vec::new();
    while reader.read_until(b'\n', &mut read).await? > 0 {
        // Before the text is decoded: the cut may be inside a character.
        if let Some(max) = spec.max_stdout
            && reader.get_ref().limit() == 0
        {
            return Err(TooLong(max).into());
        }
        let line = read.strip_suffix(b"\n").unwrap_or(&read);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if spec.lossy {
            on_line(&String::from_utf8_lossy(line));
        } else {
            on_line(std::str::from_utf8(line)?);
        }
        read.clear();
    }
    Ok(())
}

/// Wait until `cancel` says to stop; for ever without one.
pub async fn cancelled(cancel: Option<Cancel>) {
    let Some(mut cancel) = cancel else {
        return std::future::pending().await;
    };
    // A dropped sender means nobody can cancel any more.
    if cancel.wait_for(|stop| *stop).await.is_err() {
        std::future::pending::<()>().await;
    }
}

type IoTasks = (
    ChildStdout,
    tokio::task::JoinHandle<()>,
    tokio::task::JoinHandle<String>,
);

/// Start feeding stdin and collecting stderr in the background.
fn start_io(child: &mut Child, input: String) -> Result<IoTasks> {
    let mut stdin = child.stdin.take().context("missing stdin")?;
    let stdout = child.stdout.take().context("missing stdout")?;
    let mut stderr = child.stderr.take().context("missing stderr")?;
    let feeder = tokio::spawn(async move {
        // An agent may exit without reading all of its input.
        let _ = stdin.write_all(input.as_bytes()).await;
    });
    let errors = tokio::spawn(async move {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text).await;
        text
    });
    Ok((stdout, feeder, errors))
}

/// When a process last showed progress, and whether it said it is done.
struct Pace {
    start: Instant,
    /// When the latest line that counts arrived, in milliseconds after `start`.
    last: AtomicU64,
    done: AtomicBool,
    /// When it said so, like `last`.
    done_at: AtomicU64,
    said_done: Notify,
}

impl Pace {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            last: AtomicU64::new(0),
            done: AtomicBool::new(false),
            done_at: AtomicU64::new(0),
            said_done: Notify::new(),
        }
    }

    fn saw(&self, line: Line) {
        let now = millis_since(self.start);
        if line != Line::Waiting {
            self.last.store(now, Ordering::Relaxed);
        }
        if line != Line::Noise {
            self.done.store(line == Line::Last, Ordering::Relaxed);
        }
        if line == Line::Last {
            self.done_at.store(now, Ordering::Relaxed);
            self.said_done.notify_one();
        }
    }

    /// Resolve once the process stayed [`LINGER`] after its last word.
    async fn lingered(&self) {
        loop {
            while self.done.load(Ordering::Relaxed) {
                let since = Duration::from_millis(self.done_at.load(Ordering::Relaxed));
                let stayed = (self.start + since).elapsed();
                if stayed >= LINGER {
                    return;
                }
                tokio::time::sleep(LINGER - stayed).await;
            }
            self.said_done.notified().await;
        }
    }
}

/// Resolve once nothing was printed for `idle`; never without a limit.
/// `last` is when the latest line arrived, in milliseconds after `start`.
async fn silent(idle: Option<Duration>, start: Instant, last: &AtomicU64) {
    let Some(idle) = idle else {
        return std::future::pending().await;
    };
    loop {
        let seen = start + Duration::from_millis(last.load(Ordering::Relaxed));
        let quiet = seen.elapsed();
        if quiet >= idle {
            return;
        }
        tokio::time::sleep(idle - quiet).await;
    }
}

/// Run `spec`, passing every stdout line to `on_line` as it arrives.
///
/// The run ends when the process exits, not when its output closes: a
/// descendant outside the process group may hold the pipes for much longer.
pub async fn run(
    spec: &Spec,
    cancel: Option<Cancel>,
    on_line: &mut (dyn FnMut(&str) + Send),
) -> Result<Output> {
    run_watched(spec, cancel, &mut |line| {
        on_line(line);
        Line::Progress
    })
    .await
}

/// Like [`run`], but `on_line` tells what a line shows. Every line but a
/// [`Line::Waiting`] one counts for `Spec::idle`: a CLI that keeps printing
/// that it is reconnecting is still stuck.
pub async fn run_watched(
    spec: &Spec,
    cancel: Option<Cancel>,
    on_line: &mut (dyn FnMut(&str) -> Line + Send),
) -> Result<Output> {
    let mut child = spawn(spec).await?;
    let group = KillOnDrop(Group::of(&child));
    let (stdout, feeder, mut errors) =
        start_io(&mut child, spec.stdin.clone().unwrap_or_default())?;
    let ended = Box::pin(watch_child(&mut child, stdout, spec, cancel, on_line)).await;
    // Also when it exited by itself: what it left in the background ends here.
    drop(group);
    feeder.abort();
    // Reap a killed process so that it does not stay as a zombie; one that
    // exited is reaped already, and this returns at once.
    let _ = tokio::time::timeout(DRAIN, child.wait()).await;
    let stderr = match tokio::time::timeout(DRAIN, &mut errors).await {
        Ok(text) => text.unwrap_or_default(),
        Err(_) => {
            errors.abort();
            String::new()
        }
    };
    let stderr = tail(&stderr, STDERR_TAIL);
    ended.map(|exit| Output { exit, stderr })
}

/// The process ended by itself.
const fn exited(ended: &Result<Exit>) -> bool {
    matches!(ended, Ok(Exit::Code(_) | Exit::Signal))
}

fn millis_since(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Pass on stdout until the process exits, times out, falls silent, stays after
/// its last word or is cancelled.
async fn watch_child(
    child: &mut Child,
    stdout: ChildStdout,
    spec: &Spec,
    cancel: Option<Cancel>,
    on_line: &mut (dyn FnMut(&str) -> Line + Send),
) -> Result<Exit> {
    let pace = Pace::new();
    let mut seen = |line: &str| pace.saw(on_line(line));
    let mut pumping = Box::pin(pump(stdout, spec, &mut seen));
    let mut deadline = Box::pin(tokio::time::sleep(spec.timeout));
    let mut closed = false;
    let ended = loop {
        tokio::select! {
            read = &mut pumping, if !closed => match read {
                Ok(()) => closed = true,
                Err(e) => break Err(e),
            },
            status = child.wait() => break Ok(status?.code().map_or(Exit::Signal, Exit::Code)),
            () = &mut deadline => break Ok(Exit::TimedOut),
            () = silent(spec.idle, pace.start, &pace.last) => break Ok(Exit::Stalled),
            // It said that it is done: what it left running does not count.
            () = pace.lingered() => {
                end_group(child).await;
                return Ok(Exit::Code(0));
            }
            () = cancelled(cancel.clone()) => break Ok(Exit::Cancelled),
        }
    };
    if exited(&ended) && !closed {
        // Read what is left; give up when a descendant keeps the pipe open.
        if let Ok(Err(e)) = tokio::time::timeout(DRAIN, &mut pumping).await {
            return Err(e);
        }
    }
    ended
}

/// Run a shell command and return its exit and the tail of its combined output.
pub async fn shell(
    command: &str,
    cwd: PathBuf,
    timeout: Duration,
    cancel: Option<Cancel>,
) -> Result<(Exit, String)> {
    let spec = Spec {
        program: "sh".into(),
        args: vec!["-c".into(), format!("exec 2>&1; {command}")],
        cwd,
        timeout,
        ..Spec::default()
    };
    let mut text = String::new();
    let output = run(&spec, cancel, &mut |line| {
        text.push_str(line);
        text.push('\n');
    })
    .await?;
    Ok((output.exit, tail(&text, STDERR_TAIL)))
}

/// Run a program to completion and return its stdout; fail on a non-zero exit.
pub async fn capture(
    program: &str,
    args: &[&str],
    cwd: &std::path::Path,
    timeout: Duration,
) -> Result<String> {
    let spec = Spec {
        program: program.into(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        cwd: cwd.to_path_buf(),
        timeout,
        ..Spec::default()
    };
    capture_spec(&spec).await
}

/// As [`capture`], for a process that also needs an environment or input.
pub async fn capture_spec(spec: &Spec) -> Result<String> {
    let mut text = String::new();
    let output = run(spec, None, &mut |line| {
        text.push_str(line);
        text.push('\n');
    })
    .await?;
    if !output.success() {
        anyhow::bail!(
            "{} {} failed ({:?}): {}",
            spec.program,
            spec.args.join(" "),
            output.exit,
            output.stderr.trim()
        );
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_daemons_environment_wins_over_secrets() {
        let shared = "stored".to_owned();
        let pick = |own: Option<&str>, shared| pick(own.map(str::to_owned), shared);
        assert_eq!(pick(Some("own"), Some(&shared)).as_deref(), Some("own"));
        assert_eq!(pick(Some(" "), Some(&shared)).as_deref(), Some("stored"));
        assert_eq!(pick(None, Some(&shared)).as_deref(), Some("stored"));
        assert_eq!(pick(None, None), None);
    }

    #[test]
    fn gh_reaches_an_enterprise_server_with_the_bots_token() {
        let vars = |set: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                set.iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        let token = vars(&[("GH_TOKEN", "bot")]);
        let env = github_env_for("github.example.com", &token);
        assert_eq!(env["GH_HOST"], "github.example.com");
        assert_eq!(env["GH_ENTERPRISE_TOKEN"], "bot");
        // A port is part of the host; the token still goes with it.
        let env = github_env_for("git.corp:8443", &token);
        assert_eq!(env["GH_ENTERPRISE_TOKEN"], "bot");
        // gh reads GH_TOKEN itself for GitHub Enterprise Cloud and simhub.
        for host in ["acme.ghe.com", "github.localhost"] {
            let env = github_env_for(host, &token);
            assert_eq!(env["GH_HOST"], host);
            assert!(!env.contains_key("GH_ENTERPRISE_TOKEN"), "{host}");
        }
        // A token of the enterprise host's own is kept.
        let own = vars(&[("GH_TOKEN", "bot"), ("GH_ENTERPRISE_TOKEN", "own")]);
        let env = github_env_for("github.example.com", &own);
        assert!(!env.contains_key("GH_ENTERPRISE_TOKEN"));
    }

    use super::*;

    #[test]
    fn an_unreachable_server_is_told_through_added_context() {
        let error = anyhow::Error::from(Unreachable("no route".into())).context("cannot fetch");
        assert!(is_unreachable(&error));
        assert_eq!(format!("{error:#}"), "cannot fetch: no route");
        // The same words without the type may come from anywhere.
        assert!(!is_unreachable(&anyhow::anyhow!("connection refused")));
    }

    fn sh(script: &str, timeout_ms: u64) -> Spec {
        Spec {
            program: "sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: std::env::temp_dir(),
            stdin: Some("hello".into()),
            timeout: Duration::from_millis(timeout_ms),
            ..Spec::default()
        }
    }

    // The daemon's environment reaches every child; an account's runtime sets
    // the variable to empty, which must win over it (`use_account`). Shared
    // variables stand in for the daemon's here.
    #[tokio::test]
    async fn a_runtime_value_overrides_the_daemons_xdg_variable() {
        share_env(BTreeMap::from([(
            "XDG_DATA_HOME".to_owned(),
            "/shared".to_owned(),
        )]));
        let mut spec = sh("printf '[%s]' \"$XDG_DATA_HOME\"", 5000);
        spec.env.insert("XDG_DATA_HOME".into(), String::new());
        let out = capture_spec(&spec).await;
        share_env(BTreeMap::new());
        assert_eq!(out.unwrap().trim(), "[]");
    }

    #[tokio::test]
    async fn a_process_does_not_get_the_variables_it_goes_without() {
        // Not a shell: some set a PATH of their own when they have none.
        let mut spec = sh("", 5_000);
        (spec.program, spec.args) = ("/usr/bin/env".into(), Vec::new());
        spec.env = [("OWN", "x"), ("KEPT", "y")]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .into();
        // One of the daemon's environment, and one of the process's own.
        spec.without = vec!["PATH".into(), "OWN".into()];
        let mut lines = Vec::new();
        let output = run(&spec, None, &mut |l| lines.push(l.to_owned())).await;
        assert!(output.unwrap().success());
        let has = |name| lines.iter().any(|l| l.starts_with(name));
        assert_eq!(["PATH=", "OWN=", "KEPT="].map(has), [false, false, true]);
    }

    #[tokio::test]
    async fn a_bare_process_gets_no_environment() {
        let child = spawn_bare("/bin/sh", &["-c", "echo \"[$HOME$AMARU_CONFIG]\"; pwd"]).await;
        let output = child.unwrap().wait_with_output().await.unwrap();
        assert_eq!(String::from_utf8(output.stdout).unwrap(), "[]\n/\n");
    }

    #[tokio::test]
    async fn streams_lines_and_feeds_stdin() {
        let mut lines = Vec::new();
        let out = run(
            &sh("cat; echo; echo two; echo oops >&2", 5_000),
            None,
            &mut |l| {
                lines.push(l.to_owned());
            },
        )
        .await
        .unwrap();
        assert!(out.success());
        assert_eq!(lines, ["hello", "two"]);
        assert_eq!(out.stderr.trim(), "oops");
    }

    #[tokio::test]
    async fn reports_exit_codes() {
        let out = run(&sh("exit 3", 5_000), None, &mut |_| {}).await.unwrap();
        assert_eq!(out.exit, Exit::Code(3));
    }

    #[tokio::test]
    async fn times_out_and_kills_the_group() {
        let started = Instant::now();
        let out = run(&sh("sleep 30 & sleep 30", 100), None, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(out.exit, Exit::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn ends_what_a_process_left_in_the_background() {
        for code in [0, 3] {
            let name = format!("amaru-left-{}-{code}", std::process::id());
            let left = std::env::temp_dir().join(name);
            let task = format!("(sleep 1; touch '{}') >/dev/null 2>&1 &", left.display());
            let spec = sh(&format!("{task} exit {code}"), 5_000);
            let out = run(&spec, None, &mut |_| {}).await.unwrap();
            assert_eq!(out.exit, Exit::Code(code));
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let went_on = std::fs::remove_file(&left).is_ok();
            assert!(!went_on, "the background task went on after exit {code}");
        }
    }

    #[tokio::test]
    async fn stops_when_cancelled() {
        let (tx, rx) = watch::channel(false);
        let task =
            tokio::spawn(async move { run(&sh("sleep 30", 30_000), Some(rx), &mut |_| {}).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        tx.send(true).unwrap();
        assert_eq!(task.await.unwrap().unwrap().exit, Exit::Cancelled);
    }

    #[tokio::test]
    async fn shell_merges_output() {
        let (exit, text) = shell(
            "echo out; echo err >&2; exit 1",
            std::env::temp_dir(),
            Duration::from_secs(5),
            None,
        )
        .await
        .unwrap();
        assert_eq!(exit, Exit::Code(1));
        assert_eq!(text, "out\nerr\n");
    }

    #[tokio::test]
    async fn ends_with_the_process_even_when_a_descendant_keeps_its_pipes() {
        let started = Instant::now();
        let mut lines = Vec::new();
        let out = run(&sh("setsid sleep 20 & echo hi", 20_000), None, &mut |l| {
            lines.push(l.to_owned());
        })
        .await
        .unwrap();
        assert!(out.success());
        assert_eq!(lines, ["hi"]);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn times_out_even_when_a_descendant_keeps_its_pipes() {
        let started = Instant::now();
        let out = run(&sh("setsid sleep 20 & sleep 30", 100), None, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(out.exit, Exit::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn stops_a_silent_process_but_not_a_chatty_one() {
        let quiet = Spec {
            idle: Some(Duration::from_millis(300)),
            ..sh("echo start; sleep 30", 20_000)
        };
        let started = Instant::now();
        let out = run(&quiet, None, &mut |_| {}).await.unwrap();
        assert_eq!(out.exit, Exit::Stalled);
        assert!(started.elapsed() < Duration::from_secs(10));
        let chatty = Spec {
            idle: Some(Duration::from_millis(300)),
            ..sh("for i in 1 2 3 4 5 6; do echo $i; sleep 0.1; done", 20_000)
        };
        assert!(run(&chatty, None, &mut |_| {}).await.unwrap().success());
    }

    #[tokio::test]
    async fn lines_that_show_no_progress_do_not_keep_a_process_alive() {
        let retrying = Spec {
            idle: Some(Duration::from_millis(300)),
            ..sh("while true; do echo retrying; sleep 0.05; done", 20_000)
        };
        let out = run_watched(&retrying, None, &mut |_| Line::Waiting)
            .await
            .unwrap();
        assert_eq!(out.exit, Exit::Stalled);
    }

    fn done(line: &str) -> Line {
        match line {
            "done" => Line::Last,
            "noise" => Line::Noise,
            _ => Line::Progress,
        }
    }

    #[tokio::test]
    async fn a_process_that_said_it_is_done_does_not_stay() {
        let staying = sh("echo done; while sleep 1; do echo noise; done", 50_000);
        let started = Instant::now();
        let out = run_watched(&staying, None, &mut done).await.unwrap();
        assert!(out.success());
        assert!(started.elapsed() >= LINGER);
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    /// It can stop what it started in a group of its own.
    #[tokio::test]
    async fn a_process_that_stays_is_asked_to_end_before_it_is_killed() {
        let script = "trap 'echo asked >&2; exit 0' TERM; echo done; while :; do sleep 0.2; done";
        let out = run_watched(&sh(script, 50_000), None, &mut done).await;
        let out = out.unwrap();
        assert!(out.success());
        assert!(out.stderr.contains("asked"), "{}", out.stderr);
    }

    #[tokio::test]
    async fn a_process_that_goes_on_after_its_last_word_is_let_go_on() {
        let seconds = LINGER.as_secs() + 1;
        let again = format!("echo done; echo more; sleep {seconds}; echo end; exit 3");
        let mut lines = Vec::new();
        let mut seen = |line: &str| {
            lines.push(line.to_owned());
            done(line)
        };
        let out = run_watched(&sh(&again, 50_000), None, &mut seen).await;
        assert_eq!(out.unwrap().exit, Exit::Code(3));
        assert_eq!(lines, ["done", "more", "end"]);
    }

    #[tokio::test]
    async fn a_run_that_nobody_waits_for_ends_with_its_descendants() {
        let folder = tempfile::tempdir().unwrap();
        let late = folder.path().join("late");
        let script = format!("(sleep 1; touch '{}') & echo begun; wait", late.display());
        let begun = tokio::sync::Notify::new();
        let spec = sh(&script, 50_000);
        let mut line = |_: &str| begun.notify_one();
        tokio::select! {
            out = run(&spec, None, &mut line) => unreachable!("{out:?}"),
            () = begun.notified() => {}
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!late.exists(), "what it started went on");
    }

    #[test]
    fn a_program_is_a_file_that_can_run() {
        use std::fs::{Permissions, create_dir, set_permissions, write};
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        for (name, mode) in [("claude", 0o755), ("notes", 0o644)] {
            write(at(name), "").unwrap();
            set_permissions(at(name), Permissions::from_mode(mode)).unwrap();
        }
        create_dir(at("bin")).unwrap();
        let path = std::env::join_paths([Path::new("/nowhere"), folder.path()]).unwrap();
        for (name, runs) in [
            ("claude", true),
            ("notes", false),
            ("bin", false),
            ("codex", false),
        ] {
            let found = runs.then(|| at(name));
            assert_eq!(find(name, Some(&path)), found, "{name}");
            assert_eq!(find(at(name).to_str().unwrap(), None), found, "{name}");
            assert_eq!(find(name, None), None, "{name}");
        }
    }

    #[tokio::test]
    async fn the_host_token_is_not_inherited() {
        let key = "AMARU_HOST_TOKEN";
        let spec = Spec {
            program: "sh".into(),
            args: vec!["-c".into(), format!("printenv {key} || echo ABSENT")],
            env: [(key.to_owned(), "secret-value".to_owned())].into(),
            cwd: std::env::temp_dir(),
            timeout: Duration::from_secs(5),
            ..Spec::default()
        };
        let mut lines = Vec::new();
        let out = run(&spec, None, &mut |l| lines.push(l.to_owned()))
            .await
            .unwrap();
        assert!(out.success());
        assert_eq!(lines, ["ABSENT"]);
    }

    #[test]
    fn tail_respects_char_boundaries() {
        assert_eq!(tail("abcdef", 3), "def");
        assert_eq!(tail("aé", 1), "");
        assert_eq!(tail("ab", 10), "ab");
    }
}
