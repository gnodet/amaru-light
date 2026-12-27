//! Typed configuration for the daemon.
//!
//! Two kinds of YAML files exist: one daemon file per machine and one
//! project file per repository. Both reject unknown keys, so a typo is an
//! error instead of a silent default.

mod stored;

pub use stored::{Policy, Sources, Stored};

use crate::{
    forge::Reaction,
    ticket::{State, Ticket},
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
    time::Duration,
};

/// A duration written as `30s`, `45m`, `2h` or `7d`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span(pub Duration);

impl Span {
    pub const fn secs(secs: u64) -> Self {
        Self(Duration::from_secs(secs))
    }
}

fn parse_span(text: &str) -> Result<Duration> {
    let text = text.trim();
    if text == "0" {
        return Ok(Duration::ZERO);
    }
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (digits, unit) = text.split_at(split);
    let value: u64 = digits
        .parse()
        .with_context(|| format!("invalid duration '{text}'"))?;
    let factor = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        _ => bail!("invalid duration unit in '{text}': use s, m, h or d"),
    };
    Ok(Duration::from_secs(value.saturating_mul(factor)))
}

/// A duration as the settings files write it: `7d`, `2h`, `45m` or `30s`.
pub fn span_text(duration: Duration) -> String {
    let secs = duration.as_secs();
    let unit = [(86_400, "d"), (3_600, "h"), (60, "m")]
        .into_iter()
        .find(|(factor, _)| secs != 0 && secs.is_multiple_of(*factor));
    match unit {
        Some((factor, name)) => format!("{}{name}", secs / factor),
        None => format!("{secs}s"),
    }
}

impl Serialize for Span {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(&span_text(self.0))
    }
}

impl<'de> Deserialize<'de> for Span {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let text = String::deserialize(de)?;
        parse_span(&text)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}s", self.0.as_secs())
    }
}

/// How long the worktree of a blocked ticket is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    For(Duration),
    Forever,
}

impl Serialize for Retention {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::For(keep) => ser.serialize_str(&span_text(*keep)),
            Self::Forever => ser.serialize_str("forever"),
        }
    }
}

impl<'de> Deserialize<'de> for Retention {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let text = String::deserialize(de)?;
        if text.trim() == "forever" {
            return Ok(Self::Forever);
        }
        parse_span(&text)
            .map(Self::For)
            .map_err(serde::de::Error::custom)
    }
}

/// A self-hosted, OpenAI-compatible endpoint that an OpenCode runtime
/// talks to, for example vLLM, LiteLLM or Ollama. The driver turns it into
/// an OpenCode provider; a profile then picks one of its models as
/// `<provider>/<model>`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EndpointSettings {
    /// The API's base URL, usually ending in `/v1`.
    pub url: String,
    /// The variable, usually a secret, that holds the endpoint's API key.
    /// OpenCode reads it from its environment, so the key is never written
    /// into its configuration. Left out for an endpoint that takes no key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_env: Option<String>,
    /// The models the endpoint serves, by the id it knows them by.
    pub models: Vec<String>,
    /// The provider id the models are named under.
    #[serde(default = "default_endpoint_provider")]
    pub provider: String,
}

/// The provider id of an endpoint that names none.
pub const DEFAULT_ENDPOINT_PROVIDER: &str = "custom";

fn default_endpoint_provider() -> String {
    DEFAULT_ENDPOINT_PROVIDER.to_owned()
}

impl EndpointSettings {
    /// Check what the types cannot: a URL, a variable name, ids OpenCode
    /// accepts in `<provider>/<model>`.
    pub fn validate(&self) -> Result<()> {
        if !self.url.starts_with("https://") && !self.url.starts_with("http://") {
            bail!(
                "endpoint.url '{}' must start with https:// or http://",
                self.url
            );
        }
        if let Some(name) = &self.key_env
            && !is_env_name(name)
        {
            bail!(
                "endpoint.key_env '{name}' must be an environment variable name, such as LLM_API_KEY"
            );
        }
        let id = &self.provider;
        if id.is_empty() || id.contains(['/', '#']) || id.chars().any(char::is_whitespace) {
            bail!("endpoint.provider '{id}' must be one word without / or #");
        }
        if self.models.is_empty() {
            bail!("endpoint.models must name at least one model");
        }
        if let Some(m) = self
            .models
            .iter()
            .find(|m| m.is_empty() || m.contains('#') || m.chars().any(char::is_whitespace))
        {
            bail!("endpoint.models: '{m}' must be a model id without spaces or #");
        }
        Ok(())
    }
}

/// Whether `name` can be an environment variable: letters, digits and `_`,
/// not starting with a digit.
fn is_env_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// One agent CLI the daemon can drive: a runtime. The model is not part of
/// it; an agent profile picks the runtime and the model.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentSettings {
    /// Which driver understands this CLI's output.
    pub driver: DriverKind,
    /// The executable, for example `claude`.
    pub command: String,
    /// Extra arguments, for example the permission mode.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// The model passed to the CLI, set from the agent profile that runs
    /// it. The daemon file may not set it: `validate_agent` refuses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How hard the model thinks, set from the agent profile that runs it.
    /// Each driver turns it into its own flag, or ignores it when the CLI
    /// has none. Not a daemon-file setting; it comes from the profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Extra environment variables for the agent process.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Arguments that sign the CLI in, run from the web page. Each driver
    /// has a default; an empty list turns signing in from the page off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<Vec<String>>,
    /// Arguments that sign the CLI in with an API key read from stdin, for
    /// example `[login, --with-api-key]` for Codex. The page sends the key,
    /// then closes stdin. An empty list turns this off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_with_key: Option<Vec<String>>,
    /// Arguments that tell whether the CLI is signed in. Exit code 0 means
    /// it is, except OpenCode's `auth list`, which exits 0 even with no
    /// credentials and is read from its output. Each driver has a default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_status: Option<Vec<String>>,
    /// Argument lists for `command`, run in order before the daemon starts
    /// work: for example `[plugin, install, name@marketplace]`. They run at
    /// every start, so each must be safe to repeat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<Vec<String>>,
    /// A file, relative to the daemon file, that becomes the CLI's own
    /// instructions for every project: `~/.claude/CLAUDE.md` for Claude Code,
    /// `~/.codex/AGENTS.md` for Codex, `~/.bob/rules/amaru.md` for Bob.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<PathBuf>,
    /// The command line that installs or updates the CLI from the web page,
    /// program first. Each driver has a default (`npm install --global` of
    /// its package); an empty list turns the Install button off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<Vec<String>>,
    /// The command line that uninstalls the CLI from the web page, program
    /// first. Each driver has a default (`npm uninstall --global` of its
    /// package); an empty list turns the Uninstall button off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uninstall: Option<Vec<String>>,
    /// Arguments that sign the CLI out of an account. Each driver has a
    /// default; an empty list leaves the account's directory to be removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logout: Option<Vec<String>>,
    /// A self-hosted, OpenAI-compatible endpoint, for the OpenCode driver.
    /// Claude Code and Codex take theirs from variables in `env` instead
    /// (`ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<Box<EndpointSettings>>,
}

impl AgentSettings {
    /// A CLI with every setting at its default.
    pub fn bare(driver: DriverKind, command: &str) -> Self {
        Self {
            driver,
            command: command.to_owned(),
            args: Vec::new(),
            model: None,
            reasoning_effort: None,
            env: BTreeMap::new(),
            login: None,
            login_with_key: None,
            login_status: None,
            setup: Vec::new(),
            instructions: None,
            install: None,
            uninstall: None,
            logout: None,
            endpoint: None,
        }
    }

