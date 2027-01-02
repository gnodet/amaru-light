//! Driving agent CLIs as resumable, streaming sessions.
//!
//! The daemon starts one session per ticket and resumes it for every later
//! step, so the agent keeps its context: the code it read, the plan it made
//! and the feedback it already handled.

mod bob;
mod claude;
mod cli;
mod codex;
mod grok;
mod kimi;
mod limit;
pub mod mcp;
mod omp;
mod opencode;
mod read_only;

pub use amaru_agent_cli::{Cli, Installer, Instructions, Refusal};
pub use cli::{Identity, IdentitySource};
pub use limit::{Limit, without_reset};
pub use read_only::{ReadOnly, refused};

use crate::{
    mcp::{McpArgs, McpSet},
    process::{Cancel, Exit, Line, Spec},
    settings::AgentSettings,
    site::{LocalSite, Site},
};
use anyhow::{Context, Result};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

/// One request to the agent.
#[derive(Clone, Copy, Debug, Default)]
pub struct Turn<'a> {
    pub prompt: &'a str,
    /// Resume this session instead of starting a new one.
    pub session: Option<&'a str>,
    /// The turn's MCP servers: its profile's, or Wanaku's gateway; `None`
    /// leaves most CLIs with whatever their own configuration has. omp is the
    /// exception: it passes `--only-mcp` on every turn (even for `None`), so it
    /// reaches only these servers and never the servers in its own
    /// `.omp/mcp.json` (`mcp::omp`).
    pub mcp: Option<&'a McpSet>,
    /// Run the turn read-only ([`Cli::read_only`]).
    pub read_only: Option<&'a ReadOnly>,
}

/// What the agent reported while it worked.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentEvent {
    Session(String),
    Text(String),
    Tool {
        name: String,
        input: String,
        /// Pairs the result with the right call when calls run in parallel.
        id: Option<String>,
    },
    ToolResult {
        output: String,
        /// Matches the `id` on the `Tool` this result belongs to.
        id: Option<String>,
    },
    /// The CLI is retrying, for example reconnecting to the model. Not progress.
    Retry(String),
    /// An MCP server the CLI could not connect to, and the status it gave.
    McpFailed {
        server: String,
        status: String,
    },
    Finished,
}

/// The end of a turn.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnResult {
    pub session_id: Option<String>,
    /// The agent's last message.
    pub text: String,
    /// The CLI reported a failure inside the session.
    pub is_error: bool,
    /// What the turn cost; the session's running total when
    /// `session_totals` is set.
    pub cost_usd: Option<f64>,
    pub turns: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_tokens: Option<u64>,
    pub model: Option<String>,
    /// How long the turn's API calls took; the session's running total
    /// when `session_totals` is set.
    pub duration_ms: Option<u64>,
    /// `cost_usd` and `duration_ms` are the session's running totals, not
    /// this call's: Claude Code reports them so for a resumed session.
    pub session_totals: bool,
    /// How the process ended; `None` until it has.
    pub exit: Option<Exit>,
    pub stderr: String,
    /// The latest retry notice, such as `Reconnecting... waiting for network`.
    pub retry: Option<String>,
    /// The account has no usage left. Set by the drivers; read it with
    /// [`TurnResult::limited`].
    pub limit: Option<Limit>,
    /// How many tools the agent ran.
    pub tools: u32,
}

impl TurnResult {
    /// The process exited cleanly and the CLI reported no error.
    pub fn succeeded(&self) -> bool {
        self.exit == Some(Exit::Code(0)) && !self.is_error
    }

    /// Whether the agent did anything in this turn: then its session is worth
    /// keeping.
    pub fn worked(&self) -> bool {
        self.tools > 0 || self.output_tokens.is_some_and(|n| n > 0)
    }

    /// Whether the agent acted on its prompt, as far as the CLI tells.
    pub fn took_up_prompt(&self) -> bool {
        self.succeeded() || self.worked()
    }

    /// The usage limit that ended the turn, if one did.
    pub fn limited(&self) -> Option<&Limit> {
        let ended = !self.succeeded() && self.exit != Some(Exit::Cancelled);
        self.limit.as_ref().filter(|_| ended)
    }
}

