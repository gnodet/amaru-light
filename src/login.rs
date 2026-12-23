//! Signing agent CLIs in from the web page.
//!
//! Amaru does not ship the agent CLIs, nor their accounts. It runs the
//! CLI's own sign-in command, shows its output (the link and code to open
//! on another device) and passes a line of input back when the CLI asks
//! for one. The CLI stores its credentials where it always does.

use crate::{
    process::{Exit, Spec},
    settings::AgentSettings,
    site::{HostGone, LocalSite, Site},
};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, Command},
    sync::Notify,
};

/// Output kept for each sign-in, from the end.
const MAX_OUTPUT: usize = 32 * 1024;
/// A sign-in still running after this long is stopped.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// How long the status command may take.
const STATUS_TIMEOUT: Duration = Duration::from_secs(20);

/// What the page shows of a sign-in.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct LoginView {
    pub running: bool,
    pub output: String,
    /// How the command ended, once it has.
    pub exit: Option<String>,
    pub started_at: String,
}

/// Whether an agent CLI is signed in.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct LoginStatus {
    /// `None` when the status command could not run.
    pub signed_in: Option<bool>,
    pub detail: String,
}

#[derive(Debug)]
struct Progress {
    output: Vec<u8>,
    exit: Option<String>,
    started_at: String,
    /// The API key passed to the sign-in, masked wherever the CLI echoes it.
    secret: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Login {
    progress: Mutex<Progress>,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    stop: Notify,
}

impl Login {
    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn append(&self, bytes: &[u8]) {
        let mut p = self.progress();
        p.output.extend_from_slice(bytes);
        if p.output.len() > MAX_OUTPUT {
            let cut = p.output.len() - MAX_OUTPUT;
            p.output.drain(..cut);
        }
    }

    pub(crate) fn view(&self) -> LoginView {
        let p = self.progress();
        let hide = |text: String| match p.secret.as_deref().filter(|s| !s.is_empty()) {
            Some(secret) => text.replace(secret, "[key hidden]"),
            None => text,
        };
        LoginView {
            running: p.exit.is_none(),
            output: hide(clean(&String::from_utf8_lossy(&p.output))),
            exit: p.exit.clone().map(hide),
            started_at: p.started_at.clone(),
        }
    }
}

/// The sign-ins started from the page, one at most per agent.
#[derive(Debug, Default)]
pub struct Logins {
    by_agent: Mutex<HashMap<String, Arc<Login>>>,
}

impl Logins {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Login>>> {
        self.by_agent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn find(&self, name: &str) -> Option<Arc<Login>> {
        self.map().get(name).cloned()
    }

    /// Start signing `name` in, stopping a sign-in already running for it.
    /// With `key`, run the API-key sign-in instead: the key goes to stdin,
    /// which is then closed. The key is never kept or shown.
    pub async fn start(
        &self,
        name: &str,
        agent: &AgentSettings,
        key: Option<&str>,
    ) -> Result<LoginView> {
        let args = match key {
            Some(_) => agent.key_login_args(),
            None => agent.login_args(),
        };
        if args.is_empty() {
            let how = if key.is_some() {
                "with an API key "
            } else {
                ""
            };
            bail!("signing in {how}from the page is turned off for agent {name}");
        }
        let login = self.run(name, command(agent, &args).stdin(Stdio::piped()))?;
        if let Some(key) = key {
            send_key(&login, key).await?;
        }
        Ok(login.view())
    }

    /// Run `cmd` for `name`, stopping the command already running for it, and
    /// keep its output for the page.
    pub(crate) fn run(&self, name: &str, cmd: &mut Command) -> Result<Arc<Login>> {
        self.run_then(name, cmd, None)
    }