    /// The package of the driver's official CLI, as the package manager that
    /// installs it names it.
    pub const fn package(&self) -> &'static str {
        match self.driver {
            DriverKind::Claude => "@anthropic-ai/claude-code",
            DriverKind::Codex => "@openai/codex",
            DriverKind::Bob => "@ibm/bob",
            DriverKind::OpenCode => "@opencode/cli",
            DriverKind::Omp => "@oh-my-pi/pi-coding-agent",
        }
    }

    /// The command line that installs or updates the CLI, program first.
    /// oh-my-pi installs with bun: its npm bin is a `src/cli.ts` with a bun
    /// shebang, which npm running Node could not execute.
    pub fn install_command(&self) -> Vec<String> {
        self.install.clone().unwrap_or_else(|| match self.driver {
            DriverKind::Omp => strings(&["bun", "install", "--global", self.package()]),
            _ => strings(&[
                "npm",
                "install",
                "--global",
                "--no-audit",
                "--no-fund",
                self.package(),
            ]),
        })
    }

    /// The command line that uninstalls the CLI, program first.
    pub fn uninstall_command(&self) -> Vec<String> {
        self.uninstall.clone().unwrap_or_else(|| match self.driver {
            DriverKind::Omp => strings(&["bun", "remove", "--global", self.package()]),
            _ => strings(&["npm", "uninstall", "--global", self.package()]),
        })
    }

    /// The arguments that sign the CLI out.
    pub fn logout_args(&self) -> Vec<String> {
        self.logout.clone().unwrap_or_else(|| match self.driver {
            DriverKind::Claude => strings(&["auth", "logout"]),
            DriverKind::Codex => strings(&["logout"]),
            // Bob and OpenCode need an interactive choice (provider/credential);
            // omp has no logout command.
            DriverKind::Bob | DriverKind::OpenCode | DriverKind::Omp => Vec::new(),
        })
    }

    /// The arguments that sign the CLI in.
    pub fn login_args(&self) -> Vec<String> {
        self.login.clone().unwrap_or_else(|| match self.driver {
            DriverKind::Claude => strings(&["auth", "login"]),
            // OpenCode v2 requires an integration target and method in
            // non-interactive mode; "opencode" is its own provider and the
            // device flow prints a code/URL and waits, which the web page can
            // show. `--standalone` avoids the shared background service so
            // each account HOME can sign in independently.
            DriverKind::OpenCode => strings(&[
                "auth",
                "login",
                "opencode",
                "--method",
                "device",
                "--standalone",
            ]),
            DriverKind::Codex => strings(&["login", "--device-auth"]),
            // omp signs in to a model provider in the terminal, like Codex;
            // `anthropic` matches the default model, override `login` for
            // another provider such as `openai-codex`.
            DriverKind::Omp => strings(&["login", "anthropic"]),
            // Bob signs in through a browser in its own terminal UI only;
            // its headless runs read `BOB_API_KEY` instead.
            DriverKind::Bob => Vec::new(),
        })
    }

    /// The arguments that sign the CLI in with an API key on stdin. Claude
    /// Code and Bob read their keys from `ANTHROPIC_API_KEY` and
    /// `BOB_API_KEY` instead, so they have none.
    pub fn key_login_args(&self) -> Vec<String> {
        self.login_with_key
            .clone()
            .unwrap_or_else(|| match self.driver {
                // OpenCode stores credentials from its own sign-in flow; omp
                // reads its API key from `env`.
                DriverKind::Claude | DriverKind::Bob | DriverKind::OpenCode | DriverKind::Omp => {
                    Vec::new()
                }
                DriverKind::Codex => strings(&["login", "--with-api-key"]),
            })
    }

    /// The arguments that report whether the CLI is signed in.
    pub fn status_args(&self) -> Vec<String> {
        self.login_status
            .clone()
            .unwrap_or_else(|| match self.driver {
                DriverKind::Claude => strings(&["auth", "status", "--text"]),
                DriverKind::Codex => strings(&["login", "status"]),
                // An endpoint runtime reaches its own server with a key from
                // env, which `opencode auth list` does not show; trust the
                // install and let the first turn surface a bad key.
                DriverKind::OpenCode if self.endpoint.is_some() => Vec::new(),
                // `opencode auth list` exits 0 even with no credentials, so
                // we read its output and treat "no authenticated integrations"
                // as signed out (see login::status). `--standalone` avoids the
                // shared background service across account HOMEs.
                DriverKind::OpenCode => strings(&["auth", "list", "--standalone"]),
                // Bob has no status command, and omp has no safe exit-code one:
                // `omp auth export` exits 0 with no credentials; `omp token
                // <provider>` exits non-zero when unauthenticated but prints
                // the credential to stdout (which `status` surfaces); and `omp
                // usage` ignores an API key in `env` and calls the network. So
                // readiness trusts the install and a missing sign-in surfaces
                // on the first turn.
                DriverKind::Bob | DriverKind::Omp => Vec::new(),
            })
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

/// The name of a setting that belongs to an agent profile, not a runtime, if
/// the daemon file set one on a runtime: `model` or `reasoning_effort`.
const fn profile_only_setting(agent: &AgentSettings) -> Option<&'static str> {
    if agent.model.is_some() {
        Some("model")
    } else if agent.reasoning_effort.is_some() {
        Some("reasoning_effort")
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DriverKind {
    Claude,
    Codex,
    Bob,
    #[serde(rename = "opencode")]
    OpenCode,
    /// oh-my-pi, the `omp` CLI.
    #[serde(rename = "omp")]
    Omp,
}

impl DriverKind {
    /// Whether this driver turns a profile's `reasoning_effort` into a flag.
    /// Claude and Codex do; Bob and OpenCode have no such option, so an
    /// effort set for them has no effect.
    pub const fn uses_reasoning_effort(self) -> bool {
        matches!(self, Self::Claude | Self::Codex)
    }
}

/// Machine-wide settings.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonSettings {
    /// Database, mirrors and worktrees live here.
    #[serde(default = "default_state_dir")]
    pub state_dir: PathBuf,
    #[serde(default = "default_poll")]
    pub poll_interval: Span,
    /// Tickets in progress at once, never more than 2.
    #[serde(default = "default_parallel")]
    pub max_parallel: usize,
    /// The GitHub CLI; it reads the bot token from `GH_TOKEN`.
    #[serde(default = "default_gh")]
    pub gh: String,
    /// The host name of the GitHub instance: `github.com`, a GitHub
    /// Enterprise Server host such as `github.example.com`, or a
    /// `<name>.ghe.com` subdomain. Repositories are cloned from
    /// `https://<host>/`, `gh` gets it as `GH_HOST`, and links point to it.
    #[serde(default = "default_github_host")]
    pub github_host: String,
    /// The bot account, used by the assignee selector.
    #[serde(default)]
    pub bot_login: Option<String>,
    /// The runtimes declared in this file; more can be added on the web page.
    #[serde(default)]
    pub agents: BTreeMap<String, AgentSettings>,
    /// Project files, relative to this file; more projects can be added on
    /// the web page.
    #[serde(default)]
    pub projects: Vec<PathBuf>,
    /// The web interface that `amaru serve` starts.
    #[serde(default)]
    pub web: WebSettings,
    /// The prompt injection guard; on unless `enabled: false`.
    #[serde(default)]
    pub guard: GuardSettings,
    /// Wanaku, the MCP gateway that the container runs next to the daemon;
    /// off unless `enabled: true` or `AMARU_WANAKU=1`.
    #[serde(default)]
    pub wanaku: WanakuSettings,
    /// Remote hosts that run agent turns and checks.
    #[serde(default)]
    pub hosts: HostsSettings,
}

impl DaemonSettings {
    /// The GitHub instance's web address, without a trailing slash:
    /// `https://github.com`.
    pub fn github_url(&self) -> String {
        format!("https://{}", self.github_host)
    }
}

impl Default for DaemonSettings {
    fn default() -> Self {
        Self {
            state_dir: default_state_dir(),
            poll_interval: default_poll(),
            max_parallel: default_parallel(),
            gh: default_gh(),
            github_host: default_github_host(),
            bot_login: None,
            agents: BTreeMap::new(),
            projects: Vec::new(),
            web: WebSettings::default(),
            guard: GuardSettings::default(),
            wanaku: WanakuSettings::default(),
            hosts: HostsSettings::default(),
        }
    }
}

/// Remote hosts that run agent turns and checks for the daemon.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostsSettings {
    /// Off by default: the daemon runs everything locally.
    #[serde(default)]
    pub enabled: bool,
    /// What each host runs an agent with, by the host's `--name`. The
    /// daemon file's runtimes name paths of the daemon's own machine, so a
    /// host with the CLI elsewhere, or reaching a different endpoint, says
    /// so here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hosts: BTreeMap<String, HostSettings>,
}

impl HostsSettings {
    /// What `agent` runs with on `host`: the runtime's settings with the
    /// host's overrides applied, or the runtime's own when the host names
    /// none.
    pub fn on_host(&self, host: &str, agent: &str, settings: &AgentSettings) -> AgentSettings {
        let Some(over) = self.hosts.get(host).and_then(|h| h.agents.get(agent)) else {
            return settings.clone();
        };
        over.apply(settings)
    }

    /// How many tickets `host` runs at once: its `slots`, or 1 for a host
    /// the file does not name.
    pub fn slots(&self, host: &str) -> usize {
        self.hosts
            .get(host)
            .map_or_else(default_host_slots, |h| h.slots)
    }
}

/// One host's own settings.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostSettings {
    /// How many tickets the host runs at once, 1 by default. Each ticket
    /// has its own worktree on the host, build output and all, so disk is
    /// usually the limit before cores or memory: a Rust worktree with its
    /// `target/` can take 10 to 20 GB. Lowered on a reload while tickets
    /// run, the host keeps them and takes no new one until it is under the
    /// new number.
    #[serde(default = "default_host_slots")]
    pub slots: usize,
    /// What this host runs each agent with, by runtime name. A runtime the
    /// host does not name runs with the daemon file's settings.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, AgentOverride>,
}

impl Default for HostSettings {
    fn default() -> Self {
        Self {
            slots: default_host_slots(),
            agents: BTreeMap::new(),
        }
    }
}

const fn default_host_slots() -> usize {
    1
}

/// The most tickets one host may run at once.
pub const MAX_HOST_SLOTS: usize = 16;

/// What one host changes about one runtime. Everything else — the driver,
/// the login commands, the model — stays the runtime's.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentOverride {
    /// The executable on this host, when it is not the runtime's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Extra arguments on this host, replacing the runtime's when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// Environment variables merged over the runtime's: a name the runtime
    /// also sets takes this value, the rest are added. An endpoint the
    /// daemon reaches on a private network belongs here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

impl AgentOverride {
    /// `settings` as this host runs them.
    fn apply(&self, settings: &AgentSettings) -> AgentSettings {
        let mut out = settings.clone();
        if let Some(command) = &self.command {
            out.command.clone_from(command);
        }
        if let Some(args) = &self.args {
            out.args.clone_from(args);
        }
        out.env.extend(self.env.clone());
        out
    }
}

/// Untrusted text the guard checks before an agent reads it.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GuardInput {
    /// The issue title, body and comments, and the issues it references; for
    /// Jira, the description and comments.
    Issue,
    /// Each review, review comment and failed CI check of the pull request,
    /// the title of a pull request that was adopted, and the message of a
    /// commit someone else pushed to the branch that the daemon took in.
    Review,
    /// The output of a failed project check.
    Checks,
}

impl GuardInput {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::Review => "review",
            Self::Checks => "checks",
        }
    }
}

/// What happens when the guard gives no answer.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GuardOnError {
    /// Stop the ticket: no unchecked text reaches the agent.
    #[default]
    Block,
    /// Record the error and pass the text on.
    Allow,
}

/// The prompt injection guard: a command that classifies untrusted text
/// before the daemon gives it to an agent.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GuardSettings {
    /// On by default: turning it off lets any text reach the agent.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// The guard executable.
    #[serde(default = "default_guard_command")]
    pub command: String,
    /// The guard's own settings file, passed as `-c`, relative to the
    /// daemon file. Without it the guard uses its defaults.
    #[serde(default)]
    pub config: Option<PathBuf>,
    /// Which texts are checked.
    #[serde(default = "default_guard_inputs")]
    pub inputs: Vec<GuardInput>,
    #[serde(default)]
    pub on_error: GuardOnError,
    /// The longest a check, or the model download at start, may take.
    #[serde(default = "default_guard_timeout")]
    pub timeout: Span,
}

impl GuardSettings {
    /// Whether the guard checks this kind of text.
    pub fn checks(&self, input: GuardInput) -> bool {
        self.enabled && self.inputs.contains(&input)
    }

    /// Whether the command is the built-in `amaru-guard`, whose classifier
    /// is linked into the daemon.
    pub fn builtin(&self) -> bool {
        self.command == default_guard_command()
    }

    /// Whether the daemon runs the guard in its own process: the built-in
    /// guard, turned on. A custom command is spawned for each check instead.
    pub fn in_process(&self) -> bool {
        self.enabled && self.builtin()
    }
}

impl Default for GuardSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            command: default_guard_command(),
            config: None,
            inputs: default_guard_inputs(),
            on_error: GuardOnError::default(),
            timeout: default_guard_timeout(),
        }
    }
}

fn default_guard_command() -> String {
    "amaru-guard".into()
}
fn default_guard_inputs() -> Vec<GuardInput> {
    vec![GuardInput::Issue, GuardInput::Review]
}
const fn default_guard_timeout() -> Span {
    Span::secs(15 * 60)
}

/// The web interface and its HTTP API.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WebSettings {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Address and port to listen on. Only this machine can connect to the
    /// default; a container needs `0.0.0.0:8765` and a port mapping.
    #[serde(default = "default_listen")]
    pub listen: String,
}

impl Default for WebSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            listen: default_listen(),
        }
    }
}

fn default_listen() -> String {
    "127.0.0.1:8765".into()
}

