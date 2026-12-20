//! Driving agent CLIs as resumable, streaming sessions.
//!
//! The daemon starts one session per ticket and resumes it for every later
//! step, so the agent keeps its context: the code it read, the plan it made
//! and the feedback it already handled.

mod bob;
mod claude;
mod codex;
pub mod mcp;
mod omp;
mod opencode;

use crate::{
    mcp::{McpArgs, McpSet},
    process::{Cancel, Exit, Spec},
    settings::{AgentSettings, DriverKind},
    site::Site,
};
use anyhow::Result;
use std::{collections::BTreeMap, path::Path, time::Duration};

/// One request to the agent.
#[derive(Clone, Copy, Debug)]
pub struct Turn<'a> {
    pub prompt: &'a str,
    /// Resume this session instead of starting a new one.
    pub session: Option<&'a str>,
    /// The turn's MCP servers: its profile's, or Wanaku's gateway; `None`
    /// leaves the CLI with whatever its own configuration has.
    pub mcp: Option<&'a McpSet>,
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
}

impl TurnResult {
    /// The process exited cleanly and the CLI reported no error.
    pub fn succeeded(&self) -> bool {
        self.exit == Some(Exit::Code(0)) && !self.is_error
    }
}

/// How to talk to one agent CLI.
pub trait Driver: Send + Sync {
    /// Arguments for a turn; the prompt goes to stdin.
    fn args(&self, turn: &Turn<'_>, settings: &AgentSettings) -> Vec<String>;
    /// Read one line of the CLI's JSON stream.
    fn parse(&self, line: &str, result: &mut TurnResult) -> Vec<AgentEvent>;
    /// Environment variables the driver sets from the settings, under the
    /// agent's own `env`.
    fn env(&self, _settings: &AgentSettings) -> BTreeMap<String, String> {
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
    pub cancel: Option<Cancel>,
}

impl Agent {
    pub fn new(settings: AgentSettings) -> Self {
        let driver: Box<dyn Driver> = match settings.driver {
            DriverKind::Claude => Box::new(claude::Claude),
            DriverKind::Codex => Box::new(codex::Codex),
            DriverKind::Bob => Box::<bob::Bob>::default(),
            DriverKind::OpenCode => Box::new(opencode::OpenCode),
            DriverKind::Omp => Box::new(omp::Omp),
        };
        Self { settings, driver }
    }

    /// What the CLI gets for `servers`, and the servers it cannot take.
    pub fn mcp(&self, set: &McpSet) -> McpArgs {
        self.driver.mcp(set)
    }

    /// The process of a turn, and the MCP files it reads.
    fn spec(&self, turn: &Turn<'_>, place: &Workplace<'_>) -> (Spec, Vec<(String, String)>) {
        let mut env = self.driver.env(&self.settings);
        let mcp = turn.mcp.map(|s| self.driver.mcp(s)).unwrap_or_default();
        let config = self.driver.config_variable();
        for (name, value) in mcp.env.into_iter().chain(self.settings.env.clone()) {
            put(&mut env, config, name, value);
        }
        let spec = Spec {
            program: self.settings.command.clone(),
            args: self.driver.args(turn, &self.settings),
            env,
            cwd: place.cwd.to_path_buf(),
            stdin: Some(turn.prompt.to_owned()),
            timeout: place.timeout,
            idle: place.idle,
        };
        (spec, mcp.files)
    }

    /// Run one turn, passing each event to `on_event` as it arrives.
    pub async fn run(
        &self,
        turn: &Turn<'_>,
        place: Workplace<'_>,
        on_event: &mut (dyn FnMut(&AgentEvent) + Send),
    ) -> Result<TurnResult> {
        let (spec, files) = self.spec(turn, &place);
        write_files(place.site, place.cwd, &files).await?;
        let mut result = TurnResult {
            session_id: turn.session.map(str::to_owned),
            ..TurnResult::default()
        };
        let output = place
            .site
            .run_watched(&spec, place.cancel, &mut |line| {
                let events = self.driver.parse(line, &mut result);
                let is_progress = !events.iter().any(|e| matches!(e, AgentEvent::Retry(_)));
                for event in &events {
                    on_event(event);
                }
                is_progress
            })
            .await;
        remove_files(place.site, place.cwd, &files).await;
        let output = output?;
        result.exit = Some(output.exit);
        result.stderr = output.stderr;
        Ok(result)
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

/// Remove them after the turn. A file left behind holds no secret value
/// (only references), sits in the Git-ignored `.amaru/`, and the next
/// turn writes it again, so a failure only goes to the log.
async fn remove_files(site: &dyn Site, cwd: &Path, files: &[(String, String)]) {
    for (path, _) in files {
        let path = cwd.join(path);
        if let Err(e) = site.remove(&path).await {
            crate::scheduler::log(&format!("cannot remove {}: {e}", path.display()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{process, site::LocalSite};
    use std::collections::BTreeMap;

    /// A fake CLI that echoes its arguments and prompt as Claude stream-json.
    const FAKE: &str = r#"prompt=$(cat); printf '{"type":"system","subtype":"init","session_id":"s-1"}\n'; printf '{"type":"assistant","message":{"content":[{"type":"text","text":"%s"}]}}\n' "$prompt"; printf '{"type":"result","is_error":false,"result":"args: %s","session_id":"s-1","num_turns":2}\n' "$*""#;

    fn fake_claude(dir: &Path) -> Agent {
        let script = dir.join("fake-claude");
        std::fs::write(&script, format!("#!/bin/sh\n{FAKE}\n")).unwrap();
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
        let place = Workplace {
            site: &LocalSite,
            cwd: dir.path(),
            timeout: Duration::from_secs(10),
            idle: None,
            cancel: None,
        };
        let turn = Turn {
            prompt: "do it",
            session: Some("s-1"),
            mcp: None,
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

    /// A site that counts what a turn asks of it and does it locally.
    #[derive(Debug, Default)]
    struct Recording {
        calls: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl Site for Recording {
        fn run_watched<'a>(
            &'a self,
            spec: &'a Spec,
            cancel: Option<Cancel>,
            on_line: &'a mut (dyn FnMut(&str) -> bool + Send),
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<process::Output>> + Send + 'a>>
        {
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
    }

    /// The process and the MCP files of a turn go through the site, in order:
    /// the file is written first, the process runs, the file is removed.
    #[tokio::test]
    async fn the_process_and_the_mcp_files_go_through_the_site() {
        let dir = tempfile::tempdir().unwrap();
        let agent = fake_claude(dir.path());
        let servers = docs_server();
        let site = Recording::default();
        let place = Workplace {
            site: &site,
            cwd: dir.path(),
            timeout: Duration::from_secs(10),
            idle: None,
            cancel: None,
        };
        let turn = Turn {
            prompt: "do it",
            session: None,
            mcp: Some(&servers),
        };
        let result = agent.run(&turn, place, &mut |_| {}).await.unwrap();
        assert!(result.succeeded());
        assert_eq!(
            *site.calls.lock().unwrap(),
            ["write mcp.json 600", "run", "remove mcp.json"]
        );
        assert!(!dir.path().join(".amaru/mcp.json").exists());
    }

    /// One HTTP MCP server.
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
        }
    }

    /// The environment of a turn of `settings` with one HTTP MCP server.
    fn env_with_a_server(settings: AgentSettings) -> BTreeMap<String, String> {
        let servers = docs_server();
        let dir = tempfile::tempdir().unwrap();
        let turn = Turn {
            prompt: "x",
            session: None,
            mcp: Some(&servers),
        };
        let place = Workplace {
            site: &LocalSite,
            cwd: dir.path(),
            timeout: Duration::from_secs(1),
            idle: None,
            cancel: None,
        };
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
}