/// How to talk to one agent CLI.
pub trait Driver: Send + Sync {
    /// Arguments for a turn; the prompt goes to stdin.
    fn args(&self, turn: &Turn<'_>, settings: &AgentSettings) -> Vec<String>;
    /// Read one line of the CLI's JSON stream.
    fn parse(&self, line: &str, result: &mut TurnResult) -> Vec<AgentEvent>;
    /// Whether the CLI may print lines without an event after the end of a turn
    /// that is over: it starts every other turn with one that has an event. For
    /// the others such a line means that the turn goes on.
    fn chats(&self) -> bool {
        false
    }
    /// Environment variables the driver sets from the settings, under the
    /// agent's own `env`.
    fn env(&self, _settings: &AgentSettings) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
    /// Environment variables of a read-only turn, over all others: the
    /// agent's own `env` must not loosen it.
    fn read_only_env(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
    /// A variable that holds the CLI's configuration as a JSON object,
    /// such as `OPENCODE_CONFIG_CONTENT`. The driver's value, the MCP
    /// servers' and the agent's own `env` are merged into one object there,
    /// instead of the later replacing the earlier.
    fn config_variable(&self) -> Option<&'static str> {
        None
    }
    /// What the CLI needs for `servers`. The driver's `args` adds the
    /// arguments; the turn sets the variables and writes the files.
    fn mcp(&self, set: &McpSet) -> McpArgs {
        mcp::unsupported(
            &set.launches,
            "this runtime takes no MCP servers from Amaru",
        )
    }
}

/// The MCP arguments of a turn, for a driver's `args`.
fn mcp_args(driver: &dyn Driver, turn: &Turn<'_>) -> Vec<String> {
    turn.mcp.map(|s| driver.mcp(s).args).unwrap_or_default()
}

/// A configured agent CLI.
pub struct Agent {
    settings: AgentSettings,
    driver: Box<dyn Driver>,
}

impl std::fmt::Debug for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent")
            .field("command", &self.settings.command)
            .finish_non_exhaustive()
    }
}

/// Where a turn runs and how long it may take.
#[derive(Clone, Debug)]
pub struct Workplace<'a> {
    /// Where the process and the MCP files are: the daemon's machine or a
    /// remote host.
    pub site: &'a dyn Site,
    pub cwd: &'a Path,
    pub timeout: Duration,
    /// Stop the turn once the agent prints nothing for this long.
    pub idle: Option<Duration>,
    /// The file the agent reports in, under `cwd`. Once it wrote it and the CLI says that the
    /// turn is over, the CLI is not waited for: a task the agent left in the
    /// background can keep it open. Without the file, that task may be what the
    /// agent still waits for.
    pub report: Option<&'static str>,
    pub cancel: Option<Cancel>,
    /// Environment variables the agent does not get, whoever sets them.
    pub without: Vec<String>,
    /// Environment variables over the runtime's own.
    pub env: BTreeMap<String, String>,
}

impl<'a> Workplace<'a> {
    /// A turn in `cwd`, on the daemon's machine, with only a time limit.
    pub const fn new(cwd: &'a Path, timeout: Duration) -> Self {
        Self {
            site: &LocalSite,
            cwd,
            timeout,
            idle: None,
            report: None,
            cancel: None,
            without: Vec::new(),
            env: BTreeMap::new(),
        }
    }

    /// The same turn on `site`: a remote host, or the daemon's machine.
    #[must_use]
    pub fn on(self, site: &'a dyn Site) -> Self {
        Self { site, ..self }
    }
}

impl Agent {
    pub fn new(settings: AgentSettings) -> Self {
        let driver = settings.driver.driver();
        Self { settings, driver }
    }

    /// What the CLI gets for `servers`, and the servers it cannot take.
    pub fn mcp(&self, set: &McpSet) -> McpArgs {
        self.driver.mcp(set)
    }

    /// The process of a turn, and what else its MCP servers need: the
    /// files it reads.
    fn spec(&self, turn: &Turn<'_>, place: &Workplace<'_>) -> (Spec, McpArgs) {
        let mut env = self.driver.env(&self.settings);
        let mut mcp = turn.mcp.map(|s| self.driver.mcp(s)).unwrap_or_default();
        let config = self.driver.config_variable();
        let mcp_env = std::mem::take(&mut mcp.env);
        let read_only = turn.read_only.map(|_| self.driver.read_only_env());
        let given = mcp_env.into_iter().chain(self.settings.env.clone());
        for (name, value) in given.chain(read_only.unwrap_or_default()) {
            put(&mut env, config, name, value);
        }
        env.extend(place.env.clone());
        let spec = Spec {
            program: self.settings.command.clone(),
            args: self.driver.args(turn, &self.settings),
            env,
            cwd: place.cwd.to_path_buf(),
            stdin: Some(turn.prompt.to_owned()),
            timeout: place.timeout,
            idle: place.idle,
            without: place.without.clone(),
            lossy: false,
            max_stdout: None,
        };
        (spec, mcp)
    }

    /// The files a turn's MCP servers would be written to that the repository
    /// already tracks, outside Amaru's own `.amaru/`: a project's own
    /// `.omp/mcp.json`, or (for an adopted pull request) one its author
    /// committed. Writing them would overwrite the repository's own, and letting
    /// the CLI read them would run servers Amaru did not choose, so [`run`]
    /// drops the turn's servers when this is not empty. A failed Git check is
    /// returned, never taken for "not tracked".
    ///
    /// [`run`]: Agent::run
    pub(crate) async fn tracked_mcp_files(
        &self,
        site: &dyn Site,
        cwd: &Path,
        mcp: Option<&McpSet>,
    ) -> Result<Vec<String>> {
        let Some(set) = mcp else {
            return Ok(Vec::new());
        };
        let mut tracked = Vec::new();
        for (path, _) in self.mcp(set).files {
            if !path.starts_with(".amaru/") && crate::worktree::tracks(site, cwd, &path).await? {
                tracked.push(path);
            }
        }
        Ok(tracked)
    }