/// Wanaku (<https://github.com/wanaku-ai/wanaku>), a governed MCP proxy
/// that audits every call. While it is on, every enabled HTTP MCP server is
/// a Wanaku forward, and agents reach them all through one gateway entry
/// instead of each server's own address.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WanakuSettings {
    /// Off by default; the container's entrypoint turns it on with
    /// `AMARU_WANAKU=1`, and `AMARU_WANAKU=0` turns it off.
    #[serde(default)]
    pub enabled: bool,
    /// Wanaku's management API, where the forwards are registered.
    #[serde(default = "default_wanaku_api")]
    pub api_url: String,
    /// Wanaku's MCP endpoint, as the agents reach it; a turn gets
    /// `<mcp_url>/<namespace>/mcp`.
    #[serde(default = "default_wanaku_mcp")]
    pub mcp_url: String,
    /// The host port Wanaku's Admin UI is published on. The web page links
    /// to it on the host the browser reached the page by, so the link works
    /// from another machine; `AMARU_WANAKU_UI_PORT` overrides it.
    #[serde(default = "default_wanaku_ui_port")]
    pub ui_port: u16,
    /// The Admin UI's whole address, for a link `ui_port` cannot make (a
    /// reverse proxy, another host); `AMARU_WANAKU_UI_URL` overrides it.
    #[serde(default)]
    pub ui_url: Option<String>,
    /// The Wanaku namespace every forward of Amaru's goes in.
    #[serde(default = "default_wanaku_namespace")]
    pub namespace: String,
}

impl Default for WanakuSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            api_url: default_wanaku_api(),
            mcp_url: default_wanaku_mcp(),
            ui_port: default_wanaku_ui_port(),
            ui_url: None,
            namespace: default_wanaku_namespace(),
        }
    }
}

impl WanakuSettings {
    /// These settings when Wanaku is on.
    pub fn on(&self) -> Option<&Self> {
        self.enabled.then_some(self)
    }

    /// The one MCP server every turn gets while Wanaku is on.
    pub fn gateway_url(&self) -> String {
        format!(
            "{}/{}/mcp",
            self.mcp_url.trim_end_matches('/'),
            self.namespace
        )
    }

    fn validate(&self) -> Result<()> {
        let urls = [
            ("api_url", Some(&self.api_url)),
            ("mcp_url", Some(&self.mcp_url)),
        ];
        let ui = ("ui_url", self.ui_url.as_ref());
        for (key, url) in urls.into_iter().chain([ui]) {
            let Some(url) = url else { continue };
            let scheme = url.starts_with("http://") || url.starts_with("https://");
            if !scheme || url.contains(char::is_whitespace) {
                bail!("wanaku.{key} '{url}' must be an http(s) URL");
            }
        }
        if self.ui_port == 0 {
            bail!("wanaku.ui_port must not be 0");
        }
        let ns = &self.namespace;
        let valid = (1..=63).contains(&ns.len())
            && ns
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !ns.starts_with('-')
            && !ns.ends_with('-');
        if !valid {
            bail!(
                "wanaku.namespace '{ns}' must be 1 to 63 lowercase letters, digits and hyphens, not starting or ending with a hyphen"
            );
        }
        Ok(())
    }
}

fn default_wanaku_api() -> String {
    "http://127.0.0.1:8080".into()
}
fn default_wanaku_mcp() -> String {
    "http://127.0.0.1:8081".into()
}
const fn default_wanaku_ui_port() -> u16 {
    8080
}
fn default_wanaku_namespace() -> String {
    "amaru".into()
}

fn default_state_dir() -> PathBuf {
    PathBuf::from("data")
}
const fn default_poll() -> Span {
    Span::secs(60)
}
const fn default_parallel() -> usize {
    2
}
fn default_gh() -> String {
    "gh".into()
}
fn default_github_host() -> String {
    DEFAULT_GITHUB_HOST.into()
}

/// Which issues the autonomous mode picks up.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IntakeSettings {
    /// An issue with any of these labels is eligible.
    #[serde(default)]
    pub labels: Vec<String>,
    /// An issue assigned to this login is eligible.
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default = "default_skip_labels")]
    pub skip_labels: Vec<String>,
    /// Labels that move an issue to the front, highest first.
    #[serde(default)]
    pub priority_labels: Vec<String>,
    /// An issue with this label is analyzed and gets the analysis as a
    /// comment, instead of being implemented. It is picked up like `labels`.
    /// Not set: no issue is analyzed because of a label.
    #[serde(default)]
    pub analyze_label: Option<String>,
    /// Also take tickets from the issues of the project's fork, picked with
    /// the same `labels` and `assignee`; promoting one opens the upstream
    /// issue too. Needs `fork`; not with `jira` or `tickets_from`. Milestone
    /// intake stays upstream only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fork_issues: bool,
}

impl Default for IntakeSettings {
    fn default() -> Self {
        Self {
            labels: Vec::new(),
            assignee: None,
            skip_labels: default_skip_labels(),
            priority_labels: Vec::new(),
            analyze_label: None,
            fork_issues: false,
        }
    }
}

fn default_skip_labels() -> Vec<String> {
    vec!["amaru:hold".into(), "needs-human".into()]
}

/// A verification command run in the worktree.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckSettings {
    pub name: String,
    pub run: String,
    #[serde(default = "default_check_timeout")]
    pub timeout: Span,
    /// The command waits on work done elsewhere, such as a GitHub Actions
    /// run: it runs without a worker slot when every check of the project
    /// is remote, and a failure is not run again to tell a flaky check,
    /// since the run costs a whole CI run.
    #[serde(default)]
    pub remote: bool,
}

const fn default_check_timeout() -> Span {
    Span::secs(30 * 60)
}

/// What a project does with the tickets of its `tickets_from` repository.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TicketsWork {
    /// Write the tests that the issue or pull request asks for.
    #[default]
    Tests,
    /// Implement the issue, as for an issue of the project's own repository.
    Implement,
}

/// Whether the daemon reviews its own work before publishing.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SelfReview {
    #[default]
    Off,
    SameAgent,
    OtherAgent,
    /// Review with the phase's agent (the effort map, else the ticket's).
    On,
    /// Let the ticket's effort decide whether to review. Refused until the
    /// adaptive self review arrives (#30).
    Adaptive,
}

impl SelfReview {
    /// Whether the change is reviewed before it is published, whatever the
    /// agent and strategy.
    pub const fn is_on(self) -> bool {
        !matches!(self, Self::Off)
    }
}

// Each bool is an independent on/off YAML field (`respond`, `fix_ci`,
// `resolve_threads`, `rerequest`); folding them into enums would change the
// config format, and would not read naturally in it.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewSettings {
    #[serde(default, rename = "self")]
    pub self_review: SelfReview,
    /// Agent used when `self` is `other_agent`.
    #[serde(default)]
    pub reviewer_agent: Option<String>,
    /// Act on reviews received on the pull request.
    #[serde(default = "yes")]
    pub respond: bool,
    /// Only these logins' reviews and comments reach the agent.
    #[serde(default)]
    pub reviewers: Vec<String>,
    #[serde(default = "default_review_rounds")]
    pub max_rounds: u32,
    /// Treat failing check runs on the pull request as review feedback.
    #[serde(default = "yes")]
    pub fix_ci: bool,
    /// Offer again a line comment the agent left unanswered, until it is
    /// answered or its review thread is resolved; at most once more.
    #[serde(default)]
    pub resolve_threads: bool,
    /// The emoji put on each review and comment the agent picks up.
    #[serde(default)]
    pub reaction: Reaction,
    /// Re-request a review from each person whose feedback was addressed, once
    /// the round is pushed and answered. Turn it off for projects that prefer a
    /// comment to a review request.
    #[serde(default = "yes")]
    pub rerequest: bool,
    /// Who reviews the project's pull requests once they are in the
    /// project's repository. It only changes what the page shows as waiting
    /// for you, never what the daemon does with a review.
    #[serde(default)]
    pub by: ReviewBy,
}

/// Who reviews a project's pull requests in the project's repository: see
/// `ReviewSettings::by` and `Ticket::waiting_on`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewBy {
    /// The user: a ticket awaiting review waits for them.
    Me,
    /// Someone else: a ticket awaiting review waits for others.
    #[default]
    Others,
}

impl Default for ReviewSettings {
    fn default() -> Self {
        Self {
            self_review: SelfReview::Off,
            reviewer_agent: None,
            respond: true,
            reviewers: Vec::new(),
            max_rounds: default_review_rounds(),
            fix_ci: true,
            resolve_threads: false,
            reaction: Reaction::default(),
            rerequest: true,
            by: ReviewBy::Others,
        }
    }
}

const fn yes() -> bool {
    true
}
const fn default_review_rounds() -> u32 {
    5
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSettings {
    #[serde(default = "default_keep_blocked")]
    pub keep_blocked: Retention,
    /// How the project frees the build output of the worktrees the cleanup
    /// keeps; `None` never frees it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean: Option<CleanSettings>,
}

impl Default for WorkspaceSettings {
    fn default() -> Self {
        Self {
            keep_blocked: default_keep_blocked(),
            clean: None,
        }
    }
}

/// A command that frees a worktree's build output and leaves the rest of
/// it alone, such as `cargo clean`, `mvn -q clean` or
/// `rm -rf node_modules dist`. It runs in the worktrees of tickets waiting
/// for a review, and of blocked ones still kept.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CleanSettings {
    /// The shell command, run in the worktree.
    pub run: String,
    #[serde(default = "default_clean_timeout")]
    pub timeout: Span,
    /// How long a worktree stays untouched before the daemon frees its build
    /// output on its own. A request from the page or `amaru clean --build`
    /// does not wait.
    #[serde(default = "default_clean_after")]
    pub after: Span,
}

const fn default_clean_timeout() -> Span {
    Span::secs(10 * 60)
}

const fn default_clean_after() -> Span {
    Span::secs(3_600)
}

const fn default_keep_blocked() -> Retention {
    Retention::For(Duration::from_secs(7 * 86_400))
}

/// Tickets of a project that live in Jira instead of GitHub issues; pull
/// requests still go to the GitHub repository.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct JiraSettings {
    /// The Jira server, for example `https://issues.apache.org/jira`.
    pub url: String,
    /// The Jira project key, for example `CAMEL`.
    pub project: String,
    /// The environment variable holding a personal access token. Reading
    /// public issues needs none; commenting does.
    #[serde(default = "default_jira_token_env")]
    pub token_env: String,
    /// Sign in with this user name and the token as its password instead of
    /// sending the token as a bearer token.
    #[serde(default)]
    pub user: Option<String>,
    /// Extra issues `amaru serve` picks up, as a JQL condition, for example
    /// `assignee = currentUser() AND labels = amaru`.
    #[serde(default)]
    pub jql: Option<String>,
    /// Comment on the Jira issue when work starts, stops or has a pull
    /// request. Needs the token.
    #[serde(default = "yes")]
    pub comment: bool,
}

impl JiraSettings {
    /// The token from the environment, or set on the web page as a secret
    /// of that name, when one is set.
    pub fn token(&self) -> Option<String> {
        crate::process::env_var(&self.token_env)
    }

    /// The Jira key of an issue number, for example `CAMEL-12345`.
    pub fn key(&self, number: u64) -> String {
        format!("{}-{number}", self.project)
    }

    pub fn browse_url(&self, number: u64) -> String {
        self.browse(&self.key(number))
    }

    /// The web page of the issue with this key.
    pub fn browse(&self, key: &str) -> String {
        format!("{}/browse/{key}", self.url.trim_end_matches('/'))
    }