    /// Like `run`, and once the command has finished well, run `then`
    /// before the page sees it end. `then` may add to the output; what it
    /// returns, when not empty, is added to how the command ended.
    pub(crate) fn run_then(
        &self,
        name: &str,
        cmd: &mut Command,
        then: Option<Then>,
    ) -> Result<Arc<Login>> {
        let line = format!("{cmd:?}");
        let child = cmd.spawn().with_context(|| format!("cannot run {line}"))?;
        let login = watch(child, then);
        if let Some(old) = self.map().insert(name.to_owned(), Arc::clone(&login)) {
            old.stop.notify_one();
        }
        Ok(login)
    }

    /// The latest sign-in for `name`, if any.
    pub fn get(&self, name: &str) -> Option<LoginView> {
        self.find(name).map(|l| l.view())
    }

    /// Send one line to the running sign-in, such as a pasted code.
    pub async fn input(&self, name: &str, text: &str) -> Result<()> {
        let login = self.find(name).context("no sign-in is running")?;
        let mut stdin = login.stdin.lock().await;
        let pipe = stdin.as_mut().context("the sign-in has ended")?;
        let line = format!("{}\n", text.trim_end_matches(['\r', '\n']));
        pipe.write_all(line.as_bytes()).await?;
        pipe.flush().await?;
        Ok(())
    }