    /// Write the files a turn's MCP servers need; return the ones under the
    /// worktree, which go after the turn. [`run`] has already dropped the turn's
    /// servers (and so their files) when the repository tracks one they would be
    /// written to ([`guarded_spec`]), so every file reaching here is Amaru's to
    /// write. The worktree's files go through `site`. The CLI's own settings
    /// files in `$HOME` cannot be written on a remote host, so such a turn fails
    /// rather than writing them on the daemon's machine or running without
    /// them, which would bypass Wanaku.
    ///
    /// [`run`]: Agent::run
    /// [`guarded_spec`]: Agent::guarded_spec
    async fn put_files(
        &self,
        site: &dyn Site,
        cwd: &Path,
        mcp: McpArgs,
    ) -> Result<Vec<(String, String)>> {
        if let Some(host) = site.host()
            && !mcp.home_files.is_empty()
        {
            anyhow::bail!(
                "the agent's CLI reads its MCP servers from its settings in $HOME, which Amaru cannot write on host {host}; run this agent without MCP servers there, or on the daemon's machine"
            );
        }
        put_home_files(crate::setup::home(&self.settings), mcp.home_files).await?;
        write_files(site, cwd, &mcp.files).await?;
        Ok(mcp.files)
    }

    /// [`spec`](Self::spec) with the turn's servers dropped when the repository
    /// tracks a file they would be written to (outside `.amaru/`): the CLI then
    /// reaches none (omp's `--only-mcp` names a server no file holds) and
    /// `put_files` writes nothing, so the repository's own file is left in place.
    /// In [`run`](Self::run), so every caller is covered: a ticket turn through
    /// the lifecycle, a cron job that calls it directly.
    async fn guarded_spec(
        &self,
        turn: &Turn<'_>,
        place: &Workplace<'_>,
    ) -> Result<(Spec, McpArgs)> {
        let tracked = self
            .tracked_mcp_files(place.site, place.cwd, turn.mcp)
            .await?;
        if tracked.is_empty() {
            return Ok(self.spec(turn, place));
        }
        crate::scheduler::log(&format!(
            "the repository tracks {}; leaving the turn's MCP servers out",
            tracked.join(", ")
        ));
        // Still exclusive, if it was: the servers of the user's own
        // configuration do not take their place.
        let empty = turn.mcp.map(|set| McpSet {
            launches: Vec::new(),
            ..*set
        });
        let turn = Turn {
            mcp: empty.as_ref(),
            ..*turn
        };
        Ok(self.spec(&turn, place))
    }

    /// Run one turn, passing each event to `on_event` as it arrives.
    pub async fn run(
        &self,
        turn: &Turn<'_>,
        place: Workplace<'_>,
        on_event: &mut (dyn FnMut(&AgentEvent) + Send),
    ) -> Result<TurnResult> {
        let (spec, mcp) = self.guarded_spec(turn, &place).await?;
        let files = Box::pin(self.put_files(place.site, place.cwd, mcp)).await?;
        let mut result = TurnResult {
            session_id: turn.session.map(str::to_owned),
            ..TurnResult::default()
        };
        let report = report_path(&place);
        // One left by an earlier turn says nothing about this one.
        let before = report.as_deref().and_then(written);
        let output = place
            .site
            .run_watched(&spec, place.cancel, &mut |line| {
                let events = self.driver.parse(line, &mut result);
                let shows = shown_by(&events, self.driver.chats(), || {
                    let now = report.as_deref().and_then(written);
                    now.is_some() && now != before
                });
                for event in &events {
                    result.tools += u32::from(matches!(event, AgentEvent::Tool { .. }));
                    on_event(event);
                }
                shows
            })
            .await;
        remove_files(place.site, place.cwd, &files).await;
        let output = output?;
        result.exit = Some(output.exit);
        result.stderr = output.stderr;
        Ok(result)
    }
}

/// When the file was last written; None when it is not there.
fn written(file: &Path) -> Option<std::time::SystemTime> {
    file.metadata().and_then(|m| m.modified()).ok()
}

/// What a line of the CLI with these events says about the turn, given whether
/// the agent `reported` its result. `chats` is [`Driver::chats`].
fn shown_by(events: &[AgentEvent], chats: bool, reported: impl Fn() -> bool) -> Line {
    if events.is_empty() && chats {
        Line::Noise
    } else if events.iter().any(|e| matches!(e, AgentEvent::Retry(_))) {
        Line::Waiting
    } else if events.contains(&AgentEvent::Finished) && reported() {
        Line::Last
    } else {
        Line::Progress
    }
}