    /// The issue number of a key of this project, `CAMEL-12345` or its
    /// browse URL.
    pub fn parse(&self, text: &str) -> Option<u64> {
        let text = text.trim().trim_end_matches('/');
        let key = text.rsplit('/').next().unwrap_or(text);
        let (project, number) = key.rsplit_once('-')?;
        if !project.eq_ignore_ascii_case(&self.project) {
            return None;
        }
        number.parse().ok()
    }
}

fn default_jira_token_env() -> String {
    "JIRA_TOKEN".into()
}

/// How much effort a ticket, or a phase of it, is worth: ordered so that
/// `Lite < Balanced < Max`.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Lite,
    #[default]
    Balanced,
    Max,
}

impl Level {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lite => "lite",
            Self::Balanced => "balanced",
            Self::Max => "max",
        }
    }
}

impl std::str::FromStr for Level {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.trim().to_ascii_lowercase().as_str() {
            "lite" => Ok(Self::Lite),
            "balanced" => Ok(Self::Balanced),
            "max" => Ok(Self::Max),
            other => Err(format!(
                "unknown effort level '{other}': use lite, balanced or max"
            )),
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How hard a model thinks on a turn: an agent profile's reasoning effort,
/// passed to the driver's own flag. This is not the ticket's effort `Level`
/// (lite/balanced/max); the two scale different things and are independent.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ReasoningEffort {
    /// The value as the profile, the database and the Claude `--effort` flag
    /// write it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    /// The value Codex accepts for `model_reasoning_effort`, which has no
    /// level above `high`: `xhigh` and `max` are capped to `high`.
    pub const fn codex(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High | Self::Xhigh | Self::Max => "high",
        }
    }
}

impl std::str::FromStr for ReasoningEffort {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.trim().to_ascii_lowercase().as_str() {
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" => Ok(Self::Xhigh),
            "max" => Ok(Self::Max),
            other => Err(format!(
                "unknown reasoning effort '{other}': use low, medium, high, xhigh or max"
            )),
        }
    }
}

impl fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether a phase is done, skipped, or decided by the ticket's effort. Used
/// by `plan`; the plan phase and its adaptive mode arrive in #29.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::enum_variant_names)]
pub enum Adaptive {
    #[default]
    Off,
    On,
    Adaptive,
}

/// The agent of each phase, for each effort level; empty by default, so the
/// phase keeps using the ticket's agent.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PhaseAgents {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub plan: BTreeMap<Level, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub implement: BTreeMap<Level, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub review: BTreeMap<Level, String>,
}

/// How a project scales the effort it spends on a ticket. Nothing changes
/// for a project that leaves this at its default.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EffortSettings {
    /// The level a ticket gets when nothing else sets one.
    #[serde(default)]
    pub default: Level,
    /// The ceiling the daemon never raises a ticket past; a person may still
    /// go above it on purpose.
    #[serde(default = "default_max_level")]
    pub max: Level,
    /// The agent that judges a ticket's effort: a runtime or `profile:<id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triage: Option<String>,
    /// Let a ticket escalate its own effort when it struggles (#31).
    #[serde(default)]
    pub escalate: bool,
    /// Globs that force the maximum effort when the change touches them (#30).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risk_paths: Vec<String>,
    /// The agent to run for each phase and level.
    #[serde(default, skip_serializing_if = "phase_agents_empty")]
    pub agents: PhaseAgents,
}

const fn default_max_level() -> Level {
    Level::Max
}

fn phase_agents_empty(agents: &PhaseAgents) -> bool {
    agents.plan.is_empty() && agents.implement.is_empty() && agents.review.is_empty()
}

impl Default for EffortSettings {
    fn default() -> Self {
        Self {
            default: Level::default(),
            max: default_max_level(),
            triage: None,
            escalate: false,
            risk_paths: Vec::new(),
            agents: PhaseAgents::default(),
        }
    }
}

/// When fork-first work is promoted upstream.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PromoteMode {
    /// Once a person presses Promote and approves the upstream drafts.
    OnReady,
}

/// Settings for one repository.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSettings {
    /// `owner/name` on GitHub.
    pub repo: String,
    #[serde(default = "default_base")]
    pub base_branch: String,
    /// Push branches to this fork and open pull requests upstream.
    #[serde(default)]
    pub fork: Option<String>,
    /// Work on upstream issues inside the fork first, and open the upstream
    /// pull request only once a person promotes and approves the work. Needs
    /// `fork`; not with `jira` or `tickets_from`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promote: Option<PromoteMode>,
    #[serde(default = "default_prefix")]
    pub branch_prefix: String,
    /// Delete the branch Amaru pushed once its pull request merges, from the
    /// repository it was pushed to. Never for adopted pull requests, and not
    /// while a stacked ticket still targets the branch.
    #[serde(default = "yes")]
    pub delete_merged_branches: bool,
    /// Take this project's tickets from Jira instead of GitHub issues.
    #[serde(default)]
    pub jira: Option<JiraSettings>,
    /// Take this project's tickets from the issues and pull requests of
    /// another GitHub repository, `owner/name`, and do their work here.
    #[serde(default)]
    pub tickets_from: Option<String>,
    /// What the work on a `tickets_from` ticket is: write its tests here
    /// (the default), or implement it here.
    #[serde(default)]
    pub tickets_work: TicketsWork,
    #[serde(default)]
    pub intake: IntakeSettings,
    /// Name of the agent in the daemon file.
    pub agent: String,
    #[serde(default = "default_step_timeout")]
    pub step_timeout: Span,
    /// Stop an agent turn that prints nothing for this long; `0` never does.
    #[serde(default = "default_idle_timeout")]
    pub idle_timeout: Span,
    /// Run only on accounts limited to this project: an account open to any
    /// project, and a runtime's default sign-in unless limited here, are
    /// refused.
    #[serde(default)]
    pub own_accounts_only: bool,
    #[serde(default)]
    pub checks: Vec<CheckSettings>,
    #[serde(default = "default_fix_rounds")]
    pub max_fix_rounds: u32,
    #[serde(default)]
    pub review: ReviewSettings,
    #[serde(default)]
    pub workspace: WorkspaceSettings,
    /// Whether the ticket plans before it implements. Parsed now; the plan
    /// phase gives it behaviour (#29), so a non-`off` value is refused until
    /// then.
    #[serde(default)]
    pub plan: Adaptive,
    /// How the project scales its effort per ticket and phase.
    #[serde(default, skip_serializing_if = "effort_is_default")]
    pub effort: EffortSettings,
}

fn effort_is_default(effort: &EffortSettings) -> bool {
    *effort == EffortSettings::default()
}

impl ProjectSettings {
    /// Whether `ticket` takes a worker slot now. The states that need an
    /// agent do ([`State::needs_worker`]). The checks do too, so that a
    /// heavy build cannot run once per ticket at the same time, unless
    /// every check of the project waits on work done elsewhere (`remote`),
    /// which costs this machine nothing. A failed check takes a slot for
    /// the agent's fix either way.
    pub fn ticket_uses_worker(&self, ticket: &Ticket) -> bool {
        ticket.state.needs_worker()
            || (ticket.state == State::Checking
                && (ticket.fixing_checks() || !self.checks_run_elsewhere()))
    }

    /// Whether the project has checks and every one waits on work done
    /// elsewhere.
    fn checks_run_elsewhere(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|c| c.remote)
    }

    /// The agents this project runs: its own, and the reviewer of an
    /// `other_agent` self-review.
    pub fn agents(&self) -> Vec<&str> {
        let mut names = vec![self.agent.as_str()];
        if self.review.self_review == SelfReview::OtherAgent
            && let Some(reviewer) = self.review.reviewer_agent.as_deref()
            && reviewer != self.agent
        {
            names.push(reviewer);
        }
        for extra in self.effort_agents() {
            if !names.contains(&extra) {
                names.push(extra);
            }
        }
        names
    }

    /// The agents named in `effort`: the triage agent and every phase agent,
    /// deduped. Each is a runtime name or `profile:<id>`.
    pub fn effort_agents(&self) -> Vec<&str> {
        let maps = [
            &self.effort.agents.plan,
            &self.effort.agents.implement,
            &self.effort.agents.review,
        ];
        let named = self.effort.triage.as_deref().into_iter().chain(
            maps.into_iter()
                .flat_map(|m| m.values().map(String::as_str)),
        );
        let mut names: Vec<&str> = Vec::new();
        for name in named {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }

    /// The GitHub repository the tickets come from: `tickets_from`, or the
    /// project itself.
    pub fn tickets_repo(&self) -> &str {
        self.tickets_from.as_deref().unwrap_or(&self.repo)
    }

    /// The repository this project writes tests for: its `tickets_from`,
    /// unless its tickets are implemented here.
    pub fn tests_for(&self) -> Option<&str> {
        match self.tickets_work {
            TicketsWork::Tests => self.tickets_from.as_deref(),
            TicketsWork::Implement => None,
        }
    }

    /// How people name an issue: `CAMEL-12345` or `owner/name#42`.
    pub fn issue_name(&self, number: u64) -> String {
        match &self.jira {
            Some(jira) => jira.key(number),
            None => format!("{}#{number}", self.tickets_repo()),
        }
    }

    /// The kind-aware reference to the project's issue `number`: a Jira key, an
    /// issue of the `tickets_from` repository, or a GitHub issue of the
    /// project's own repository. The one place that turns a bare number into
    /// the thing the project's tracker knows it by.
    pub fn issue_ref(&self, number: u64) -> crate::ticket::IssueRef {
        use crate::ticket::IssueRef;
        if let Some(jira) = &self.jira {
            IssueRef::Jira(jira.key(number))
        } else if let Some(from) = &self.tickets_from {
            IssueRef::External {
                repo: from.clone(),
                number,
            }
        } else {
            IssueRef::GitHub(number)
        }
    }
}

fn default_base() -> String {
    "main".into()
}
fn default_prefix() -> String {
    "amaru/".into()
}
const fn default_step_timeout() -> Span {
    Span::secs(45 * 60)
}
const fn default_idle_timeout() -> Span {
    Span::secs(30 * 60)
}
const fn default_fix_rounds() -> u32 {
    3
}

/// The daemon's settings: the daemon file with every project it lists, and
/// the runtimes, projects and policy stored from the web page.
#[derive(Clone, Debug)]
pub struct Settings {
    pub daemon: DaemonSettings,
    pub projects: Vec<ProjectSettings>,
    /// Directory of the daemon file; relative paths resolve against it.
    pub base_dir: PathBuf,
    /// Which settings come from the daemon file, and what was left out.
    pub sources: Sources,
}

/// The most tickets the daemon will work on at once.
pub const MAX_PARALLEL: usize = 4;

