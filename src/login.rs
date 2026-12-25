//! Signing agent CLIs in from the web page.
//!
//! Amaru does not ship the agent CLIs, nor their accounts. It runs the
//! CLI's own sign-in command, shows its output (the link and code to open
//! on another device) and passes a line of input back when the CLI asks
//! for one. The CLI stores its credentials where it always does.

mod identity;

pub use identity::Identity;

use crate::{
    changes::{Changes, Config, Notice},
    lifecycle::secrets::GITHUB_TOKENS,
    settings::{AgentSettings, DriverKind},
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
    /// Who it is signed in as, when the CLI tells and it is signed in. Only
    /// the page asks for it ([`status_with_identity`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
}

#[derive(Debug)]
struct Progress {
    output: Vec<u8>,
    exit: Option<String>,
    started_at: String,
    /// The API key passed to the sign-in, masked wherever the CLI echoes it.
    secret: Option<String>,
}

/// Tells the open web pages about one command: its output, and its end,
/// which also shows in the settings `list`.
#[derive(Debug)]
struct Tell {
    changes: Arc<Changes>,
    notice: Notice,
    list: Config,
}

impl Tell {
    fn output(&self) {
        self.changes.publish(self.notice.clone());
    }

    fn ended(&self) {
        self.output();
        self.changes.publish(Notice::Config { what: self.list });
    }
}

#[derive(Debug)]
pub(crate) struct Login {
    progress: Mutex<Progress>,
    tell: Option<Tell>,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    stop: Notify,
}

