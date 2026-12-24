//! Signing agent CLIs in from the web page.
//!
//! Amaru does not ship the agent CLIs, nor their accounts. It runs the
//! CLI's own sign-in command, shows its output (the link and code to open
//! on another device) and passes a line of input back when the CLI asks
//! for one. The CLI stores its credentials where it always does.

use crate::{
    agent::Identity,
    changes::{Changes, Config, Notice},
    lifecycle::secrets::GITHUB_TOKENS,
    process::{Exit, Spec},
    settings::{AgentSettings, DriverKind},
    site::{HostGone, LocalSite, Site},
};
pub(crate) use amaru_support::terminal::{Then, program};
use amaru_support::{
    terminal::{News, Tell, Terminal, View, clean},
    without_emails,
};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::process::Command;

mod identity;
pub use identity::account_status;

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
    /// As whom, when the CLI tells; only [`account_status`] asks.
    #[serde(flatten)]
    pub identity: Identity,
}

impl LoginStatus {
    /// No answer from the status command, and why.
    pub fn unknown(detail: String) -> Self {
        Self {
            signed_in: None,
            detail,
            identity: Identity::default(),
        }
    }
}

impl From<View> for LoginView {
    fn from(view: View) -> Self {
        let exit = view.end.map(|(end, note)| match note.as_str() {
            "" => end.to_string(),
            note => format!("{end}, {note}"),
        });
        Self {
            running: exit.is_none(),
            output: view.output,
            exit,
            started_at: view.started_at,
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
    by_agent: Mutex<HashMap<String, Arc<Terminal>>>,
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
        let changes = Arc::clone(changes);
        Some(Box::new(move |news| {
            changes.publish(notice.clone());
            if news == News::Ended {
                // It also shows in the list of the settings.
                changes.publish(Notice::Config { what: list });
            }
        }))
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Terminal>>> {
        self.by_agent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn find(&self, name: &str) -> Option<Arc<Terminal>> {
        self.map().get(name).cloned()
    }

    /// Start signing `name` in, stopping a sign-in already running for it.
    /// With `key`, run the API-key sign-in instead: the key goes to stdin,
    /// which is then closed. The key is never kept or shown. `then` runs once
    /// the sign-in has finished well, as in `run_then`.
    pub(crate) async fn start(
        &self,
        name: &str,
        agent: &AgentSettings,
        key: Option<&str>,
        then: Option<Then>,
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
        let login = self.run_then(name, command(agent, &args).stdin(Stdio::piped()), then)?;
        if let Some(key) = key {
            login.secret(key).await?;
        }
        Ok(login.view().into())
    }

    /// Run `cmd` for `name`, stopping the command already running for it, and
    /// keep its output for the page.
    pub(crate) fn run(&self, name: &str, cmd: &mut Command) -> Result<Arc<Terminal>> {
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
    ) -> Result<Arc<Terminal>> {
        let login = Terminal::start(cmd, then, self.tell(name))?;
        if let Some(old) = self.map().insert(name.to_owned(), Arc::clone(&login)) {
            old.stop();
        }
        if let Some(tell) = self.tell(name) {
            tell(News::Output);
        }
        Ok(login)
    }

    /// The latest sign-in for `name`, if any.
    pub fn get(&self, name: &str) -> Option<LoginView> {
        self.find(name).map(|l| l.view().into())
    }

    /// Send one line to the running sign-in, such as a pasted code.
    pub async fn input(&self, name: &str, text: &str) -> Result<()> {
        let login = self.find(name).context("no sign-in is running")?;
        login.input(text).await
    }

    /// Stop the running sign-in for `name`.
    pub fn cancel(&self, name: &str) -> Result<()> {
        let login = self.find(name).context("no sign-in is running")?;
        login.stop();
        Ok(())
    }
}

/// Run the agent's status command.
pub async fn status(agent: &AgentSettings) -> LoginStatus {
    let args = agent.status_args();
    if args.is_empty() {
        return LoginStatus::unknown("no status command is set".to_owned());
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
    let (signed_in, detail) = with_api_key(agent, signed_in, detail);
    LoginStatus {
        signed_in,
        detail: tail(detail.trim(), 2_000),
        identity: Identity::default(),
    }
}

/// How to get a missing CLI onto the daemon: from the page when it offers
/// an install, otherwise by hand on the daemon's host.
pub fn how_to_install(agent: &AgentSettings, on_page: &'static str) -> &'static str {
    if agent.install_command().is_empty() {
        "install it by hand on the daemon's host"
    } else {
        on_page
    }
}

/// A CLI whose status command still reports signed out when only its API key
/// is set is signed in when that key is present.
fn with_api_key(
    agent: &AgentSettings,
    signed_in: Option<bool>,
    detail: String,
) -> (Option<bool>, String) {
    if signed_in == Some(false)
        && says_signed_out(agent.driver, &detail)
        && let Some(var) = agent.driver.cli().api_key
        && env_value(agent, var).is_some()
    {
        return (Some(true), format!("using {var}"));
    }
    (signed_in, detail)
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
    match readiness_at(&LocalSite, agent).await {
        Ok(found) => found,
        // The daemon's own machine is never gone; say so if it ever is.
        Err(e) => Readiness {
            ready: false,
            detail: format!("{e:#}"),
            checked_at: crate::db::now(),
            cloud_fingerprint: None,
        },
    }
}

/// [`readiness`] on `site`. On a remote host the status command runs there,
/// and a command that cannot start there means the CLI is not installed;
/// the cloud credentials of a Vertex or Bedrock runtime are the host's own
/// business there. Only a host that went away is an error: it says nothing
/// about the agent.
pub async fn readiness_at(site: &dyn Site, agent: &AgentSettings) -> Result<Readiness> {
    if let Some(host) = site.host() {
        let (ready, detail) = remote_status(site, host, agent).await?;
        return Ok(Readiness {
            ready,
            detail: without_emails(&detail),
            checked_at: crate::db::now(),
            cloud_fingerprint: None,
        });
    }
    let (mut ready, mut detail) = installed_readiness(agent).await;
    // A Vertex or Bedrock runtime is only ready with its cloud credentials in
    // place: `claude auth status` reports the provider and exits 0 regardless.
    if ready && let Some((present, cloud_detail)) = cloud_credentials(agent) {
        ready = present;
        detail = cloud_detail;
    }
    Ok(Readiness {
        ready,
        detail,
        checked_at: crate::db::now(),
        cloud_fingerprint: cloud_fingerprint(agent),
    })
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
            crate::process::Line::Progress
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
                "{} is not installed; {}",
                agent.command,
                how_to_install(agent, "install it on the Agents page")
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
        without_emails(&found.detail)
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
/// honoured for a CLI that lists it in [`Cli::cloud`](crate::agent::Cli):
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
pub(crate) fn cloud_fingerprint(agent: &AgentSettings) -> Option<String> {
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
    /// checks until the credential material changes or the login is known to
    /// work again ([`SignIns::signed_in_again`], [`SignIns::accepted`]), so a cheap presence check
    /// cannot flip them back to ready before the operator has signed in again.
    rejected: BTreeMap<String, Rejection>,
    /// The last answer of each login (`lifecycle::login_of`), with the number
    /// of its check; no answer once something made it stale. Accounts that
    /// share a login share the answer.
    accounts: BTreeMap<String, (u64, Option<LoginStatus>)>,
    /// How many account checks were started or made stale.
    checks: u64,
}

impl SignInState {
    const fn next_check(&mut self) -> u64 {
        self.checks += 1;
        self.checks
    }
}

#[derive(Clone, Debug)]
struct Rejection {
    /// The login (`lifecycle::login_of`) the turn ran with.
    login: String,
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
    /// that now reports not-ready itself, clears the rejection. A check of another
    /// `login` than the rejected one says nothing about it. Without a
    /// fingerprint nothing here shows a fresh sign-in: that takes
    /// [`signed_in_again`](Self::signed_in_again) or [`accepted`](Self::accepted).
    pub fn record(&self, name: &str, login: &str, mut found: Readiness) -> bool {
        let mut state = self.state();
        if let Some(rejection) = state.rejected.get(name).filter(|r| r.login == login) {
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

    /// Record that a turn's output showed the cloud credentials of `name`, which
    /// runs on `login`, were rejected, and keep it not-ready until they change.
    /// `fingerprint` is the credential material at the time, so
    /// [`record`](Self::record) can tell a later refresh from the same rejected
    /// credential.
    pub fn reject(&self, name: &str, login: &str, detail: String, fingerprint: Option<String>) {
        let mut state = self.state();
        state.rejected.insert(
            name.to_owned(),
            Rejection {
                login: login.to_owned(),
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

    /// Someone signed in to `login` on the page: forget that credentials were
    /// rejected there, for every agent on it. The next check of each agent then
    /// tells whether it can take work.
    pub fn signed_in_again(&self, login: &str) {
        self.state().rejected.retain(|_, r| r.login != login);
    }

    /// A turn on `login` succeeded with the credentials of `fingerprint`: forget
    /// that these were rejected, for every agent on it. Runtimes that share a
    /// login can use different cloud credentials, which the turn says nothing
    /// about.
    pub fn accepted(&self, login: &str, fingerprint: Option<&str>) {
        let other = |r: &Rejection| r.login != login || r.fingerprint.as_deref() != fingerprint;
        self.state().rejected.retain(|_, r| other(r));
    }

    /// Whether `name` can take work. An agent not checked yet can.
    pub fn ready(&self, name: &str) -> bool {
        self.state().by_agent.get(name).is_none_or(|r| r.ready)
    }

    /// Whether a turn of any agent on `login` had its credentials rejected, and
    /// `found`, a check made now, still sees the same ones. Never without a
    /// fingerprint: nothing would show that someone signed in again in a terminal.
    pub fn rejected(&self, login: &str, found: &Readiness) -> bool {
        self.rejection(login, found).is_some()
    }

    /// What the CLI said when it rejected the credentials that [`Self::rejected`]
    /// is about.
    pub fn rejection(&self, login: &str, found: &Readiness) -> Option<String> {
        let fingerprint = found.cloud_fingerprint.as_ref()?;
        let state = self.state();
        let mut rejected = state.rejected.values();
        let same = |r: &&Rejection| r.login == login && r.fingerprint.as_ref() == Some(fingerprint);
        rejected.find(same).map(|r| r.detail.clone())
    }

    /// Whether a turn of any agent on `login` had its credentials rejected without
    /// a fingerprint of them, and nothing has shown since that they are good
    /// again ([`Self::signed_in_again`], [`Self::accepted`]).
    pub fn rejected_unseen(&self, login: &str) -> bool {
        let state = self.state();
        let mut rejected = state.rejected.values();
        rejected.any(|r| r.login == login && r.fingerprint.is_none())
    }

    /// What the page shows of `name`, apart from when it was checked.
    pub fn shown(&self, name: &str) -> Option<(bool, String)> {
        let state = self.state();
        state
            .by_agent
            .get(name)
            .map(|r| (r.ready, r.detail.clone()))
    }

    /// The answer kept for the accounts on `login`.
    pub fn account(&self, login: &str) -> Option<LoginStatus> {
        self.state().accounts.get(login)?.1.clone()
    }

    /// Number a check of an account, before it asks the CLI.
    pub fn start_check(&self) -> u64 {
        self.state().next_check()
    }

    /// Keep the answer of `check`, unless a later one is known or a sign-in
    /// or sign-out has happened since it started.
    pub fn keep_account(&self, login: &str, check: u64, status: LoginStatus) {
        let mut state = self.state();
        if state.accounts.get(login).is_none_or(|(n, _)| *n < check) {
            let answer = (check, Some(status));
            state.accounts.insert(login.to_owned(), answer);
        }
    }

    /// Ask the CLI again the next time the page asks for an account on
    /// `login`.
    pub fn forget_account(&self, login: &str) {
        let mut state = self.state();
        let now = state.next_check();
        state.accounts.insert(login.to_owned(), (now, None));
    }

    /// The last check of `name`, or none when it has not been checked.
    pub fn found(&self, name: &str) -> Option<Readiness> {
        self.state().by_agent.get(name).cloned()
    }

    /// Every agent checked so far.
    pub fn all(&self) -> BTreeMap<String, Readiness> {
        self.state().by_agent.clone()
    }
}

fn command(agent: &AgentSettings, args: &[String]) -> Command {
    program(&agent.command, args, &agent.env)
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
