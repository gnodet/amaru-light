//! Running child processes with streaming output, timeouts and cancellation.
//!
//! Each child runs in its own process group. On timeout, cancellation or
//! exit the whole group is killed, so tools an agent started in the
//! background cannot outlive it.

use anyhow::{Context, Result};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    process::Stdio,
    sync::{
        PoisonError, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdout, Command},
    sync::watch,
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

/// What to run.
#[derive(Clone, Debug, Default)]
pub struct Spec {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    /// Written to stdin, which is then closed.
    pub stdin: Option<String>,
    pub timeout: Duration,
    /// Stop the process once it prints nothing on stdout for this long.
    pub idle: Option<Duration>,
}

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

pub fn kill_group(child: &Child) {
    if let Some(pid) = child.id().and_then(|id| i32::try_from(id).ok()) {
        let group = nix::unistd::Pid::from_raw(pid);
        // The group may already be gone; there is nothing to do then.
        let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
    }
}

/// Start the process. A script that was just written can still be open for
/// writing in a child forked meanwhile by another thread (until that child
/// execs), and `exec` then fails with "Text file busy"; that passes, so it is
/// retried a few times.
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
    let mut attempt = 0;
    loop {
        match command.spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 5 => {
                attempt += 1;
                tokio::time::sleep(std::time::Duration::from_millis(20 * attempt)).await;
            }
            other => return other.with_context(|| format!("cannot start {}", spec.program)),
        }
    }
}

async fn pump(stdout: ChildStdout, on_line: &mut (dyn FnMut(&str) + Send)) -> Result<()> {
    let mut lines = BufReader::new(stdout).lines();
    while let Some(line) = lines.next_line().await? {
        on_line(&line);
    }
    Ok(())
}

async fn cancelled(cancel: Option<Cancel>) {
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
        true
    })
    .await
}

/// Like [`run`], but `on_line` tells whether a line shows progress. Only those
/// count for `Spec::idle`: a CLI that keeps printing that it is reconnecting
/// is still stuck.
pub async fn run_watched(
    spec: &Spec,
    cancel: Option<Cancel>,
    on_line: &mut (dyn FnMut(&str) -> bool + Send),
) -> Result<Output> {
    let mut child = spawn(spec).await?;
    let (stdout, feeder, mut errors) =
        start_io(&mut child, spec.stdin.clone().unwrap_or_default())?;
    let ended = Box::pin(watch_child(&mut child, stdout, spec, cancel, on_line)).await;
    kill_group(&child);
    feeder.abort();
    if !exited(&ended) {
        // Reap the killed process so it does not linger as a zombie.
        let _ = tokio::time::timeout(DRAIN, child.wait()).await;
    }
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

/// Pass on stdout until the process exits, times out, falls silent or is
/// cancelled.
async fn watch_child(
    child: &mut Child,
    stdout: ChildStdout,
    spec: &Spec,
    cancel: Option<Cancel>,
    on_line: &mut (dyn FnMut(&str) -> bool + Send),
) -> Result<Exit> {
    let start = Instant::now();
    let last = AtomicU64::new(0);
    let mut seen = |line: &str| {
        if on_line(line) {
            last.store(millis_since(start), Ordering::Relaxed);
        }
    };
    let mut pumping = Box::pin(pump(stdout, &mut seen));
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
            () = silent(spec.idle, start, &last) => break Ok(Exit::Stalled),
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
    let mut text = String::new();
    let output = run(&spec, None, &mut |line| {
        text.push_str(line);
        text.push('\n');
    })
    .await?;
    if !output.success() {
        anyhow::bail!(
            "{program} {} failed ({:?}): {}",
            args.join(" "),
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
        let pick = |own: Option<&str>, shared| super::pick(own.map(str::to_owned), shared);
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
        let env = super::github_env_for("github.example.com", &token);
        assert_eq!(env["GH_HOST"], "github.example.com");
        assert_eq!(env["GH_ENTERPRISE_TOKEN"], "bot");
        // A port is part of the host; the token still goes with it.
        let env = super::github_env_for("git.corp:8443", &token);
        assert_eq!(env["GH_ENTERPRISE_TOKEN"], "bot");
        // gh reads GH_TOKEN itself for GitHub Enterprise Cloud and simhub.
        for host in ["acme.ghe.com", "github.localhost"] {
            let env = super::github_env_for(host, &token);
            assert_eq!(env["GH_HOST"], host);
            assert!(!env.contains_key("GH_ENTERPRISE_TOKEN"), "{host}");
        }
        // A token of the enterprise host's own is kept.
        let own = vars(&[("GH_TOKEN", "bot"), ("GH_ENTERPRISE_TOKEN", "own")]);
        let env = super::github_env_for("github.example.com", &own);
        assert!(!env.contains_key("GH_ENTERPRISE_TOKEN"));
    }

    use super::*;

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
        let started = std::time::Instant::now();
        let out = run(&sh("sleep 30 & sleep 30", 100), None, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(out.exit, Exit::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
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
        let started = std::time::Instant::now();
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
        let started = std::time::Instant::now();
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
        let started = std::time::Instant::now();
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
        let out = run_watched(&retrying, None, &mut |_| false).await.unwrap();
        assert_eq!(out.exit, Exit::Stalled);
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