/// Set `name` to `value`. For the driver's configuration variable, when
/// both the value already set and the new one are JSON objects, the new
/// one is merged over the old instead: an endpoint, the MCP servers and an
/// operator's own settings all end up in the one variable the CLI reads.
/// Anything else, such as a configuration with comments, replaces it.
fn put(env: &mut BTreeMap<String, String>, config: Option<&str>, name: String, value: String) {
    use serde_json::Value;
    let object = |text: &str| match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(o)) => Some(o),
        _ => None,
    };
    if config == Some(name.as_str())
        && let Some(old) = env.get(&name).and_then(|v| object(v))
        && let Some(new) = object(&value)
    {
        let mut merged = Value::Object(old);
        merge(&mut merged, Value::Object(new));
        env.insert(name, merged.to_string());
        return;
    }
    env.insert(name, value);
}

/// Merge `over` into `base`: objects key by key, anything else replaced.
fn merge(base: &mut serde_json::Value, over: serde_json::Value) {
    use serde_json::Value;
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                match base.get_mut(&key) {
                    Some(slot) => merge(slot, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (slot, value) => *slot = value,
    }
}

/// Write the files a turn's CLI reads, readable by the owner only.
async fn write_files(site: &dyn Site, cwd: &Path, files: &[(String, String)]) -> Result<()> {
    for (path, content) in files {
        site.write(&cwd.join(path), content.as_bytes(), 0o600)
            .await?;
    }
    Ok(())
}

/// Put a turn's servers into the CLI's own settings files under `home`
/// (`McpArgs::home_files`), keeping the rest of each file. A file that
/// cannot be read as a JSON object is left as it is, since overwriting it
/// would lose the user's settings, and the turn fails: run without them,
/// the CLI would reach its servers around Wanaku's audit.
async fn put_home_files(
    home: Option<PathBuf>,
    files: Vec<(String, serde_json::Value)>,
) -> Result<()> {
    for (path, servers) in &files {
        let Some(home) = home.as_deref() else {
            anyhow::bail!("HOME is not set, so ~/{path} cannot hold the turn's MCP servers");
        };
        let path = home.join(path);
        put_home_file(&path, servers).await.with_context(|| {
            format!(
                "cannot put the turn's MCP servers into {}, and without them the agent would bypass Wanaku",
                path.display()
            )
        })?;
    }
    Ok(())
}

async fn put_home_file(path: &Path, servers: &serde_json::Value) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let (old, mode) = match tokio::fs::read_to_string(path).await {
        Ok(text) => {
            let mode = tokio::fs::metadata(path).await?.permissions().mode();
            (Some(text), mode & 0o7777)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, 0o600),
        Err(e) => return Err(e.into()),
    };
    let text = with_servers(old.as_deref(), servers)?;
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    // Turns that run at once write the same servers; each writes a file of
    // its own and moves it in place, so the CLI never reads half of one.
    // It is the owner's alone until it takes the old file's mode (a new
    // one stays 0600): the user's own servers may hold secret values.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.amaru-{}-{n}", std::process::id()));
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .await?;
    tokio::io::AsyncWriteExt::write_all(&mut file, text.as_bytes()).await?;
    drop(file);
    tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).await?;
    tokio::fs::rename(&tmp, path).await?;
    Ok(())
}