impl Login {
    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn append(&self, bytes: &[u8]) {
        {
            let mut p = self.progress();
            p.output.extend_from_slice(bytes);
            if p.output.len() > MAX_OUTPUT {
                let cut = p.output.len() - MAX_OUTPUT;
                p.output.drain(..cut);
            }
        }
        if let Some(tell) = &self.tell {
            tell.output();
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

/// What the commands of a [`Logins`] are, for the notices about them.
#[derive(Clone, Copy, Debug)]
pub enum Of {
    /// Sign-ins, by account.
    SignIns,
    /// Installs and uninstalls, by runtime.
    Installs,
}

/// The sign-ins started from the page, one at most per agent.
#[derive(Debug, Default)]
pub struct Logins {
    by_agent: Mutex<HashMap<String, Arc<Login>>>,
    /// Where to tell of their progress.
    tell: Option<(Arc<Changes>, Of)>,
}

impl Logins {
    /// Tell the open web pages about each command through `changes`.
    pub fn telling(changes: &Arc<Changes>, of: Of) -> Self {
        Self {
            tell: Some((Arc::clone(changes), of)),
            ..Self::default()
        }
    }

    fn tell(&self, name: &str) -> Option<Tell> {
        let (changes, of) = self.tell.as_ref()?;
        let name = name.to_owned();
        let (notice, list) = match of {
            Of::SignIns => (Notice::SignIn { account: name }, Config::Accounts),
            Of::Installs => (Notice::Install { runtime: name }, Config::Runtimes),
        };
        Some(Tell {
            changes: Arc::clone(changes),
            notice,
            list,
        })
    }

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
        let login = watch(child, then, self.tell(name));
        if let Some(old) = self.map().insert(name.to_owned(), Arc::clone(&login)) {
            old.stop.notify_one();
        }
        if let Some(tell) = &login.tell {
            tell.output();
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
            identity: None,
        };
    }
    let run = command(agent, &args).stdin(Stdio::null()).output();
    let (signed_in, detail) = match tokio::time::timeout(STATUS_TIMEOUT, run).await {
        Ok(Ok(out)) => {
            let text = [out.stdout, out.stderr].concat();
            let detail = clean(&String::from_utf8_lossy(&text));
            (
                Some(out.status.success() && !says_signed_out(agent.driver, &detail)),
                detail,
            )
        }
        Ok(Err(e)) => (None, format!("cannot run {}: {e}", agent.command)),
        Err(_) => (None, format!("{} did not answer in time", agent.command)),
    };
    LoginStatus {
        signed_in,
        detail: tail(detail.trim(), 2_000),
        identity: None,
    }
}

/// [`status`], and who the CLI is signed in as when it is. For the page:
/// the scheduler's readiness checks do not pay for the identity.
pub async fn status_with_identity(agent: &AgentSettings) -> LoginStatus {
    let mut found = status(agent).await;
    if found.signed_in == Some(true) {
        found.identity = identity::identity(agent).await;
    }
    found
}

/// The identity each account was last found signed in as, by account id,
/// so that a list of accounts never runs a status command. In memory only:
/// after a restart nothing is checked, and the page asks once for the status
/// of each account the list says is not ([`Identities::checked`]).
#[derive(Debug, Default)]
pub struct Identities {
    /// An entry for each account asked since the start: its identity, or
    /// `None` when it has none (signed out, or the CLI does not tell).
    by_account: Mutex<HashMap<String, Option<Identity>>>,
}

impl Identities {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Option<Identity>>> {
        self.by_account
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep what a status of account `id` found: its identity when signed
    /// in, none when signed out. A status that could not run keeps the last
    /// answer, and counts as asked.
    pub fn record(&self, id: &str, found: &LoginStatus) {
        let mut map = self.map();
        match found.signed_in {
            Some(true) => {
                map.insert(id.to_owned(), found.identity.clone());
            }
            Some(false) => {
                map.insert(id.to_owned(), None);
            }
            None => {
                map.entry(id.to_owned()).or_insert(None);
            }
        }
    }

    /// Forget account `id` altogether, as if never asked.
    pub fn forget(&self, id: &str) {
        self.map().remove(id);
    }

    pub fn get(&self, id: &str) -> Option<Identity> {
        self.map().get(id).cloned().flatten()
    }

    /// Whether a status of account `id` was asked since the daemon started.
    pub fn checked(&self, id: &str) -> bool {
        self.map().contains_key(id)
    }
}

/// Whether the output of the driver's status command says that nobody is
/// signed in, for a CLI whose exit code does not tell.
fn says_signed_out(driver: DriverKind, detail: &str) -> bool {
    let signed_out = driver.cli().signed_out;
    signed_out.is_some_and(|text| detail.to_ascii_lowercase().contains(text))
}

/// Whether an agent can take work, as the scheduler last found it.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Readiness {
    /// Signed in, or no status command is set to tell.
    pub ready: bool,
    pub detail: String,
    pub checked_at: String,
    /// A fingerprint of a cloud runtime's credential material (Vertex or
    /// Bedrock), so that [`SignIns`] can tell a refresh (evidence of recovery)
    /// from an unchanged credential that a turn already caught being rejected.
    /// `None` for a runtime that reaches the Anthropic API directly. Kept out
    /// of what the page sees: it never leaves the daemon.
    #[serde(skip)]
    pub cloud_fingerprint: Option<String>,
}

/// Ask the agent CLI whether it is signed in. A CLI that is not installed is
/// not ready; an installed one whose status command is turned off is; one whose status command fails,
/// cannot run or does not answer is not, because its turns would fail too.
pub async fn readiness(agent: &AgentSettings) -> Readiness {
    let (mut ready, mut detail) = installed_readiness(agent).await;
    // A Vertex or Bedrock runtime is only ready with its cloud credentials in
    // place: `claude auth status` reports the provider and exits 0 regardless.
    if ready && let Some((present, cloud_detail)) = cloud_credentials(agent) {
        ready = present;
        detail = cloud_detail;
    }
    Readiness {
        ready,
        detail,
        checked_at: crate::db::now(),
        cloud_fingerprint: cloud_fingerprint(agent),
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
    match cloud_backend(agent)? {
        Cloud::Vertex => Some(vertex_credentials(agent)),
        Cloud::Bedrock => Some(bedrock_credentials(agent)),
    }
}

/// A cloud back end this runtime is switched to, or `None`. The switch is only
/// honoured for a CLI that lists it in [`Cli::cloud`](crate::agent::cli::Cli):
/// another CLI's turns do not read `CLAUDE_CODE_USE_VERTEX`, so the switch
/// must not gate its readiness. This scopes the gate through `driver.cli()`
/// rather than matching on the driver.
enum Cloud {
    Vertex,
    Bedrock,
}

fn cloud_backend(agent: &AgentSettings) -> Option<Cloud> {
    let cloud = agent.driver.cli().cloud;
    if cloud.contains(&"CLAUDE_CODE_USE_VERTEX") && switched_on(agent, "CLAUDE_CODE_USE_VERTEX") {
        Some(Cloud::Vertex)
    } else if cloud.contains(&"CLAUDE_CODE_USE_BEDROCK")
        && switched_on(agent, "CLAUDE_CODE_USE_BEDROCK")
    {
        Some(Cloud::Bedrock)
    } else {
        None
    }
}

/// A fingerprint of the credential material a cloud runtime resolves, so that a
/// refresh (a fresh `gcloud` or `aws` sign-in, a replaced key file or profile)
/// changes it while an unchanged, still-rejected credential does not. `None`
/// for a runtime that is not switched to a cloud back end. It hashes the
/// relevant environment values and the size and modified time of the backing
/// files; it never records the values themselves.
fn cloud_fingerprint(agent: &AgentSettings) -> Option<String> {
    let material = match cloud_backend(agent)? {
        Cloud::Vertex => vertex_material(agent),
        Cloud::Bedrock => bedrock_material(agent),
    };
    Some(fingerprint(&material))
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
/// the AWS SDK resolves is enough: a Bedrock API key, long-lived access keys, a
/// configured named profile, a container or web-identity source, or a shared
/// file. A bare `AWS_PROFILE` only selects a profile, so it counts only when
/// that profile has a section in the shared files; a shared file provides the
/// default profile only when none is selected.
fn bedrock_credentials(agent: &AgentSettings) -> (bool, String) {
    let set = |name: &str| env_value(agent, name).is_some();
    let file = |name: &str| env_value(agent, name).is_some_and(|f| Path::new(&f).is_file());
    let profile = env_value(agent, "AWS_PROFILE");
    let source = if set("AWS_BEARER_TOKEN_BEDROCK") {
        Some("API key".to_owned())
    } else if set("AWS_ACCESS_KEY_ID") && set("AWS_SECRET_ACCESS_KEY") {
        Some("AWS access keys".to_owned())
    } else if let Some(name) = profile.as_deref().filter(|p| profile_configured(agent, p)) {
        Some(format!("AWS profile {name}"))
    } else if set("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI")
        || set("AWS_CONTAINER_CREDENTIALS_FULL_URI")
    {
        Some("AWS credentials source".to_owned())
    } else if file("AWS_WEB_IDENTITY_TOKEN_FILE") {
        Some("AWS web identity token".to_owned())
    } else if profile.is_none() && aws_credential_files(agent).iter().any(|f| f.is_file()) {
        Some("AWS shared credentials".to_owned())
    } else {
        None
    };
    match source {
        Some(how) => (true, format!("signed in to Bedrock ({how})")),
        None => (false, no_bedrock_credentials(profile.as_deref())),
    }
}

/// Why no AWS credentials were found, saying when a selected profile is the
/// reason so the operator knows the name alone was not enough.
fn no_bedrock_credentials(profile: Option<&str>) -> String {
    match profile {
        Some(name) => format!(
            "not signed in to Bedrock: AWS_PROFILE is set to {name}, which has no section in \
             ~/.aws/credentials or ~/.aws/config, and no other AWS credentials are set"
        ),
        None => "not signed in to Bedrock: no AWS credentials; set AWS_ACCESS_KEY_ID and \
                 AWS_SECRET_ACCESS_KEY, set AWS_PROFILE, or configure ~/.aws/credentials"
            .to_owned(),
    }
}

/// Whether `profile` has a section in a shared AWS credentials or config file.
/// Credentials files name it `[profile]`; config files name it `[profile name]`
/// (and `[default]` for the default profile).
fn profile_configured(agent: &AgentSettings, profile: &str) -> bool {
    let headers = [format!("[{profile}]"), format!("[profile {profile}]")];
    aws_credential_files(agent).iter().any(|file| {
        std::fs::read_to_string(file).is_ok_and(|text| {
            text.lines()
                .map(str::trim)
                .any(|line| headers.iter().any(|h| h == line))
        })
    })
}

/// The shared AWS credentials and config files. An environment override
/// replaces the default path rather than adding to it, matching the AWS SDK:
/// `AWS_SHARED_CREDENTIALS_FILE` for `~/.aws/credentials`, `AWS_CONFIG_FILE`
/// for `~/.aws/config`.
fn aws_credential_files(agent: &AgentSettings) -> Vec<PathBuf> {
    let home = env_value(agent, "HOME");
    let default = |name: &str| home.as_ref().map(|h| PathBuf::from(h).join(name));
    let credentials = env_value(agent, "AWS_SHARED_CREDENTIALS_FILE")
        .map(PathBuf::from)
        .or_else(|| default(".aws/credentials"));
    let config = env_value(agent, "AWS_CONFIG_FILE")
        .map(PathBuf::from)
        .or_else(|| default(".aws/config"));
    [credentials, config].into_iter().flatten().collect()
}

/// The credential material for a Vertex runtime: the key-file override and the
/// application-default-credentials file it would otherwise use.
fn vertex_material(agent: &AgentSettings) -> Vec<String> {
    let mut material = vec![env_material(agent, "GOOGLE_APPLICATION_CREDENTIALS")];
    if let Some(path) = env_value(agent, "GOOGLE_APPLICATION_CREDENTIALS") {
        material.push(file_material(Path::new(&path)));
    } else if let Some(file) = adc_file(agent) {
        material.push(file_material(&file));
    }
    material
}

/// The credential material for a Bedrock runtime: every environment source and
/// the backing files behind the web-identity token and the shared files.
fn bedrock_material(agent: &AgentSettings) -> Vec<String> {
    let vars = [
        "AWS_BEARER_TOKEN_BEDROCK",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "AWS_PROFILE",
        "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
        "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        "AWS_WEB_IDENTITY_TOKEN_FILE",
    ];
    let mut material: Vec<String> = vars.iter().map(|v| env_material(agent, v)).collect();
    if let Some(token) = env_value(agent, "AWS_WEB_IDENTITY_TOKEN_FILE") {
        material.push(file_material(Path::new(&token)));
    }
    material.extend(aws_credential_files(agent).iter().map(|f| file_material(f)));
    material
}

/// A token for an environment value, so a change to it changes the fingerprint.
fn env_material(agent: &AgentSettings, name: &str) -> String {
    format!("{name}={}", env_value(agent, name).unwrap_or_default())
}

/// A token for a file that changes when it is written, replaced or removed, so
/// that refreshing credentials in place reads as a change.
fn file_material(path: &Path) -> String {
    match path.metadata() {
        Ok(meta) => {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            format!("{}:{}:{mtime}", path.display(), meta.len())
        }
        Err(_) => format!("{}:absent", path.display()),
    }
}

/// Hash the material into a short, stable fingerprint. Only change detection
/// depends on it, so a non-cryptographic hash is enough.
fn fingerprint(material: &[String]) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    material.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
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

/// Where a runtime without a stored account keeps its sign-in, the same for
/// every runtime that shares it. `None` for one that brings credentials of
/// its own, in its `env` or for its endpoint: a GitHub token there says nothing
/// about the agent's account.
pub fn shared_login(agent: &AgentSettings) -> Option<String> {
    let cli = agent.driver.cli();
    let github = |name: &String| GITHUB_TOKENS.contains(&name.as_str());
    let credential = |name: &String| {
        name.ends_with("_KEY")
            || (name.ends_with("_TOKEN") && !github(name))
            || cli.cloud.contains(&name.as_str())
    };
    if agent.endpoint.is_some() || agent.env.keys().any(credential) {
        return None;
    }
    let dir = env_value(agent, cli.account_variable).or_else(|| {
        let home = crate::setup::home(agent)?;
        Some(home.join(cli.instructions.dir).display().to_string())
    })?;
    Some(format!("{}:{}", cli.name, dir.trim_end_matches('/')))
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
    state: Mutex<SignInState>,
}

#[derive(Debug, Default)]
struct SignInState {
    by_agent: BTreeMap<String, Readiness>,
    /// Agents whose credentials a turn caught being rejected while the status
    /// command still reported them signed in. Kept not-ready across readiness
    /// checks until the credential material changes, so a cheap presence check
    /// cannot flip them back to ready before the operator has signed in again.
    rejected: BTreeMap<String, Rejection>,
}

#[derive(Clone, Debug)]
struct Rejection {
    detail: String,
    fingerprint: Option<String>,
}

impl SignIns {
    fn state(&self) -> std::sync::MutexGuard<'_, SignInState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep the latest check of `name`. True when it changes whether the
    /// agent can take work, or is the first check and finds it cannot.
    ///
    /// A standing rejection holds the agent not-ready while its credential
    /// fingerprint is unchanged: the status command cannot see credentials that
    /// are present but rejected, so an unchanged fingerprint is no evidence of
    /// recovery. A changed fingerprint (a fresh sign-in), or a status command
    /// that now reports not-ready itself, clears the rejection.
    pub fn record(&self, name: &str, mut found: Readiness) -> bool {
        let mut state = self.state();
        if let Some(rejection) = state.rejected.get(name) {
            if found.ready && found.cloud_fingerprint == rejection.fingerprint {
                found.ready = false;
                found.detail = rejection.detail.clone();
            } else {
                state.rejected.remove(name);
            }
        }
        let ready = found.ready;
        let before = state.by_agent.insert(name.to_owned(), found);
        before.map_or(!ready, |b| b.ready != ready)
    }

    /// Record that a turn's output showed `name`'s cloud credentials were
    /// rejected, and keep it not-ready until they change. `fingerprint` is the
    /// credential material at the time, so [`record`](Self::record) can tell a
    /// later refresh from the same rejected credential.
    pub fn reject(&self, name: &str, detail: String, fingerprint: Option<String>) {
        let mut state = self.state();
        state.rejected.insert(
            name.to_owned(),
            Rejection {
                detail: detail.clone(),
                fingerprint: fingerprint.clone(),
            },
        );
        state.by_agent.insert(
            name.to_owned(),
            Readiness {
                ready: false,
                detail,
                checked_at: crate::db::now(),
                cloud_fingerprint: fingerprint,
            },
        );
    }

    /// Whether `name` can take work. An agent not checked yet can.
    pub fn ready(&self, name: &str) -> bool {
        self.state().by_agent.get(name).is_none_or(|r| r.ready)
    }

    /// What the page shows of `name`, apart from when it was checked.
    pub fn shown(&self, name: &str) -> Option<(bool, String)> {
        let state = self.state();
        state
            .by_agent
            .get(name)
            .map(|r| (r.ready, r.detail.clone()))
    }

    /// Every agent checked so far.
    pub fn all(&self) -> BTreeMap<String, Readiness> {
        self.state().by_agent.clone()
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
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    cmd
}

/// Collect the child's output and wait for it to end, be stopped or time out.
fn watch(mut child: Child, then: Option<Then>, tell: Option<Tell>) -> Arc<Login> {
    let login = Arc::new(Login {
        tell,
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
pub(crate) type Then =
    Box<dyn FnOnce(Arc<Login>) -> std::pin::Pin<Box<dyn Future<Output = String> + Send>> + Send>;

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
    if let Some(tell) = &login.tell {
        tell.ended();
    }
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