/// The daemon file read when none is named.
pub const DEFAULT_FILE: &str = "amaru.yaml";
/// The environment variable naming the daemon file.
pub const CONFIG_ENV: &str = "AMARU_CONFIG";
/// The environment variable that overrides `state_dir`.
pub const STATE_DIR_ENV: &str = "AMARU_STATE_DIR";
/// The environment variable that overrides `web.listen`.
pub const LISTEN_ENV: &str = "AMARU_LISTEN";
/// The environment variable that overrides `github_host`.
pub const GITHUB_HOST_ENV: &str = "AMARU_GITHUB_HOST";
/// The host of public GitHub.
pub const DEFAULT_GITHUB_HOST: &str = "github.com";
/// The environment variable that overrides `wanaku.enabled`: `1` or `0`.
pub const WANAKU_ENV: &str = "AMARU_WANAKU";
/// The environment variable that overrides `wanaku.ui_url`.
pub const WANAKU_UI_ENV: &str = "AMARU_WANAKU_UI_URL";
/// The environment variable that overrides `wanaku.ui_port`.
pub const WANAKU_UI_PORT_ENV: &str = "AMARU_WANAKU_UI_PORT";

fn read_yaml<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    serde_yaml::from_str(&text).with_context(|| format!("invalid {}", path.display()))
}

fn is_repo_name(name: &str) -> bool {
    name.split_once('/').is_some_and(|(owner, repo)| {
        [owner, repo].iter().all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    })
}

/// The project's repository, its fork and the repository its tickets come
/// from.
/// A GitHub host is a host name, with an optional port: no scheme, path or
/// spaces, which would make the clone URLs and links wrong.
fn validate_github_host(host: &str) -> Result<()> {
    let valid = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
        && !host.starts_with(['.', '-', ':']);
    if !valid {
        bail!(
            "github_host '{host}' must be a host name such as github.com or github.example.com, without https:// or a path"
        );
    }
    Ok(())
}

fn validate_repos(project: &ProjectSettings) -> Result<()> {
    let repo = &project.repo;
    if !is_repo_name(repo) {
        bail!("repo '{repo}' must be owner/name");
    }
    if let Some(fork) = &project.fork
        && (!is_repo_name(fork) || fork.eq_ignore_ascii_case(repo))
    {
        bail!("{repo}: fork must be owner/name and differ from repo");
    }
    if let Some(from) = &project.tickets_from
        && (!is_repo_name(from) || from.eq_ignore_ascii_case(repo) || project.jira.is_some())
    {
        bail!("{repo}: tickets_from must be owner/name, differ from repo, and not come with jira");
    }
    if project.tickets_from.is_none() && project.tickets_work != TicketsWork::default() {
        bail!("{repo}: tickets_work needs tickets_from");
    }
    validate_promote(project)?;
    validate_fork_issues(project)
}

/// Tickets from fork issues come from the fork, next to the project's own
/// GitHub issues.
fn validate_fork_issues(project: &ProjectSettings) -> Result<()> {
    let repo = &project.repo;
    if !project.intake.fork_issues {
        return Ok(());
    }
    if project.fork.is_none() {
        bail!("{repo}: intake.fork_issues needs a fork to take issues from");
    }
    if project.jira.is_some() || project.tickets_from.is_some() {
        bail!("{repo}: intake.fork_issues is not for projects with jira or tickets_from");
    }
    Ok(())
}

/// Promotion works on upstream GitHub issues only, through the fork.
fn validate_promote(project: &ProjectSettings) -> Result<()> {
    let repo = &project.repo;
    if project.promote.is_none() {
        return Ok(());
    }
    if project.fork.is_none() {
        bail!("{repo}: promote needs a fork to work on first");
    }
    if project.jira.is_some() || project.tickets_from.is_some() {
        bail!(
            "{repo}: promote works on GitHub issues of the project only, not with jira or tickets_from"
        );
    }
    Ok(())
}