    /// Stop the running sign-in for `name`.
    pub fn cancel(&self, name: &str) -> Result<()> {
        let login = self.find(name).context("no sign-in is running")?;
        login.stop.notify_one();
        Ok(())
    }
}

/// Write the key and close stdin, so that the CLI sees the end of input.
async fn send_key(login: &Login, key: &str) -> Result<()> {
    login.progress().secret = Some(key.trim().to_owned());
    let pipe = login.stdin.lock().await.take();
    let mut pipe = pipe.context("the sign-in has no input")?;
    let line = format!("{}\n", key.trim());
    pipe.write_all(line.as_bytes())
        .await
        .context("cannot pass the key to the sign-in")?;
    pipe.shutdown().await.ok();
    Ok(())
}

/// Run the agent's status command.
pub async fn status(agent: &AgentSettings) -> LoginStatus {
    let args = agent.status_args();
    if args.is_empty() {
        return LoginStatus {
            signed_in: None,
            detail: "no status command is set".to_owned(),
        };
    }
    let run = command(agent, &args).stdin(Stdio::null()).output();
    let (signed_in, detail) = match tokio::time::timeout(STATUS_TIMEOUT, run).await {
        Ok(Ok(out)) => {
            let text = [out.stdout, out.stderr].concat();
            let detail = clean(&String::from_utf8_lossy(&text));
            (status_from_output(out.status.success(), &detail), detail)
        }
        Ok(Err(e)) => (None, format!("cannot run {}: {e}", agent.command)),
        Err(_) => (None, format!("{} did not answer in time", agent.command)),
    };
    LoginStatus {
        signed_in,
        detail: tail(detail.trim(), 2_000),
    }
}

fn status_from_output(ok: bool, detail: &str) -> Option<bool> {
    let no_creds = detail
        .to_ascii_lowercase()
        .contains("no authenticated integrations");
    // Exit code 0 normally means signed in, but `opencode auth list` exits 0
    // and prints this message when no credentials are configured.
    if ok && no_creds {
        Some(false)
    } else {
        Some(ok)
    }
}

/// Whether an agent can take work, as the scheduler last found it.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Readiness {
    /// Signed in, or no status command is set to tell.
    pub ready: bool,
    pub detail: String,
    pub checked_at: String,
}

/// Ask the agent CLI whether it is signed in. A CLI that is not installed is
/// not ready; an installed one whose status command is turned off is; one whose status command fails,
/// cannot run or does not answer is not, because its turns would fail too.
pub async fn readiness(agent: &AgentSettings) -> Readiness {
    match readiness_at(&LocalSite, agent).await {
        Ok(found) => found,
        // The daemon's own machine is never gone; say so if it ever is.
        Err(e) => Readiness {
            ready: false,
            detail: format!("{e:#}"),
            checked_at: crate::db::now(),
        },
    }
}

/// [`readiness`] on `site`. On a remote host the status command runs there,
/// and a command that cannot start there means the CLI is not installed.
/// Only a host that went away is an error: it says nothing about the agent.
pub async fn readiness_at(site: &dyn Site, agent: &AgentSettings) -> Result<Readiness> {
    let (ready, detail) = if let Some(host) = site.host() {
        // The cloud credentials of a Vertex or Bedrock runtime are files and
        // variables of the host: the presence check below reads this
        // machine's, so it does not run for a host. Credentials the back end
        // rejects still show in the turn's output (`auth_failure`).
        remote_status(site, host, agent).await?
    } else {
        local_readiness(agent).await
    };
    Ok(Readiness {
        ready,
        detail,
        checked_at: crate::db::now(),
    })
}

/// Readiness on the daemon's own machine: the install, the status command
/// and the cloud credentials.
async fn local_readiness(agent: &AgentSettings) -> (bool, String) {
    let (mut ready, mut detail) = installed_readiness(agent).await;
    // A Vertex or Bedrock runtime is only ready with its cloud credentials in
    // place: `claude auth status` reports the provider and exits 0 regardless.
    if ready && let Some((present, cloud_detail)) = cloud_credentials(agent) {
        ready = present;
        detail = cloud_detail;
    }
    (ready, detail)
}

/// Run the status command on the host `host`: whether the agent is ready
/// there, and what the command said.
async fn remote_status(
    site: &dyn Site,
    host: &str,
    agent: &AgentSettings,
) -> Result<(bool, String)> {
    let args = agent.status_args();
    // With no status command, `--version` only tells whether the CLI starts.
    let probe = if args.is_empty() {
        vec!["--version".to_owned()]
    } else {
        args.clone()
    };
    let spec = Spec {
        program: agent.command.clone(),
        args: probe,
        env: agent.env.clone(),
        cwd: PathBuf::new(),
        timeout: STATUS_TIMEOUT,
        ..Spec::default()
    };
    match run_on(site, &spec).await? {
        Ok((exit, said)) => Ok(verdict(&agent.command, args.is_empty(), exit, &said)),
        Err(e) => {
            let cmd = &agent.command;
            let detail = format!("{cmd} is not installed on host {host}: {e}");
            Ok((false, detail))
        }
    }
}

/// What a status command's end says: ready or not, and why.
fn verdict(command: &str, unchecked: bool, exit: Exit, said: &str) -> (bool, String) {
    if exit == Exit::TimedOut {
        return (false, format!("{command} did not answer in time"));
    }
    if unchecked {
        return (true, "no status command is set".to_owned());
    }
    let signed_in = exit == Exit::Code(0);
    let detail = match (said.trim(), signed_in) {
        ("", true) => "signed in".to_owned(),
        ("", false) => "not signed in".to_owned(),
        (said, _) => tail(said, 2_000),
    };
    (signed_in, detail)
}

/// Run `spec` on `site`: how it ended and what it printed, or `Err` when it
/// could not start. Only a host that went away is a top-level error.
async fn run_on(site: &dyn Site, spec: &Spec) -> Result<Result<(Exit, String), anyhow::Error>> {
    let mut text = String::new();
    let run = site
        .run_watched(spec, None, &mut |line| {
            text.push_str(line);
            text.push('\n');
            true
        })
        .await;
    match run {
        Ok(output) => Ok(Ok((
            output.exit,
            clean(&format!("{text}{}", output.stderr)),
        ))),
        Err(e) if e.is::<HostGone>() => Err(e),
        Err(e) => Ok(Err(e)),
    }
}

/// Readiness from the install and the status command alone, before the cloud
/// credentials of a Vertex or Bedrock runtime are taken into account.
async fn installed_readiness(agent: &AgentSettings) -> (bool, String) {
    if !crate::install::installed(agent) {
        return (
            false,
            format!(
                "{} is not installed; install it on the Agents page",
                agent.command
            ),
        );
    }
    if agent.status_args().is_empty() {
        return (true, "no status command is set".to_owned());
    }
    let found = status(agent).await;
    let detail = if found.detail.is_empty() {
        match found.signed_in {
            Some(true) => "signed in".to_owned(),
            _ => "not signed in".to_owned(),
        }
    } else {
        found.detail
    };
    (found.signed_in == Some(true), detail)
}

/// Whether a runtime pointed at a cloud back end (Vertex AI or Bedrock) has
/// credentials it can use. `None` for a runtime that reaches the Anthropic
/// API directly, whose status command already tells.
///
/// This is a presence check, cheap and deterministic enough to run at every
/// readiness poll: it does not call `gcloud` or `aws`, so credentials that
/// exist but are expired or revoked still read as present here. Those surface
/// on the first turn, which [`auth_failure`] spots from the error in the
/// output. A runtime that needs the stronger, definitive check can point its
/// `login_status` at a script that runs, for example,
/// `gcloud auth application-default print-access-token` or
/// `aws sts get-caller-identity`.
fn cloud_credentials(agent: &AgentSettings) -> Option<(bool, String)> {
    if switched_on(agent, "CLAUDE_CODE_USE_VERTEX") {
        Some(vertex_credentials(agent))
    } else if switched_on(agent, "CLAUDE_CODE_USE_BEDROCK") {
        Some(bedrock_credentials(agent))
    } else {
        None
    }
}

/// Whether the Google application default credentials are in place for Vertex.
fn vertex_credentials(agent: &AgentSettings) -> (bool, String) {
    if let Some(path) = env_value(agent, "GOOGLE_APPLICATION_CREDENTIALS") {
        return if Path::new(&path).is_file() {
            (
                true,
                format!("signed in to Vertex AI (credentials at {path})"),
            )
        } else {
            (
                false,
                format!(
                    "not signed in to Vertex AI: GOOGLE_APPLICATION_CREDENTIALS is set to {path}, which does not exist"
                ),
            )
        };
    }
    if adc_file(agent).is_some_and(|f| f.is_file()) {
        return (
            true,
            "signed in to Vertex AI (application default credentials)".to_owned(),
        );
    }
    (
        false,
        "not signed in to Vertex AI: no Google application default credentials; run \
         `gcloud auth application-default login` or set GOOGLE_APPLICATION_CREDENTIALS"
            .to_owned(),
    )
}

/// The well-known application-default-credentials file, honouring
/// `CLOUDSDK_CONFIG` and `HOME`.
fn adc_file(agent: &AgentSettings) -> Option<PathBuf> {
    if let Some(config) = env_value(agent, "CLOUDSDK_CONFIG") {
        return Some(PathBuf::from(config).join("application_default_credentials.json"));
    }
    env_value(agent, "HOME")
        .map(|home| PathBuf::from(home).join(".config/gcloud/application_default_credentials.json"))
}

/// Whether AWS credentials are in place for Bedrock. Any of the usual sources
/// the AWS SDK resolves is enough: a Bedrock API key, long-lived access keys,
/// a named profile, a container or web-identity source, or a shared file.
fn bedrock_credentials(agent: &AgentSettings) -> (bool, String) {
    let set = |name: &str| env_value(agent, name).is_some();
    let file = |name: &str| env_value(agent, name).is_some_and(|f| Path::new(&f).is_file());
    let source = if set("AWS_BEARER_TOKEN_BEDROCK") {
        Some("API key")
    } else if set("AWS_ACCESS_KEY_ID") && set("AWS_SECRET_ACCESS_KEY") {
        Some("AWS access keys")
    } else if set("AWS_PROFILE")
        || set("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI")
        || set("AWS_CONTAINER_CREDENTIALS_FULL_URI")
    {
        Some("AWS credentials source")
    } else if file("AWS_WEB_IDENTITY_TOKEN_FILE") {
        Some("AWS web identity token")
    } else if aws_credential_files(agent).iter().any(|f| f.is_file()) {
        Some("AWS shared credentials")
    } else {
        None
    };
    match source {
        Some(how) => (true, format!("signed in to Bedrock ({how})")),
        None => (
            false,
            "not signed in to Bedrock: no AWS credentials; set AWS_ACCESS_KEY_ID and \
             AWS_SECRET_ACCESS_KEY, set AWS_PROFILE, or configure ~/.aws/credentials"
                .to_owned(),
        ),
    }
}

/// The shared AWS credentials and config files, honouring their environment
/// overrides and `HOME`.
fn aws_credential_files(agent: &AgentSettings) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Some(file) = env_value(agent, "AWS_SHARED_CREDENTIALS_FILE") {
        files.push(PathBuf::from(file));
    }
    if let Some(file) = env_value(agent, "AWS_CONFIG_FILE") {
        files.push(PathBuf::from(file));
    }
    if let Some(home) = env_value(agent, "HOME") {
        files.push(PathBuf::from(&home).join(".aws/credentials"));
        files.push(PathBuf::from(home).join(".aws/config"));
    }
    files
}