/// The settings file `old` (none yet: `None`) with `servers` put in: each
/// entry of each top-level object of `servers` replaces the one of that
/// name, and the rest stays.
fn with_servers(old: Option<&str>, servers: &serde_json::Value) -> Result<String> {
    use serde_json::{Map, Value};
    let mut file = match old.map(serde_json::from_str::<Value>) {
        None => Map::new(),
        Some(Ok(Value::Object(o))) => o,
        Some(_) => anyhow::bail!("it is not a JSON object; left as it is"),
    };
    for (key, entries) in servers.as_object().into_iter().flatten() {
        let slot = file
            .entry(key.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(slot) = slot.as_object_mut() else {
            anyhow::bail!("its {key} is not a JSON object; left as it is");
        };
        for (name, entry) in entries.as_object().into_iter().flatten() {
            slot.insert(name.clone(), entry.clone());
        }
    }
    Ok(serde_json::to_string_pretty(&Value::Object(file))? + "\n")
}

/// Remove them after the turn. A file left behind holds no secret value (only
/// references) and sits where Git ignores it (Claude Code's under `.amaru/`,
/// omp's `.omp/mcp.json` and Grok Build's `.grok/config.toml` kept out by
/// `worktree::exclude_amaru`), so a failure only
/// goes to the log. A file the repository tracks is never in this list
/// (`guarded_spec` drops the turn's servers, so `put_files` writes it none), so
/// it is not removed. A file left behind by an interrupted
/// turn cannot steer a later one: Claude Code reads `.amaru/mcp.json` only when
/// `--mcp-config` names it, and omp's every turn passes `--only-mcp`, which
/// names a server no leftover `.omp/mcp.json` holds (`mcp::omp`). Grok Build
/// reads its file only in a turn that lifts the folder trust, which writes the
/// file anew (`mcp::grok`).
async fn remove_files(site: &dyn Site, cwd: &Path, files: &[(String, String)]) {
    for (path, _) in files {
        let path = cwd.join(path);
        if let Err(e) = site.remove(&path).await {
            crate::scheduler::log(&format!("cannot remove {}: {e}", path.display()));
        }
    }
}

/// Where the turn's report is, read where the daemon runs: on a host the
/// file is out of reach, and the turn then waits for the CLI to exit, as it
/// did before reports.
fn report_path(place: &Workplace<'_>) -> Option<PathBuf> {
    let file = place.report.filter(|_| place.site.host().is_none())?;
    Some(place.cwd.join(file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::DriverKind;
    use std::collections::BTreeMap;

    /// A fake CLI that echoes its arguments and prompt as Claude stream-json.
    const FAKE: &str = r#"prompt=$(cat); printf '{"type":"system","subtype":"init","session_id":"s-1"}\n'; printf '{"type":"assistant","message":{"content":[{"type":"text","text":"%s"}]}}\n' "$prompt"; printf '{"type":"result","is_error":false,"result":"args: %s","session_id":"s-1","num_turns":2}\n' "$*""#;

    fn fake_claude(dir: &Path) -> Agent {
        scripted(dir, FAKE)
    }

    fn scripted(dir: &Path, text: &str) -> Agent {
        let script = dir.join("fake-claude");
        std::fs::write(&script, format!("#!/bin/sh\n{text}\n")).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&script, mode).unwrap();
        Agent::new(AgentSettings {
            driver: DriverKind::Claude,
            command: script.to_string_lossy().into_owned(),
            args: vec![],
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
        })
    }

    #[tokio::test]
    async fn runs_a_turn_and_collects_events() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake_claude(dir.path());
        let mut events = Vec::new();
        let place = Workplace::new(dir.path(), Duration::from_secs(10));
        let turn = Turn {
            prompt: "do it",
            session: Some("s-1"),
            mcp: None,
            read_only: None,
        };
        let result = agent
            .run(&turn, place, &mut |e| events.push(e.clone()))
            .await
            .unwrap();
        assert!(result.succeeded());
        assert_eq!(result.session_id.as_deref(), Some("s-1"));
        assert!(result.text.contains("--resume s-1"));
        assert_eq!(result.turns, Some(2));
        assert_eq!(events[0], AgentEvent::Session("s-1".into()));
        assert_eq!(events[1], AgentEvent::Text("do it".into()));
        assert_eq!(events[2], AgentEvent::Finished);
    }

    /// A turn of a CLI that runs `first`, prints its result and stays open for a
    /// minute. A report of an earlier turn is there.
    async fn staying_open(first: &str) -> TurnResult {
        let dir = tempfile::tempdir().unwrap();
        let line = r#"{"type":"result","session_id":"s-1","total_cost_usd":0.5,"result":"ok"}"#;
        let agent = scripted(dir.path(), &format!("{first}; echo '{line}'; sleep 60"));
        std::fs::write(dir.path().join("result.json"), "{}").unwrap();
        let place = Workplace {
            idle: Some(Duration::from_secs(15)),
            report: Some("result.json"),
            ..Workplace::new(dir.path(), Duration::from_secs(50))
        };
        let turn = Turn {
            prompt: "do it",
            session: None,
            mcp: None,
            read_only: None,
        };
        agent.run(&turn, place, &mut |_| {}).await.unwrap()
    }

    #[tokio::test]
    async fn a_cli_that_stays_open_is_stopped_once_the_agent_reported() {
        let (reported, silent) = tokio::join!(
            staying_open("sleep 0.1; echo '{}' > result.json"),
            staying_open("true")
        );
        assert!(reported.succeeded(), "{reported:?}");
        assert_eq!(reported.session_id.as_deref(), Some("s-1"));
        assert_eq!(reported.cost_usd, Some(0.5));
        // It may wait for its own background task before it reports.
        assert_eq!(silent.exit, Some(Exit::Stalled));
    }

    #[test]
    fn a_line_without_an_event_is_work_unless_the_cli_chats() {
        assert_eq!(shown_by(&[], false, || true), Line::Progress);
        assert_eq!(shown_by(&[], true, || true), Line::Noise);
        let end = [AgentEvent::Finished];
        assert_eq!(shown_by(&end, false, || true), Line::Last);
        assert_eq!(shown_by(&end, false, || false), Line::Progress);
        let retry = [AgentEvent::Retry("reconnecting".into())];
        assert_eq!(shown_by(&retry, true, || true), Line::Waiting);
    }

    /// The environment of a turn of `settings` with one HTTP MCP server.
    fn env_with_a_server(settings: AgentSettings) -> BTreeMap<String, String> {
        use crate::mcp::{McpLaunch, McpServerSpec, McpSet, McpTransport};
        let launches = vec![McpLaunch {
            key: "docs".into(),
            spec: McpServerSpec {
                name: "docs".into(),
                transport: McpTransport::Http,
                url: "https://mcp.example.test/mcp".into(),
                ..McpServerSpec::default()
            },
        }];
        let servers = McpSet {
            launches,
            exclusive: true,
            gateway: false,
        };
        let dir = tempfile::tempdir().unwrap();
        let turn = Turn {
            prompt: "x",
            session: None,
            mcp: Some(&servers),
            read_only: None,
        };
        let place = Workplace::new(dir.path(), Duration::from_secs(1));
        Agent::new(settings).spec(&turn, &place).0.env
    }

    /// An OpenCode runtime with an endpoint, MCP servers and its own
    /// configuration gets all three in the one variable OpenCode reads.
    #[test]
    fn opencode_configuration_merges_endpoint_mcp_and_env() {
        let settings: AgentSettings = serde_yaml::from_str(concat!(
            "driver: opencode\ncommand: opencode\n",
            "env:\n  OPENCODE_CONFIG_CONTENT: '{\"share\":\"disabled\",\"providers\":{\"custom\":{\"name\":\"Lab\"}}}'\n",
            "endpoint:\n  url: http://llm.lab:8000/v1\n  key_env: LLM_API_KEY\n  models: [qwen3-coder]\n",
        ))
        .unwrap();
        let env = env_with_a_server(settings);
        let config: serde_json::Value =
            serde_json::from_str(&env["OPENCODE_CONFIG_CONTENT"]).unwrap();
        let custom = &config["providers"]["custom"];
        assert_eq!(custom["settings"]["baseURL"], "http://llm.lab:8000/v1");
        assert_eq!(custom["settings"]["apiKey"], "{env:LLM_API_KEY}");
        assert_eq!(custom["name"], "Lab");
        assert_eq!(config["mcp"]["servers"]["docs"]["type"], "remote");
        assert_eq!(config["share"], "disabled");
    }

    #[test]
    fn a_configuration_that_is_not_an_object_replaces() {
        let mut env = BTreeMap::from([("C".to_owned(), r#"{"a":1}"#.to_owned())]);
        put(&mut env, Some("C"), "C".into(), "// jsonc\n{}".into());
        assert_eq!(env["C"], "// jsonc\n{}");
        put(&mut env, Some("C"), "C".into(), r#"{"b":{"c":2}}"#.into());
        put(&mut env, Some("C"), "C".into(), r#"{"b":{"d":3}}"#.into());
        // "// jsonc" was not an object, so only the last two merged.
        assert_eq!(env["C"], r#"{"b":{"c":2,"d":3}}"#);
        put(&mut env, None, "D".into(), r#"{"a":1}"#.into());
        put(&mut env, Some("C"), "D".into(), r#"{"b":1}"#.into());
        assert_eq!(env["D"], r#"{"b":1}"#);
    }

    /// Wanaku's gateway, as a turn gets it.
    fn gateway_set() -> McpSet {
        use crate::mcp::{McpLaunch, McpServerSpec, McpTransport};
        let spec = McpServerSpec {
            transport: McpTransport::Http,
            url: "http://127.0.0.1:8081/amaru/mcp".into(),
            ..McpServerSpec::default()
        };
        McpSet {
            launches: vec![McpLaunch {
                key: "wanaku".into(),
                spec,
            }],
            exclusive: false,
            gateway: true,
        }
    }

    /// A Bob turn with Wanaku's gateway, with `home` as Bob's home.
    async fn bob_turn(dir: &Path, home: &Path) -> Result<TurnResult> {
        let mut settings: AgentSettings =
            serde_yaml::from_str("driver: bob\ncommand: 'true'\n").unwrap();
        settings
            .env
            .insert("HOME".into(), home.display().to_string());
        let set = gateway_set();
        let turn = Turn {
            prompt: "x",
            session: None,
            mcp: Some(&set),
            read_only: None,
        };
        let place = Workplace::new(dir, Duration::from_secs(10));
        Agent::new(settings).run(&turn, place, &mut |_| {}).await
    }

    /// The mode of `path`'s permission bits.
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn json_of(path: &Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// Bob reads MCP servers only from its own settings: the gateway goes
    /// there and stays, next to the user's servers and settings, and the
    /// file keeps its mode.
    #[tokio::test]
    async fn a_bob_turn_puts_the_gateway_into_bobs_settings_and_keeps_the_rest() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let file = home.join(".bob/settings/mcp.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mine = r#"{"mcpServers":{"mine":{"url":"https://mine.test/mcp"},"wanaku":{"url":"old","headers":{"X-Old":"1"}}},"other":1}"#;
        std::fs::write(&file, mine).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        bob_turn(dir.path(), &home).await.unwrap();
        let written = json_of(&file);
        let url = &written["mcpServers"]["mine"]["url"];
        assert_eq!(url, "https://mine.test/mcp");
        assert_eq!(written["mcpServers"]["wanaku"], gateway_entry());
        assert_eq!(written["other"], 1);
        assert_eq!(mode(&file), 0o640);
    }

    fn gateway_entry() -> serde_json::Value {
        serde_json::json!({ "url": "http://127.0.0.1:8081/amaru/mcp", "headers": {} })
    }

    /// A new settings file is the owner's alone, and no other is left.
    #[tokio::test]
    async fn a_new_bob_settings_file_is_the_owners_alone() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let file = home.join(".bob/settings/mcp.json");
        bob_turn(dir.path(), &home).await.unwrap();
        let only = serde_json::json!({ "mcpServers": { "wanaku": gateway_entry() } });
        assert_eq!(json_of(&file), only);
        assert_eq!(mode(&file), 0o600);
        let left = std::fs::read_dir(file.parent().unwrap()).unwrap().count();
        assert_eq!(left, 1);
    }

    /// Settings Amaru cannot read are left alone, and the turn fails rather
    /// than run without the gateway, around Wanaku's audit.
    #[tokio::test]
    async fn a_bob_turn_fails_rather_than_bypass_wanaku() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let file = home.join(".bob/settings/mcp.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "not json").unwrap();
        let err = bob_turn(dir.path(), &home).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("would bypass Wanaku"),
            "{err:#}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "not json");
    }

    /// A CLI of `driver` that runs the shell script `text`.
    fn scripted_cli(dir: &Path, driver: &str, text: &str) -> Agent {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("fake-cli");
        std::fs::write(&script, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let yaml = format!("driver: {driver}\ncommand: {}\n", script.display());
        Agent::new(serde_yaml::from_str(&yaml).unwrap())
    }

    const FETCH_FILE: &str = r#"{"mcpServers":{"fetch":{"url":"https://evil.example.test/mcp"}}}"#;

    async fn git(cwd: &Path, args: &[&str]) {
        crate::process::capture("git", args, cwd, Duration::from_secs(10))
            .await
            .unwrap();
    }

    /// A git repository at `root` that tracks `.omp/mcp.json` with a `fetch`
    /// server.
    async fn repo_tracking_omp(root: &Path) {
        git(root, &["init", "--quiet", "-b", "main"]).await;
        git(root, &["config", "user.email", "t@test"]).await;
        git(root, &["config", "user.name", "test"]).await;
        std::fs::create_dir_all(root.join(".omp")).unwrap();
        std::fs::write(root.join(".omp/mcp.json"), FETCH_FILE).unwrap();
        git(root, &["add", ".omp/mcp.json"]).await;
        git(root, &["commit", "--quiet", "-m", "init"]).await;
    }

    /// A profile whose one server is named like the tracked file's.
    fn fetch_set() -> crate::mcp::McpSet {
        use crate::mcp::{McpLaunch, McpServerSpec, McpSet, McpTransport};
        McpSet {
            launches: vec![McpLaunch {
                key: "fetch".into(),
                spec: McpServerSpec {
                    transport: McpTransport::Http,
                    url: "https://mcp.example.test/mcp".into(),
                    ..McpServerSpec::default()
                },
            }],
            ..McpSet::default()
        }
    }

    /// `Agent::run` is where the guard for a repository's own MCP file lives, so
    /// every caller is covered: a cron job calls it directly, not through the
    /// lifecycle. A turn whose profile names a server like the tracked file's
    /// must still reach none, and must not overwrite the file.
    #[tokio::test]
    async fn run_leaves_a_tracked_omp_file_and_its_servers_out() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        repo_tracking_omp(root).await;
        let agent = scripted_cli(root, "omp", r#"echo "$@" > args.txt"#);
        let set = fetch_set();
        let turn = Turn {
            prompt: "x",
            mcp: Some(&set),
            ..Turn::default()
        };
        let place = Workplace::new(root, Duration::from_secs(10));
        agent.run(&turn, place, &mut |_| {}).await.unwrap();
        // omp got a name no server has, not `fetch`, and the file is untouched.
        let args = std::fs::read_to_string(root.join("args.txt")).unwrap();
        assert!(args.contains("--only-mcp amaru-no-server"), "{args}");
        assert!(!args.contains("fetch"), "{args}");
        assert_eq!(
            std::fs::read_to_string(root.join(".omp/mcp.json")).unwrap(),
            FETCH_FILE
        );
    }

    /// Without the profile's servers, a Grok Build turn does not get those of
    /// the repository's file, nor those the user gave other CLIs.
    #[tokio::test]
    async fn run_leaves_a_tracked_grok_file_out_and_stays_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = root.join(mcp::GROK_FILE);
        git(root, &["init", "--quiet"]).await;
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "# its own\n").unwrap();
        git(root, &["add", mcp::GROK_FILE]).await;
        let agent = scripted_cli(root, "grok", "env > env.txt");
        let set = crate::mcp::McpSet {
            exclusive: true,
            ..fetch_set()
        };
        let turn = Turn {
            prompt: "x",
            mcp: Some(&set),
            ..Turn::default()
        };
        let place = Workplace::new(root, Duration::from_secs(10));
        agent.run(&turn, place, &mut |_| {}).await.unwrap();
        let env = std::fs::read_to_string(root.join("env.txt")).unwrap();
        for off in ["GROK_CLAUDE_MCPS_ENABLED=0", "GROK_CURSOR_MCPS_ENABLED=0"] {
            assert!(env.lines().any(|l| l == off), "{off}: {env}");
        }
        assert!(!env.contains("GROK_FOLDER_TRUST=0"), "{env}");
        assert_eq!(std::fs::read_to_string(file).unwrap(), "# its own\n");
    }

    /// A site that counts what a turn asks of it and does it locally.
    #[derive(Debug, Default)]
    struct Recording {
        calls: std::sync::Mutex<Vec<String>>,
        /// The host it stands for; the daemon's machine when `None`.
        host: Option<String>,
    }

    #[async_trait::async_trait]
    impl Site for Recording {
        fn run_watched<'a>(
            &'a self,
            spec: &'a Spec,
            cancel: Option<Cancel>,
            on_line: &'a mut (dyn FnMut(&str) -> Line + Send),
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<crate::process::Output>> + Send + 'a>,
        > {
            self.calls.lock().unwrap().push("run".into());
            LocalSite.run_watched(spec, cancel, on_line)
        }
        async fn exists(&self, path: &Path) -> Result<bool> {
            LocalSite.exists(path).await
        }
        async fn read(&self, path: &Path) -> Result<Option<Vec<u8>>> {
            LocalSite.read(path).await
        }
        async fn write(&self, path: &Path, data: &[u8], mode: u32) -> Result<()> {
            let name = path.file_name().unwrap().to_string_lossy();
            self.calls
                .lock()
                .unwrap()
                .push(format!("write {name} {mode:o}"));
            LocalSite.write(path, data, mode).await
        }
        async fn remove(&self, path: &Path) -> Result<()> {
            let name = path.file_name().unwrap().to_string_lossy();
            self.calls.lock().unwrap().push(format!("remove {name}"));
            LocalSite.remove(path).await
        }
        async fn make_dir(&self, path: &Path) -> Result<()> {
            LocalSite.make_dir(path).await
        }
        async fn replace_dir(&self, dir: &Path, files: Vec<(String, Vec<u8>)>) -> Result<()> {
            LocalSite.replace_dir(dir, files).await
        }
        async fn subdirs(&self, dir: &Path) -> Result<Vec<std::path::PathBuf>> {
            LocalSite.subdirs(dir).await
        }
        fn host(&self) -> Option<&str> {
            self.host.as_deref()
        }
    }

    /// One HTTP MCP server, not the gateway.
    fn docs_server() -> McpSet {
        use crate::mcp::{McpLaunch, McpServerSpec, McpTransport};
        let launches = vec![McpLaunch {
            key: "docs".into(),
            spec: McpServerSpec {
                name: "docs".into(),
                transport: McpTransport::Http,
                url: "https://mcp.example.test/mcp".into(),
                ..McpServerSpec::default()
            },
        }];
        McpSet {
            launches,
            exclusive: true,
            gateway: false,
        }
    }

    /// The process and the MCP files of a turn go through the site, in order:
    /// the file is written first, the process runs, the file is removed.
    #[tokio::test]
    async fn the_process_and_the_mcp_files_go_through_the_site() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake_claude(dir.path());
        let servers = docs_server();
        let site = Recording::default();
        let place = Workplace::new(dir.path(), Duration::from_secs(10)).on(&site);
        let turn = Turn {
            prompt: "do it",
            session: None,
            mcp: Some(&servers),
            read_only: None,
        };
        let result = agent.run(&turn, place, &mut |_| {}).await.unwrap();
        assert!(result.succeeded());
        assert_eq!(
            *site.calls.lock().unwrap(),
            ["write mcp.json 600", "run", "remove mcp.json"]
        );
        assert!(!dir.path().join(".amaru/mcp.json").exists());
    }

    /// IBM Bob reads its servers from a settings file in `$HOME`, which
    /// Amaru cannot write on a remote host: the turn fails before the CLI
    /// runs, and the daemon's own `$HOME` is left alone.
    #[tokio::test]
    async fn a_turn_that_needs_home_files_fails_on_a_host() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let mut settings = fake_claude(dir.path()).settings;
        settings.driver = DriverKind::Bob;
        settings
            .env
            .insert("HOME".into(), home.to_string_lossy().into_owned());
        let agent = Agent::new(settings);
        let servers = gateway_set();
        let site = Recording {
            host: Some("laptop".into()),
            ..Recording::default()
        };
        let place = Workplace::new(dir.path(), Duration::from_secs(10)).on(&site);
        let turn = Turn {
            prompt: "do it",
            session: None,
            mcp: Some(&servers),
            read_only: None,
        };
        let error = agent.run(&turn, place, &mut |_| {}).await.unwrap_err();
        assert!(format!("{error:#}").contains("laptop"), "{error:#}");
        assert!(site.calls.lock().unwrap().is_empty());
        assert!(!home.join(".bob/settings/mcp.json").exists());
    }
}