impl Settings {
    /// Read and check a daemon file and its project files.
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let daemon: DaemonSettings =
            serde_yaml::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
        let base_dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let projects = daemon
            .projects
            .iter()
            .map(|p| read_yaml(&base_dir.join(p)))
            .collect::<Result<Vec<ProjectSettings>>>()?;
        let sources = Sources::of_file(path, &text, &daemon, &projects);
        let settings = Self {
            daemon,
            projects,
            base_dir,
            sources,
        };
        settings.validate()?;
        Ok(settings)
    }

    /// The settings without a daemon file: every default, with the state in
    /// `home`. Runtimes and projects come from the web page.
    pub fn empty(home: &Path) -> Self {
        let daemon = DaemonSettings {
            state_dir: PathBuf::from("."),
            ..DaemonSettings::default()
        };
        Self {
            daemon,
            projects: Vec::new(),
            base_dir: home.to_path_buf(),
            sources: Sources::default(),
        }
    }

    /// Read the daemon file at `path`, or, without one, the `amaru.yaml` of
    /// the working directory when it exists, else start from the defaults
    /// with the state in `home`. `env` overrides the bootstrap settings.
    pub fn bootstrap(
        path: Option<&Path>,
        home: &Path,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        let fallback = Path::new(DEFAULT_FILE);
        let mut settings = match path {
            Some(path) => Self::load(path)?,
            None if fallback.is_file() => Self::load(fallback)?,
            None => Self::empty(home),
        };
        settings.override_from(env)?;
        Ok(settings)
    }

    /// Apply `AMARU_STATE_DIR`, `AMARU_LISTEN` and Wanaku's variables.
    fn override_from(&mut self, env: &dyn Fn(&str) -> Option<String>) -> Result<()> {
        self.override_wanaku(env)?;
        if let Some(dir) = env(STATE_DIR_ENV) {
            let dir = PathBuf::from(dir);
            self.daemon.state_dir = if dir.is_absolute() {
                dir
            } else {
                std::env::current_dir()?.join(dir)
            };
            self.sources.overridden.push(STATE_DIR_ENV.into());
        }
        if let Some(listen) = env(LISTEN_ENV) {
            self.daemon.web.listen = listen;
            self.sources.overridden.push(LISTEN_ENV.into());
        }
        if let Some(host) = env(GITHUB_HOST_ENV) {
            self.daemon.github_host = host.trim().to_owned();
            self.sources.overridden.push(GITHUB_HOST_ENV.into());
        }
        self.validate_daemon()
    }

    /// Apply `AMARU_WANAKU`, `AMARU_WANAKU_UI_PORT` and `AMARU_WANAKU_UI_URL`.
    fn override_wanaku(&mut self, env: &dyn Fn(&str) -> Option<String>) -> Result<()> {
        if let Some(on) = env(WANAKU_ENV) {
            self.daemon.wanaku.enabled = match on.trim() {
                "1" | "true" => true,
                "0" | "false" => false,
                other => bail!("{WANAKU_ENV} '{other}' must be 1 or 0"),
            };
            self.sources.overridden.push(WANAKU_ENV.into());
        }
        if let Some(port) = env(WANAKU_UI_PORT_ENV) {
            self.daemon.wanaku.ui_port = port
                .trim()
                .parse()
                .with_context(|| format!("{WANAKU_UI_PORT_ENV} '{port}' is not a port"))?;
            self.sources.overridden.push(WANAKU_UI_PORT_ENV.into());
        }
        if let Some(url) = env(WANAKU_UI_ENV) {
            self.daemon.wanaku.ui_url = Some(url);
            self.sources.overridden.push(WANAKU_UI_ENV.into());
        }
        Ok(())
    }

    pub fn state_dir(&self) -> PathBuf {
        self.base_dir.join(&self.daemon.state_dir)
    }

    pub fn project(&self, repo: &str) -> Option<&ProjectSettings> {
        self.projects
            .iter()
            .find(|p| p.repo.eq_ignore_ascii_case(repo))
    }

    /// The project that takes its tickets from `repo`, to test or implement
    /// them.
    pub fn taking_tickets_from(&self, repo: &str) -> Option<&ProjectSettings> {
        self.projects.iter().find(|p| {
            p.tickets_from
                .as_deref()
                .is_some_and(|f| f.eq_ignore_ascii_case(repo))
        })
    }

    /// The project whose fork is `repo` and takes tickets from its issues
    /// (`intake.fork_issues`).
    pub fn fork_of(&self, repo: &str) -> Option<&ProjectSettings> {
        self.projects.iter().find(|p| {
            p.intake.fork_issues
                && p.fork
                    .as_deref()
                    .is_some_and(|f| f.eq_ignore_ascii_case(repo))
        })
    }

    /// The project and issue number of a Jira key or browse URL.
    pub fn jira_issue(&self, text: &str) -> Option<(&ProjectSettings, u64)> {
        self.projects.iter().find_map(|p| {
            let number = p.jira.as_ref()?.parse(text)?;
            Some((p, number))
        })
    }

    pub fn agent(&self, name: &str) -> Result<&AgentSettings> {
        self.daemon
            .agents
            .get(name)
            .with_context(|| format!("agent '{name}' is not defined in the daemon file"))
    }

    fn validate(&self) -> Result<()> {
        self.validate_daemon()?;
        for (name, agent) in &self.daemon.agents {
            self.validate_agent(name, agent)?;
        }
        for project in &self.projects {
            self.validate_project(project)?;
        }
        Ok(())
    }

    fn validate_daemon(&self) -> Result<()> {
        if self.daemon.max_parallel > MAX_PARALLEL {
            bail!("max_parallel must be between 0 and {MAX_PARALLEL}");
        }
        if self.daemon.max_parallel == 0 && !self.daemon.hosts.enabled {
            bail!("max_parallel is 0 and hosts are off: nothing would run a ticket");
        }
        for (name, host) in &self.daemon.hosts.hosts {
            if !(1..=MAX_HOST_SLOTS).contains(&host.slots) {
                bail!("hosts.hosts.{name}.slots must be between 1 and {MAX_HOST_SLOTS}");
            }
        }
        if self
            .daemon
            .web
            .listen
            .parse::<std::net::SocketAddr>()
            .is_err()
        {
            bail!(
                "web.listen '{}' must be an address and a port, such as 127.0.0.1:8765",
                self.daemon.web.listen
            );
        }
        validate_github_host(&self.daemon.github_host)?;
        if self.daemon.hosts.enabled && !self.daemon.web.enabled {
            bail!("hosts.enabled needs web.enabled: the host protocol runs over the web server");
        }
        self.daemon.wanaku.validate()
    }

    /// Check a runtime as these settings would run it.
    pub fn validate_agent(&self, name: &str, agent: &AgentSettings) -> Result<()> {
        if let Some(field) = profile_only_setting(agent) {
            bail!(
                "agent '{name}': {field} is not a runtime setting; set it on an agent profile (a role's Profiles tab)"
            );
        }
        if let Some(endpoint) = &agent.endpoint {
            if agent.driver != DriverKind::OpenCode {
                bail!(
                    "agent '{name}': endpoint is for the opencode driver; point this CLI at an endpoint with its own variables in env"
                );
            }
            endpoint
                .validate()
                .with_context(|| format!("agent '{name}'"))?;
        }
        if agent.setup.iter().any(Vec::is_empty) {
            bail!("agent '{name}': a setup step needs at least one argument");
        }
        if let Some(file) = &agent.instructions {
            let path = self.base_dir.join(file);
            if !path.is_file() {
                bail!(
                    "agent '{name}': instructions file {} does not exist",
                    path.display()
                );
            }
        }
        Ok(())
    }

    /// A fork that gives its issues (`intake.fork_issues`) is not a project
    /// too: its issues would be tickets of both, claimed twice.
    fn validate_fork_project(&self, project: &ProjectSettings) -> Result<()> {
        let repo = &project.repo;
        let fork = project
            .fork
            .as_deref()
            .filter(|_| project.intake.fork_issues);
        if let Some(fork) = fork.filter(|f| self.project(f).is_some()) {
            bail!("{repo}: intake.fork_issues takes the issues of {fork}, which is a project too");
        }
        if let Some(upstream) = self.fork_of(repo) {
            let upstream = &upstream.repo;
            bail!(
                "{repo}: {upstream} takes this repository's issues as its fork (intake.fork_issues)"
            );
        }
        Ok(())
    }

    /// The project's agent and its reviewer are runtimes of these settings. A
    /// profile is left for the store to check, as `effort_agents` are (see
    /// `validate_effort`): these settings cannot read it.
    fn validate_agents(&self, project: &ProjectSettings) -> Result<()> {
        if !project.agent.starts_with(crate::agents::PROFILE_PREFIX) {
            self.agent(&project.agent)?;
        }
        if project.review.self_review == SelfReview::OtherAgent {
            let reviewer = project
                .review
                .reviewer_agent
                .as_deref()
                .context("review.reviewer_agent is required for other_agent")?;
            if !reviewer.starts_with(crate::agents::PROFILE_PREFIX) {
                self.agent(reviewer)?;
            }
        }
        Ok(())
    }

    /// Check a project against these settings' runtimes (see
    /// `validate_agents` for its agents).
    pub fn validate_project(&self, project: &ProjectSettings) -> Result<()> {
        let repo = &project.repo;
        validate_repos(project)?;
        self.validate_fork_project(project)?;
        self.validate_agents(project)?;
        self.validate_effort(project)?;
        if let Some(clean) = &project.workspace.clean
            && clean.run.trim().is_empty()
        {
            bail!("{repo}: workspace.clean.run must not be empty");
        }
        if let Some(jira) = &project.jira {
            let key = &jira.project;
            if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                bail!("{repo}: jira.project '{key}' must be a Jira project key");
            }
            if !jira.url.starts_with("https://") && !jira.url.starts_with("http://") {
                bail!("{repo}: jira.url must be an http(s) URL");
            }
            // A Jira project may be claimed by hand only.
            return Ok(());
        }
        if project.intake.labels.is_empty() && project.intake.assignee.is_none() {
            bail!("{repo}: intake needs labels, an assignee, or both");
        }
        Ok(())
    }

    /// Check a project's effort settings: the levels it names must exist, the
    /// ceiling must not sit below the default, and the modes that have no
    /// behaviour yet are refused so nobody configures a no-op.
    fn validate_effort(&self, project: &ProjectSettings) -> Result<()> {
        let repo = &project.repo;
        if project.effort.max < project.effort.default {
            bail!(
                "{repo}: effort.max ({}) must not be below effort.default ({})",
                project.effort.max,
                project.effort.default
            );
        }
        // Profiles live in the database, which the settings cannot read; the
        // sign-in and account checks cover them through `effort_agents`.
        for name in project.effort_agents() {
            if !name.starts_with(crate::agents::PROFILE_PREFIX) && self.agent(name).is_err() {
                bail!("{repo}: effort names agent '{name}', which the daemon file does not define");
            }
        }
        if (project.plan == Adaptive::Adaptive
            || project.review.self_review == SelfReview::Adaptive)
            && project.effort.triage.is_none()
        {
            bail!("{repo}: effort.triage is required when plan or review.self is adaptive");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAEMON: &str =
        "agents:\n  claude:\n    driver: claude\n    command: claude\nprojects: [demo.yaml]\n";
    const PROJECT: &str = "repo: me/demo\nagent: claude\nintake:\n  labels: [amaru]\n";

    fn load(daemon: &str, project: &str) -> Result<Settings> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("daemon.yaml"), daemon)?;
        std::fs::write(dir.path().join("demo.yaml"), project)?;
        Settings::load(&dir.path().join("daemon.yaml"))
    }

    #[test]
    fn loads_with_defaults() {
        let settings = load(DAEMON, PROJECT).unwrap();
        assert_eq!(settings.daemon.max_parallel, 2);
        assert_eq!(settings.daemon.poll_interval, Span::secs(60));
        let project = settings.project("ME/demo").unwrap();
        assert_eq!(project.base_branch, "main");
        assert_eq!(project.review.self_review, SelfReview::Off);
        assert!(project.review.respond);
        assert!(project.review.rerequest);
        assert_eq!(project.review.reaction, Reaction::ThumbsUp);
        assert_eq!(
            project.workspace.keep_blocked,
            Retention::For(Duration::from_secs(604_800))
        );
        assert_eq!(project.workspace.clean, None);
        assert_eq!(settings.daemon.github_host, "github.com");
        assert_eq!(settings.daemon.github_url(), "https://github.com");
    }

    #[test]
    fn github_host_names_another_instance() {
        let daemon = format!("github_host: github.example.com\n{DAEMON}");
        let settings = load(&daemon, PROJECT).unwrap();
        assert_eq!(settings.daemon.github_url(), "https://github.example.com");
        let with_port = format!("github_host: git.corp:8443\n{DAEMON}");
        assert!(load(&with_port, PROJECT).is_ok());
        for bad in [
            "https://github.example.com",
            "github.example.com/",
            "''",
            "a b",
        ] {
            let daemon = format!("github_host: {bad}\n{DAEMON}");
            let error = load(&daemon, PROJECT).unwrap_err();
            assert!(
                format!("{error:#}").contains("github_host"),
                "{bad}: {error:#}"
            );
        }
    }

    #[test]
    fn the_environment_sets_the_github_host() {
        let home = tempfile::tempdir().unwrap();
        let env = |name: &str| (name == GITHUB_HOST_ENV).then(|| " github.example.com ".to_owned());
        let settings = Settings::bootstrap(None, home.path(), &env).unwrap();
        assert_eq!(settings.daemon.github_host, "github.example.com");
        assert_eq!(settings.sources.overridden, [GITHUB_HOST_ENV]);
        let bad = |name: &str| (name == GITHUB_HOST_ENV).then(|| "https://x".to_owned());
        assert!(Settings::bootstrap(None, home.path(), &bad).is_err());
    }

    #[test]
    fn effort_defaults_keep_todays_behaviour() {
        let project = load(DAEMON, PROJECT).unwrap().projects.remove(0);
        assert_eq!(project.plan, Adaptive::Off);
        assert_eq!(project.effort, EffortSettings::default());
        assert_eq!(project.effort.default, Level::Balanced);
        assert_eq!(project.effort.max, Level::Max);
        assert!(project.effort_agents().is_empty());
        // The default effort is left out of the project's serialized form.
        let json = serde_json::to_value(&project).unwrap();
        assert!(json.get("effort").is_none());
    }

    #[test]
    fn same_and_other_agent_still_pick_the_reviewer() {
        let daemon = DAEMON.replace(
            "  claude:\n    driver: claude\n    command: claude\n",
            "  claude:\n    driver: claude\n    command: claude\n  other:\n    driver: claude\n    command: other\n",
        );
        let same = format!("{PROJECT}review:\n  self: same_agent\n");
        let project = load(&daemon, &same).unwrap().projects.remove(0);
        assert_eq!(project.review.self_review, SelfReview::SameAgent);
        assert!(project.review.self_review.is_on());
        assert_eq!(project.agents(), vec!["claude"]);

        let other = format!("{PROJECT}review:\n  self: other_agent\n  reviewer_agent: other\n");
        let project = load(&daemon, &other).unwrap().projects.remove(0);
        assert_eq!(project.agents(), vec!["claude", "other"]);
    }

    #[test]
    fn reads_an_effort_block() {
        let daemon = DAEMON.replace(
            "  claude:\n    driver: claude\n    command: claude\n",
            "  claude:\n    driver: claude\n    command: claude\n  other:\n    driver: claude\n    command: other\n",
        );
        let effort = format!(
            "{PROJECT}effort:\n  default: lite\n  max: max\n  triage: claude\n  agents:\n    implement: {{balanced: other, max: claude}}\n    review: {{balanced: other}}\n"
        );
        let project = load(&daemon, &effort).unwrap().projects.remove(0);
        assert_eq!(project.effort.default, Level::Lite);
        assert_eq!(project.effort.triage.as_deref(), Some("claude"));
        assert_eq!(
            project
                .effort
                .agents
                .implement
                .get(&Level::Balanced)
                .map(String::as_str),
            Some("other")
        );
        // The triage and phase agents are offered to the sign-in checks.
        let mut agents = project.effort_agents();
        agents.sort_unstable();
        assert_eq!(agents, vec!["claude", "other"]);
        // The map round-trips with the level names as keys.
        let json = serde_json::to_value(&project.effort).unwrap();
        assert_eq!(json["agents"]["implement"]["balanced"], "other");
    }

    #[test]
    fn refuses_bad_effort() {
        // An unknown agent anywhere in effort is refused.
        let bad = format!("{PROJECT}effort:\n  agents:\n    implement: {{balanced: nope}}\n");
        assert!(load(DAEMON, &bad).unwrap_err().to_string().contains("nope"));
        // The ceiling may not sit below the default.
        let low = format!("{PROJECT}effort:\n  default: max\n  max: lite\n");
        let err = load(DAEMON, &low).unwrap_err().to_string();
        assert!(err.contains("effort.max"), "{err}");
    }

    #[test]
    fn refuses_modes_without_behaviour_yet() {
        // `plan: on` is available now (#29); `adaptive` needs a triage agent.
        let on = format!("{PROJECT}plan: on\n");
        assert!(load(DAEMON, &on).is_ok());
        let adaptive = format!("{PROJECT}plan: adaptive\n");
        let err = load(DAEMON, &adaptive).unwrap_err().to_string();
        assert!(err.contains("triage is required"), "{err}");
        let with_triage = format!("{PROJECT}plan: adaptive\neffort:\n  triage: claude\n");
        assert!(load(DAEMON, &with_triage).is_ok());
        // `on` and `adaptive` self-review are available now (#30); `adaptive`
        // needs a triage agent, like adaptive planning.
        let review_on = format!("{PROJECT}review:\n  self: on\n");
        assert!(load(DAEMON, &review_on).is_ok());
        let adaptive = format!("{PROJECT}review:\n  self: adaptive\n");
        let err = load(DAEMON, &adaptive).unwrap_err().to_string();
        assert!(err.contains("triage is required"), "{err}");
        let with_triage =
            format!("{PROJECT}review:\n  self: adaptive\neffort:\n  triage: claude\n");
        assert!(load(DAEMON, &with_triage).is_ok());
    }

    #[test]
    fn a_runtime_names_no_model() {
        let daemon = DAEMON.replace("command: claude\n", "command: claude\n    model: opus\n");
        let error = load(&daemon, PROJECT).unwrap_err().to_string();
        assert!(error.contains("agent profile"), "{error}");
        let settings = load(DAEMON, PROJECT).unwrap();
        assert_eq!(settings.agent("claude").unwrap().model, None);
    }

    /// The daemon file with an OpenCode runtime `local` whose endpoint
    /// block is `endpoint` (indented under the runtime).
    fn with_endpoint(endpoint: &str) -> String {
        DAEMON.replace(
            "projects:",
            &format!("  local:\n    driver: opencode\n    command: opencode\n{endpoint}projects:"),
        )
    }

    #[test]
    fn an_opencode_runtime_takes_an_endpoint() {
        let daemon = with_endpoint(
            "    endpoint:\n      url: https://llm.example.com/v1\n      key_env: LLM_API_KEY\n      models: [qwen3-coder]\n",
        );
        let settings = load(&daemon, PROJECT).unwrap();
        let endpoint = settings.agent("local").unwrap().endpoint.clone().unwrap();
        assert_eq!(endpoint.url, "https://llm.example.com/v1");
        assert_eq!(endpoint.key_env.as_deref(), Some("LLM_API_KEY"));
        assert_eq!(endpoint.models, ["qwen3-coder"]);
        assert_eq!(endpoint.provider, DEFAULT_ENDPOINT_PROVIDER);
        assert_eq!(settings.agent("claude").unwrap().endpoint, None);
    }

    #[test]
    fn a_bad_endpoint_is_refused() {
        let cases = [
            ("url: llm.example.com\n      models: [m]", "endpoint.url"),
            (
                "url: http://llm\n      key_env: LLM-KEY\n      models: [m]",
                "key_env",
            ),
            ("url: http://llm\n      models: []", "endpoint.models"),
            ("url: http://llm\n      models: [a b]", "endpoint.models"),
            (
                "url: http://llm\n      models: [m]\n      provider: a/b",
                "endpoint.provider",
            ),
            (
                "url: http://llm\n      models: [m]\n      token: x",
                "unknown field",
            ),
        ];
        for (block, expected) in cases {
            let daemon = with_endpoint(&format!("    endpoint:\n      {block}\n"));
            let error = format!("{:#}", load(&daemon, PROJECT).unwrap_err());
            assert!(error.contains(expected), "{block}: {error}");
        }
    }

    #[test]
    fn only_opencode_takes_an_endpoint() {
        let daemon = DAEMON.replace(
            "command: claude\n",
            "command: claude\n    endpoint:\n      url: http://llm\n      models: [m]\n",
        );
        let error = load(&daemon, PROJECT).unwrap_err().to_string();
        assert!(error.contains("opencode driver"), "{error}");
    }

    #[test]
    fn the_guard_is_on_unless_turned_off() {
        let guard = load(DAEMON, PROJECT).unwrap().daemon.guard;
        assert!(guard.enabled && guard.checks(GuardInput::Issue));
        assert!(guard.checks(GuardInput::Review) && !guard.checks(GuardInput::Checks));
        assert_eq!(guard.command, "amaru-guard");
        assert_eq!(guard.on_error, GuardOnError::Block);
        let off = load(&format!("{DAEMON}guard: {{enabled: false}}\n"), PROJECT).unwrap();
        assert!(!off.daemon.guard.checks(GuardInput::Issue));
        let custom = "guard:\n  config: guard.yaml\n  inputs: [checks]\n  on_error: allow\n";
        let guard = load(&format!("{DAEMON}{custom}"), PROJECT)
            .unwrap()
            .daemon
            .guard;
        assert!(guard.checks(GuardInput::Checks) && !guard.checks(GuardInput::Issue));
        assert_eq!(guard.on_error, GuardOnError::Allow);
        assert!(load(&format!("{DAEMON}guard: {{treshold: 9}}\n"), PROJECT).is_err());
    }

    #[test]
    fn only_the_built_in_guard_runs_in_process() {
        let guard = load(DAEMON, PROJECT).unwrap().daemon.guard;
        assert!(guard.builtin() && guard.in_process());
        let off = load(&format!("{DAEMON}guard: {{enabled: false}}\n"), PROJECT).unwrap();
        assert!(off.daemon.guard.builtin() && !off.daemon.guard.in_process());
        let custom = format!("{DAEMON}guard: {{command: /opt/my-guard}}\n");
        let guard = load(&custom, PROJECT).unwrap().daemon.guard;
        assert!(!guard.builtin() && !guard.in_process());
    }

    #[test]
    fn reads_the_review_reaction() {
        let eyes = format!("{PROJECT}review:\n  reaction: eyes\n");
        let settings = load(DAEMON, &eyes).unwrap();
        assert_eq!(
            settings.project("me/demo").unwrap().review.reaction,
            Reaction::Eyes
        );
        let off = format!("{PROJECT}review:\n  reaction: off\n");
        let settings = load(DAEMON, &off).unwrap();
        let review = &settings.project("me/demo").unwrap().review;
        assert_eq!(review.reaction.github_name(), None);
        assert!(load(DAEMON, &format!("{PROJECT}review:\n  reaction: '+1'\n")).is_err());
    }

    #[test]
    fn reads_who_reviews() {
        let by = |project: &str| load(DAEMON, project).map(|s| s.projects[0].review.by);
        assert_eq!(by(PROJECT).unwrap(), ReviewBy::Others);
        let me = format!("{PROJECT}review:\n  by: me\n");
        assert_eq!(by(&me).unwrap(), ReviewBy::Me);
        let others = format!("{PROJECT}review:\n  by: others\n");
        assert_eq!(by(&others).unwrap(), ReviewBy::Others);
        let error = by(&format!("{PROJECT}review:\n  by: team\n")).unwrap_err();
        assert!(
            format!("{error:#}").contains("unknown variant"),
            "{error:#}"
        );
    }

    #[test]
    fn rejects_unknown_keys() {
        let err = load(DAEMON, &format!("{PROJECT}chekcs: []\n")).unwrap_err();
        assert!(format!("{err:#}").contains("unknown field"));
    }

    #[test]
    fn rejects_more_than_four_slots() {
        assert!(load(&format!("{DAEMON}max_parallel: 5\n"), PROJECT).is_err());
        let four = load(&format!("{DAEMON}max_parallel: 4\n"), PROJECT).unwrap();
        assert_eq!(four.daemon.max_parallel, 4);
    }

    #[test]
    fn a_daemon_that_works_on_no_ticket_needs_hosts() {
        // 0 is the orchestrator: every ticket runs on a host. Without
        // hosts nothing would ever run it, so the file is refused.
        let err = load(&format!("{DAEMON}max_parallel: 0\n"), PROJECT).unwrap_err();
        assert!(
            format!("{err:#}").contains("nothing would run a ticket"),
            "{err:#}"
        );
        let with_hosts = load(
            &format!("{DAEMON}max_parallel: 0\nhosts:\n  enabled: true\n"),
            PROJECT,
        )
        .unwrap();
        assert_eq!(with_hosts.daemon.max_parallel, 0);
    }

    #[test]
    fn checks_take_a_worker_slot_unless_all_run_elsewhere() {
        let checking = |checks: &str, failed: bool| {
            let settings = load(DAEMON, &format!("{PROJECT}{checks}")).unwrap();
            let mut ticket = Ticket::default();
            ticket.state = State::Checking;
            if failed {
                let mut progress = crate::checks::Progress::new("abc");
                progress.failure = Some(crate::checks::Failure::default());
                ticket.checks = Some(Box::new(progress));
            }
            settings.projects[0].ticket_uses_worker(&ticket)
        };
        let local = "checks:\n  - {name: t, run: make}\n";
        let remote = "checks:\n  - {name: ci, run: wait, remote: true}\n";
        let mixed = "checks:\n  - {name: t, run: make}\n  - {name: ci, run: wait, remote: true}\n";
        assert!(checking(local, false));
        assert!(!checking(remote, false));
        assert!(checking(remote, true));
        assert!(checking(mixed, false));
        assert!(checking("", false));
    }

    #[test]
    fn other_states_take_a_worker_slot_as_they_say() {
        let settings = load(DAEMON, PROJECT).unwrap();
        let in_state = |state| {
            let mut ticket = Ticket::default();
            ticket.state = state;
            ticket
        };
        let project = &settings.projects[0];
        assert!(!project.ticket_uses_worker(&in_state(State::AwaitingReview)));
        assert!(project.ticket_uses_worker(&in_state(State::Publishing)));
    }

    #[test]
    fn rejects_unknown_agent_and_missing_intake() {
        assert!(
            load(
                DAEMON,
                "repo: me/demo\nagent: codex\nintake: {labels: [a]}\n"
            )
            .is_err()
        );
        assert!(load(DAEMON, "repo: me/demo\nagent: claude\n").is_err());
    }

    #[test]
    fn a_fallback_or_reviewer_profile_is_not_checked_against_the_daemon_file() {
        // These settings cannot read the database, so a profile is left for
        // the store to check, as `effort_agents` already are.
        let agent = "repo: me/demo\nagent: profile:eng\nintake: {labels: [a]}\n";
        let project = load(DAEMON, agent).unwrap().projects.remove(0);
        assert_eq!(project.agent, "profile:eng");

        let daemon = DAEMON.replace(
            "  claude:\n    driver: claude\n    command: claude\n",
            "  claude:\n    driver: claude\n    command: claude\n  other:\n    driver: claude\n    command: other\n",
        );
        let reviewer =
            format!("{PROJECT}review:\n  self: other_agent\n  reviewer_agent: profile:eng\n");
        let project = load(&daemon, &reviewer).unwrap().projects.remove(0);
        assert_eq!(
            project.review.reviewer_agent.as_deref(),
            Some("profile:eng")
        );
    }

    #[test]
    fn reads_projects_that_take_tickets_from_another_repository() {
        let tests = "repo: org/lib-tests\nagent: claude\ntickets_from: org/lib\nintake: {labels: [needs-test]}\n";
        let settings = load(DAEMON, tests).unwrap();
        let project = &settings.projects[0];
        assert_eq!(project.tickets_repo(), "org/lib");
        assert_eq!(project.issue_name(4), "org/lib#4");
        assert_eq!(
            settings.taking_tickets_from("Org/Lib").unwrap().repo,
            "org/lib-tests"
        );
        assert!(settings.taking_tickets_from("org/lib-tests").is_none());
        assert!(load(DAEMON, &tests.replace("org/lib\n", "lib\n")).is_err());
        assert_eq!(project.tickets_work, TicketsWork::Tests);
        assert_eq!(project.tests_for(), Some("org/lib"));
        let implement = load(DAEMON, &format!("{tests}tickets_work: implement\n")).unwrap();
        let project = &implement.projects[0];
        assert_eq!(project.tickets_work, TicketsWork::Implement);
        assert_eq!(project.tests_for(), None);
        assert_eq!(project.issue_name(4), "org/lib#4");
        // Only another repository's tickets have a choice of work.
        let own = "repo: me/demo\nagent: claude\nintake: {labels: [a]}\ntickets_work: implement\n";
        assert!(load(DAEMON, own).is_err());
        assert!(load(DAEMON, &format!("{tests}tickets_work: review\n")).is_err());
        assert!(load(DAEMON, &tests.replace("org/lib\n", "org/lib-tests\n")).is_err());
    }

    #[test]
    fn promote_needs_a_fork_and_github_issues() {
        let base = "repo: me/app\nagent: claude\nintake: {labels: [a]}\n";
        let fork = format!("{base}fork: bot/app\n");
        let promoted = load(DAEMON, &format!("{fork}promote: on_ready\n")).unwrap();
        assert_eq!(promoted.projects[0].promote, Some(PromoteMode::OnReady));
        assert_eq!(load(DAEMON, &fork).unwrap().projects[0].promote, None);
        assert!(load(DAEMON, &format!("{base}promote: on_ready\n")).is_err());
        assert!(load(DAEMON, &format!("{fork}promote: draft\n")).is_err());
        let from = format!("{fork}tickets_from: org/lib\npromote: on_ready\n");
        assert!(load(DAEMON, &from).is_err());
        let jira = format!(
            "{fork}promote: on_ready\njira:\n  url: https://issues.example.org/\n  project: APP\n"
        );
        assert!(load(DAEMON, &jira).is_err());
    }

    /// The fork whose issues a project takes cannot be a project as well,
    /// whichever of the two comes first.
    #[test]
    fn refuses_a_fork_that_gives_its_issues_and_is_a_project_too() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = "agents:\n  claude:\n    driver: claude\n    command: claude\nprojects: [a.yaml, b.yaml]\n";
        std::fs::write(dir.path().join("daemon.yaml"), daemon).unwrap();
        let upstream = "repo: me/app\nagent: claude\nfork: bot/app\nintake: {labels: [a], fork_issues: true}\n";
        let fork = "repo: bot/app\nagent: claude\nintake: {labels: [a]}\n";
        for (a, b) in [(upstream, fork), (fork, upstream)] {
            std::fs::write(dir.path().join("a.yaml"), a).unwrap();
            std::fs::write(dir.path().join("b.yaml"), b).unwrap();
            let err = Settings::load(&dir.path().join("daemon.yaml")).unwrap_err();
            assert!(format!("{err:#}").contains("fork_issues"), "{err:#}");
        }
        // Without fork_issues, the fork may be a project of its own.
        let plain = upstream.replace(", fork_issues: true", "");
        std::fs::write(dir.path().join("a.yaml"), plain).unwrap();
        std::fs::write(dir.path().join("b.yaml"), fork).unwrap();
        assert!(Settings::load(&dir.path().join("daemon.yaml")).is_ok());
    }

    #[test]
    fn fork_issues_need_a_fork_and_github_issues() {
        let base = "repo: me/app\nagent: claude\n";
        let on = "intake: {labels: [a], fork_issues: true}\n";
        let settings = load(DAEMON, &format!("{base}fork: Bot/App\n{on}")).unwrap();
        assert!(settings.projects[0].intake.fork_issues);
        assert_eq!(settings.fork_of("bot/app").unwrap().repo, "me/app");
        assert!(settings.fork_of("me/app").is_none());
        let off = load(
            DAEMON,
            &format!("{base}fork: bot/app\nintake: {{labels: [a]}}\n"),
        )
        .unwrap();
        assert!(off.fork_of("bot/app").is_none());
        assert!(load(DAEMON, &format!("{base}{on}")).is_err());
        let from = format!("{base}fork: bot/app\ntickets_from: org/lib\n{on}");
        assert!(load(DAEMON, &from).is_err());
        let jira = format!(
            "{base}fork: bot/app\n{on}jira:\n  url: https://issues.example.org/\n  project: APP\n"
        );
        assert!(load(DAEMON, &jira).is_err());
    }

    #[test]
    fn reads_jira_projects() {
        let jira = "repo: apache/camel\nagent: claude\njira:\n  url: https://issues.apache.org/jira/\n  project: CAMEL\n";
        let settings = load(DAEMON, jira).unwrap();
        let project = settings.project("apache/camel").unwrap();
        let config = project.jira.as_ref().unwrap();
        assert_eq!(config.token_env, "JIRA_TOKEN");
        assert!(config.comment);
        assert_eq!(project.issue_name(12_345), "CAMEL-12345");
        assert_eq!(
            config.browse_url(7),
            "https://issues.apache.org/jira/browse/CAMEL-7"
        );
        for text in [
            "CAMEL-12345",
            " camel-12345 ",
            "https://issues.apache.org/jira/browse/CAMEL-12345",
        ] {
            let (found, number) = settings.jira_issue(text).unwrap();
            assert_eq!((found.repo.as_str(), number), ("apache/camel", 12_345));
        }
        assert!(settings.jira_issue("KAFKA-1").is_none());
        assert!(settings.jira_issue("CAMEL-x").is_none());
        let bad = jira.replace("CAMEL", "CAMEL KAFKA");
        assert!(load(DAEMON, &bad).is_err());
    }

    #[test]
    fn deletes_merged_branches_unless_told_not_to() {
        let settings = load(DAEMON, PROJECT).unwrap();
        assert!(settings.projects[0].delete_merged_branches);
        let off = format!("{PROJECT}delete_merged_branches: false\n");
        assert!(!load(DAEMON, &off).unwrap().projects[0].delete_merged_branches);
        let typo = format!("{PROJECT}delete_merged_branch: false\n");
        assert!(load(DAEMON, &typo).is_err());
    }

    #[test]
    fn parses_spans_and_retention() {
        assert_eq!(parse_span("45m").unwrap(), Duration::from_secs(2_700));
        assert_eq!(parse_span("0").unwrap(), Duration::ZERO);
        assert!(parse_span("5 weeks").is_err());
        let forever: Retention = serde_yaml::from_str("forever").unwrap();
        assert_eq!(forever, Retention::Forever);
    }

    #[test]
    fn workspace_clean_has_defaults_and_needs_a_command() {
        let project = format!("{PROJECT}workspace:\n  clean:\n    run: cargo clean\n");
        let settings = load(DAEMON, &project).unwrap();
        let clean = settings.project("me/demo").unwrap().workspace.clean.clone();
        let clean = clean.unwrap();
        assert_eq!(clean.run, "cargo clean");
        assert_eq!(clean.timeout, Span::secs(600));
        assert_eq!(clean.after, Span::secs(3_600));
        let tuned = format!(
            "{PROJECT}workspace:\n  keep_blocked: 2d\n  clean:\n    run: mvn -q clean\n    timeout: 2m\n    after: 0s\n"
        );
        let settings = load(DAEMON, &tuned).unwrap();
        let workspace = &settings.project("me/demo").unwrap().workspace;
        let clean = workspace.clean.clone().unwrap();
        assert_eq!(
            (clean.timeout, clean.after),
            (Span::secs(120), Span::secs(0))
        );
        assert_eq!(
            workspace.keep_blocked,
            Retention::For(Duration::from_secs(172_800))
        );
        let empty = format!("{PROJECT}workspace:\n  clean:\n    run: '  '\n");
        let error = load(DAEMON, &empty).unwrap_err();
        assert!(
            format!("{error:#}").contains("workspace.clean.run"),
            "{error:#}"
        );
        let typo = format!("{PROJECT}workspace:\n  clean:\n    run: x\n    afer: 1h\n");
        assert!(load(DAEMON, &typo).is_err());
    }

    #[test]
    fn writes_durations_as_the_files_do() {
        assert_eq!(span_text(Duration::from_secs(45 * 60)), "45m");
        assert_eq!(span_text(Duration::from_secs(7 * 86_400)), "7d");
        assert_eq!(span_text(Duration::from_secs(7_200)), "2h");
        assert_eq!(span_text(Duration::from_secs(90)), "90s");
        assert_eq!(span_text(Duration::ZERO), "0s");
        let settings = load(DAEMON, PROJECT).unwrap();
        let project = serde_json::to_value(&settings.projects[0]).unwrap();
        assert_eq!(project["step_timeout"], "45m");
        assert_eq!(project["workspace"]["keep_blocked"], "7d");
        assert_eq!(project["review"]["self"], "off");
        assert_eq!(project["review"]["reaction"], "thumbs_up");
    }

    #[test]
    fn a_host_runs_as_many_tickets_as_its_slots() {
        let hosts = "hosts:\n  enabled: true\n  hosts:\n    m4:\n      slots: 3\n";
        let settings = load(&format!("{DAEMON}{hosts}"), PROJECT).unwrap();
        assert_eq!(settings.daemon.hosts.slots("m4"), 3);
        assert_eq!(settings.daemon.hosts.slots("other"), 1);
        for bad in [0, MAX_HOST_SLOTS + 1] {
            let hosts = format!("hosts:\n  enabled: true\n  hosts:\n    m4:\n      slots: {bad}\n");
            let err = load(&format!("{DAEMON}{hosts}"), PROJECT).unwrap_err();
            assert!(format!("{err:#}").contains("slots"), "{err:#}");
        }
    }
}