/// Markers in an agent turn's output that mean its cloud credentials were
/// rejected — missing, expired or revoked — rather than an ordinary error.
const AUTH_FAILURE_MARKERS: &[&str] = &[
    // Google Vertex AI / application default credentials.
    "could not load the default credentials",
    "default credentials were not found",
    "reauthentication is needed",
    "invalid_grant",
    // AWS / Bedrock.
    "unable to locate credentials",
    "the security token included in the request is expired",
    "expiredtoken",
    "the aws access key id you provided does not exist",
    "unrecognizedclientexception",
    "invalidclienttokenid",
    // Either back end: an expired or revoked OAuth/bearer token.
    "the access token is expired or revoked",
];

/// The first line of `text` that shows the credentials were rejected, if any.
/// A failed turn that carries one is treated as a sign-out, not an ordinary
/// error, so it waits for a sign-in instead of being retried with backoff.
pub fn auth_failure(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    if !AUTH_FAILURE_MARKERS.iter().any(|m| lower.contains(m)) {
        return None;
    }
    let line = text
        .lines()
        .find(|l| {
            let l = l.to_lowercase();
            AUTH_FAILURE_MARKERS.iter().any(|m| l.contains(m))
        })
        .unwrap_or_else(|| text.lines().next().unwrap_or_default());
    Some(tail(line.trim(), 300))
}

