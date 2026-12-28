//! Driving agent CLIs as resumable, streaming sessions.
//!
//! The daemon starts one session per ticket and resumes it for every later
//! step, so the agent keeps its context: the code it read, the plan it made
//! and the feedback it already handled.

mod bob;
mod claude;
mod cli;
mod codex;
mod limit;
pub mod mcp;
mod opencode;
mod read_only;

pub use amaru_agent_cli::{Cli, Instructions, Refusal};
pub use cli::{Identity, IdentitySource};
pub use limit::{Limit, without_reset};
pub use read_only::{ReadOnly, refused};

use crate::{
    mcp::{McpArgs, McpSet},
    process::{self, Cancel, Exit, Line, Spec},
    settings::AgentSettings,
};
use anyhow::{Context, Result};
use std::{collections::BTreeMap, path::Path, time::Duration};

/// One request to the agent.
#[derive(Clone, Copy, Debug, Default)]
pub struct Turn<'a> {
    pub prompt: &'a str,
    /// Resume this session instead of starting a new one.
    pub session: Option<&'a str>,
    /// The turn's MCP servers: its profile's, or Wanaku's gateway; `None`
    /// leaves the CLI with whatever its own configuration has.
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
    /// A turn in `cwd` with only a time limit.
    pub const fn new(cwd: &'a Path, timeout: Duration) -> Self {
        Self {
            cwd,
            timeout,
            idle: None,
            report: None,
            cancel: None,
            without: Vec::new(),
            env: BTreeMap::new(),
        }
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

    /// Write the files a turn's MCP servers need; return the ones under
    /// the worktree, which go after the turn.
    async fn put_files(&self, cwd: &Path, mcp: McpArgs) -> Result<Vec<(String, String)>> {
        put_home_files(crate::setup::home(&self.settings), mcp.home_files).await?;
        write_files(cwd, &mcp.files).await?;
        Ok(mcp.files)
    }

    /// Run one turn, passing each event to `on_event` as it arrives.
    pub async fn run(
        &self,
        turn: &Turn<'_>,
        place: Workplace<'_>,
        on_event: &mut (dyn FnMut(&AgentEvent) + Send),
    ) -> Result<TurnResult> {
        let (spec, mcp) = self.spec(turn, &place);
        let files = Box::pin(self.put_files(place.cwd, mcp)).await?;
        let mut result = TurnResult {
            session_id: turn.session.map(str::to_owned),
            ..TurnResult::default()
        };
        let report = place.report.map(|file| place.cwd.join(file));
        // One left by an earlier turn says nothing about this one.
        let before = report.as_deref().and_then(written);
        let output = process::run_watched(&spec, place.cancel, &mut |line| {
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
        remove_files(place.cwd, &files).await;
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
async fn write_files(cwd: &Path, files: &[(String, String)]) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for (path, content) in files {
        let path = cwd.join(path);
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        tokio::fs::write(&path, content).await?;
        tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).await?;
    }
    Ok(())
}

/// Put a turn's servers into the CLI's own settings files under `home`
/// (`McpArgs::home_files`), keeping the rest of each file. A file that
/// cannot be read as a JSON object is left as it is, since overwriting it
/// would lose the user's settings, and the turn fails: run without them,
/// the CLI would reach its servers around Wanaku's audit.
async fn put_home_files(
    home: Option<std::path::PathBuf>,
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

/// Remove them after the turn. A file left behind holds no secret value
/// (only references), sits in the Git-ignored `.amaru/`, and the next
/// turn writes it again, so a failure only goes to the log.
async fn remove_files(cwd: &Path, files: &[(String, String)]) {
    for (path, _) in files {
        let path = cwd.join(path);
        if let Err(e) = tokio::fs::remove_file(&path).await {
            crate::scheduler::log(&format!("cannot remove {}: {e}", path.display()));
        }
    }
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
}