#[cfg(test)]
mod example_tests {
    use super::*;

    #[test]
    fn example_files_load() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/daemon.yaml");
        let settings = Settings::load(&path).unwrap();
        assert_eq!(settings.projects.len(), 1);
        assert_eq!(settings.projects[0].checks[0].run, "make check");
        assert!(settings.projects[0].delete_merged_branches);
        let minimal = Settings::load(&path.with_file_name("amaru.yaml")).unwrap();
        assert!(minimal.projects.is_empty() && minimal.daemon.agents.is_empty());
    }

    /// The hosts block of `examples/daemon.yaml` is commented out, so this
    /// checks the shape the comment shows actually parses and applies.
    #[test]
    fn the_documented_host_override_parses_and_applies() {
        let hosts: HostsSettings = serde_yaml::from_str(
            "enabled: true\n\
             hosts:\n  \
               macbook:\n    \
                 slots: 2\n    \
                 agents:\n      \
                   claude:\n        \
                     command: /opt/homebrew/bin/claude\n        \
                     env:\n          \
                       ANTHROPIC_BASE_URL: http://10.0.0.2:8080\n",
        )
        .unwrap();
        let mut settings = AgentSettings::bare(DriverKind::Claude, "/usr/bin/claude");
        settings.args = vec!["--print".to_owned()];
        settings.env.insert(
            "ANTHROPIC_BASE_URL".to_owned(),
            "http://localhost".to_owned(),
        );
        settings.env.insert("KEEP".to_owned(), "mine".to_owned());

        let on_mac = hosts.on_host("macbook", "claude", &settings);
        assert_eq!(on_mac.command, "/opt/homebrew/bin/claude");
        assert_eq!(on_mac.args, settings.args, "args it does not name are kept");
        assert_eq!(on_mac.env["ANTHROPIC_BASE_URL"], "http://10.0.0.2:8080");
        assert_eq!(on_mac.env["KEEP"], "mine", "env is merged, not replaced");

        // A host or a runtime the block does not name runs as configured.
        let elsewhere = hosts.on_host("linux-box", "claude", &settings);
        assert_eq!(elsewhere.command, settings.command);
        let other = hosts.on_host("macbook", "codex", &settings);
        assert_eq!(other.command, settings.command);
        assert_eq!(hosts.slots("macbook"), 2);
        // A host the block does not name runs one ticket at a time.
        assert_eq!(hosts.slots("linux-box"), 1);
    }
}