/// A credential-related variable as the agent process would see it: the
/// runtime's own `env` first, then the daemon's environment and the shared
/// secrets set on the web page. Empty values count as unset.
fn env_value(agent: &AgentSettings, name: &str) -> Option<String> {
    agent
        .env
        .get(name)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .or_else(|| crate::process::env_var(name))
}

/// Whether a boolean runtime switch such as `CLAUDE_CODE_USE_VERTEX` is on.
fn switched_on(agent: &AgentSettings, name: &str) -> bool {
    env_value(agent, name).is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// The latest readiness of each agent, shared by the scheduler, which
/// checks it, and the web page, which shows it.
#[derive(Debug, Default)]
pub struct SignIns {
    by_agent: Mutex<BTreeMap<String, Readiness>>,
}

impl SignIns {
    fn map(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Readiness>> {
        self.by_agent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep the latest check of `name`. True when it changes whether the
    /// agent can take work, or is the first check and finds it cannot.
    pub fn record(&self, name: &str, found: Readiness) -> bool {
        let ready = found.ready;
        let before = self.map().insert(name.to_owned(), found);
        before.map_or(!ready, |b| b.ready != ready)
    }

    /// Whether `name` can take work. An agent not checked yet can.
    pub fn ready(&self, name: &str) -> bool {
        self.map().get(name).is_none_or(|r| r.ready)
    }

    /// The last check of `name`, or none when it has not been checked.
    pub fn found(&self, name: &str) -> Option<Readiness> {
        self.map().get(name).cloned()
    }

    /// Every agent checked so far.
    pub fn all(&self) -> BTreeMap<String, Readiness> {
        self.map().clone()
    }
}

fn command(agent: &AgentSettings, args: &[String]) -> Command {
    program(&agent.command, args, &agent.env)
}

/// A command for the page to run: its output piped, in its own process group.
pub(crate) fn program(program: &str, args: &[String], env: &BTreeMap<String, String>) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .envs(crate::process::child_env())
        .envs(env)
        .env("NO_COLOR", "1")
        .env_remove("AMARU_HOST_TOKEN")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    cmd
}

/// Collect the child's output and wait for it to end, be stopped or time out.
fn watch(mut child: Child, then: Option<Then>) -> Arc<Login> {
    let login = Arc::new(Login {
        progress: Mutex::new(Progress {
            output: Vec::new(),
            exit: None,
            started_at: crate::db::now(),
            secret: None,
        }),
        stdin: tokio::sync::Mutex::new(child.stdin.take()),
        stop: Notify::new(),
    });
    let readers = [
        child
            .stdout
            .take()
            .map(|o| tokio::spawn(collect(o, Arc::clone(&login)))),
        child
            .stderr
            .take()
            .map(|e| tokio::spawn(collect(e, Arc::clone(&login)))),
    ];
    tokio::spawn(finish(child, Arc::clone(&login), readers, then));
    login
}

/// Work to do after a command has finished well, given its output to add to.
pub(crate) type Then = Box<
    dyn FnOnce(Arc<Login>) -> std::pin::Pin<Box<dyn std::future::Future<Output = String> + Send>>
        + Send,
>;

type Reader = Option<tokio::task::JoinHandle<()>>;

/// Record how the sign-in ended once its output is read.
async fn finish(mut child: Child, login: Arc<Login>, readers: [Reader; 2], then: Option<Then>) {
    let mut exit = wait(&mut child, &login).await;
    for reader in readers.into_iter().flatten() {
        // A process the CLI left behind may hold the pipes open.
        let abort = reader.abort_handle();
        if tokio::time::timeout(Duration::from_secs(2), reader)
            .await
            .is_err()
        {
            abort.abort();
        }
    }
    *login.stdin.lock().await = None;
    if let Some(then) = then.filter(|_| exit == "finished") {
        let note = then(Arc::clone(&login)).await;
        if !note.is_empty() {
            exit = format!("{exit}, {note}");
        }
    }
    login.progress().exit = Some(exit);
}

/// Wait for the child to end, be stopped or time out, and say which.
async fn wait(child: &mut Child, login: &Login) -> String {
    let stopped = tokio::select! {
        status = child.wait() => return status.map_or_else(|e| format!("failed: {e}"), describe),
        () = login.stop.notified() => "stopped",
        () = tokio::time::sleep(LOGIN_TIMEOUT) => "timed out",
    };
    crate::process::kill_group(child);
    let _ = child.kill().await;
    stopped.to_owned()
}

async fn collect(mut from: impl AsyncRead + Unpin, login: Arc<Login>) {
    let mut buf = [0u8; 4096];
    while let Ok(n) = from.read(&mut buf).await {
        if n == 0 {
            break;
        }
        login.append(&buf[..n]);
    }
}

fn describe(status: ExitStatus) -> String {
    match status.code() {
        Some(0) => "finished".to_owned(),
        Some(code) => format!("failed with exit code {code}"),
        None => "ended by a signal".to_owned(),
    }
}

/// Drop terminal escape sequences and carriage returns.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => skip_escape(&mut chars),
            '\r' if chars.peek() != Some(&'\n') => out.push('\n'),
            '\r' => {}
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.next() {
        // CSI: parameters, then one final byte from @ to ~.
        Some('[') => {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
        // OSC, such as a hyperlink: up to BEL or ESC \.
        Some(']') => {
            while let Some(c) = chars.next() {
                if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                    break;
                }
            }
        }
        _ => {}
    }
}

/// The last `limit` bytes of `text`, cut at a character boundary.
fn tail(text: &str, limit: usize) -> String {
    let start = (text.len().saturating_sub(limit)..=text.len())
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(text.len());
    text[start..].to_owned()
}

#[cfg(test)]
mod tests;
