//! simhub-agent: a scripted stand-in for an agent CLI, for Amaru Light's
//! integration tests.
//!
//! The daemon runs it as the `command` of an agent. It answers like the CLI
//! of its driver, which it tells from its arguments (Claude Code, Codex,
//! IBM Bob, OpenCode, oh-my-pi, Kimi Code or Grok Build): sign-in checks, the event stream and
//! session ids.
//! What it does on each turn comes from `scenario.json` in the folder named
//! by `SIMHUB_AGENT`; turns the scenario leaves out get a default.
//!
//! Scenario: `{"turns": [{"when": "implement", "files": {"a.txt": "x\n"},
//! "run": ["sh command"], "result": {...}, "stall": 40, "fail": "message",
//! "exit": 2, "limit": 12, "cost": 0.25, "api_ms": 1500}]}`. An `address_review`
//! turn answers every item it is given, with the turn's `assumptions`. The n-th turn of a kind takes the n-th scenario turn with
//! that `when`. A turn with `stall` hangs for that many seconds first; with
//! `tool` too (Claude Code only), it runs a tool before that. A turn with `limit` is refused (Claude Code only): the account is out of
//! usage for that many seconds. One with `stderr` prints that there and ends before it starts a session. One with
//! `linger` stays for that many seconds after its result, as a CLI does whose
//! agent left a task in the background. Every turn is logged to `turns.jsonl` in the same folder
//! (kind, driver, start in Unix seconds, arguments, the MCP servers it was given, the prompt). A prompt of no
//! known kind is logged as `unknown` and fails the turn, so that a test sees
//! it instead of a silent default.
//!
//! Like Claude Code, the Claude driver reports `total_cost_usd` and
//! `duration_api_ms` as the session's running totals: a resumed session adds
//! the turn's `cost` (default 0.01) and `api_ms` (default 1000) to what
//! `cost-<session>` in the same folder holds. The other drivers report the
//! turn's own cost.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};
use tokio::process::Command;

/// The CLI the daemon thinks it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Driver {
    Claude,
    Codex,
    Bob,
    OpenCode,
    Omp,
    Kimi,
    Grok,
}

impl Driver {
    fn from_args(args: &[String]) -> Self {
        match args.first().map(String::as_str) {
            Some("exec" | "login") => Self::Codex,
            Some("run") if args.iter().any(|a| a == "--standalone") => Self::OpenCode,
            Some("run") => Self::Bob,
            // omp always leads with `--mode json`.
            Some("--mode") => Self::Omp,
            // Claude Code has a `-p` too, but not `--stdin` after it, and not
            // Grok's `streaming-json`.
            Some("-p") if args.get(1).is_some_and(|a| a == "--stdin") => Self::Kimi,
            Some("-p" | "--prompt-file") if args.iter().any(|a| a == "streaming-json") => {
                Self::Grok
            }
            Some("whoami") => Self::Grok,
            _ => Self::Claude,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Bob => "bob",
            Self::OpenCode => "opencode",
            Self::Omp => "omp",
            Self::Kimi => "kimi",
            Self::Grok => "grok",
        }
    }

    /// The session the daemon asks to resume, if any.
    fn resumed(self, args: &[String]) -> Option<String> {
        let flag = match self {
            Self::Claude | Self::Bob | Self::Omp => "--resume",
            Self::Codex => "resume",
            Self::OpenCode => "--session",
            Self::Kimi => "-S",
            Self::Grok => "-r",
        };
        let at = args.iter().position(|a| a == flag)?;
        args.get(at + 1).cloned()
    }
}

/// Prompt markers, most specific first, and the turn kind each one means.
/// Keep in step with `prompts/`: an unmatched prompt fails the turn.
const KINDS: &[(&str, &str)] = &[
    ("You are reviewing pull request", "review_pr"),
    // Before the "step" marker: the triage and plan result shapes are contract 2.
    ("You are triaging", "triage"),
    ("assessing a change for review", "review_triage"),
    ("Write an implementation plan", "plan"),
    ("Review the changes on branch", "self_review"),
    ("\"contract\": 2", "step"),
    ("did not accept your report", "challenge"),
    ("cannot push the branch", "push_fix"),
    ("reached its time limit", "timeout"),
    ("You are a second engineer", "second_opinion"),
    ("stepped in on your work", "guidance"),
    ("You are analyzing issue", "analyze"),
    ("think a topic through", "discuss"),
    ("You are writing tests", "tests"),
    ("Continue your work on issue", "continue"),
    ("Continue your work on failed CI run", "continue"),
    ("You are working on issue", "implement"),
    ("You are working on failed CI run", "implement"),
    ("project check", "fix_checks"),
    // Before "Rebase": a conflict in the feedback asks for a rebase too.
    ("received this feedback", "address_review"),
    // Before "Rebase": the catch-up prompt asks for a rebase onto the author.
    ("pushed new commits to the branch", "catch_up"),
    ("You are merging the work", "merge_parents"),
    ("Rebase", "rebase"),
    ("must hold only your change", "stray_files"),
];

fn kind_of(prompt: &str) -> &'static str {
    KINDS
        .iter()
        .find(|(marker, _)| prompt.contains(marker))
        .map_or("unknown", |(_, kind)| kind)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let driver = Driver::from_args(&args);
    let dir = PathBuf::from(std::env::var("SIMHUB_AGENT").context("SIMHUB_AGENT is not set")?);
    if is_about_sign_in(&args) {
        return signed_in(&dir, driver, &args);
    }
    let prompt = read_prompt()?;
    let kind = kind_of(&prompt);
    let session = driver.resumed(&args).unwrap_or_else(|| "sess-1".to_owned());
    let nth = log_turn(&dir, kind, driver, &args, &prompt)?;
    let turn = scenario_turn(&dir, kind, nth)?;
    let resumed = driver.resumed(&args).is_some();
    let spent = running_totals(&dir, &session, resumed, &turn)?;
    let out = Out {
        driver,
        session: &session,
        spent,
    };
    if let Some(code) = stop_early(&out, kind, &turn).await? {
        std::process::exit(code);
    }
    act(kind, &turn, &prompt).await?;
    emit(&out, None);
    if let Some(secs) = turn["linger"].as_u64() {
        tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
    }
    Ok(())
}

/// What a turn writes on its stream.
struct Out<'a> {
    driver: Driver,
    session: &'a str,
    /// The session's running cost and API milliseconds after this turn.
    spent: (f64, u64),
}

/// The session's cost and API time after this turn: this turn's, added to
/// the session's so far when it is resumed. Kept in `cost-<session>`.
fn running_totals(dir: &Path, session: &str, resumed: bool, turn: &Value) -> Result<(f64, u64)> {
    let path = dir.join(format!("cost-{session}"));
    let (mut usd, mut ms) = (0.0, 0);
    if resumed && let Ok(text) = std::fs::read_to_string(&path) {
        let mut parts = text.split_whitespace();
        usd = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0.0);
        ms = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    }
    usd += turn["cost"].as_f64().unwrap_or(0.01);
    ms += turn["api_ms"].as_u64().unwrap_or(1000);
    std::fs::write(&path, format!("{usd} {ms}"))
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok((usd, ms))
}

/// Stall or fail as the scenario asks; the exit code when the turn ends here.
async fn stop_early(out: &Out<'_>, kind: &str, turn: &Value) -> Result<Option<i32>> {
    if kind == "unknown" {
        let message = "simhub-agent: no turn kind matches this prompt";
        emit(out, Some(message));
        return Ok(Some(3));
    }
    if let Some(secs) = turn["stall"].as_u64() {
        emit_start(out.driver, out.session);
        if let Some(tool) = turn["tool"].as_str() {
            let call = json!({ "type": "tool_use", "id": "tool-1", "name": tool, "input": {} });
            println!(
                "{}",
                json!({ "type": "assistant", "message": { "content": [call] } })
            );
        }
        tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
    }
    if refused(turn)? {
        return Ok(Some(1));
    }
    let Some(message) = turn["fail"].as_str() else {
        return Ok(None);
    };
    emit(out, Some(message));
    let code = turn["exit"].as_i64().and_then(|c| i32::try_from(c).ok());
    Ok(Some(code.unwrap_or(1)))
}

/// Whether the CLI does not run this turn, after it says why.
fn refused(turn: &Value) -> Result<bool> {
    if let Some(secs) = turn["limit"].as_i64() {
        refuse(secs)?;
        return Ok(true);
    }
    let message = turn["stderr"].as_str();
    if let Some(message) = message {
        eprintln!("{message}");
    }
    Ok(message.is_some())
}

/// What Claude Code prints when the account has no usage left for `secs`
/// more seconds: a session of its own, whatever it was asked to resume.
fn refuse(secs: i64) -> Result<()> {
    let session = "sess-refused";
    let init = json!({ "type": "system", "subtype": "init", "session_id": session });
    let resets = now()? + secs;
    let info = json!({ "status": "rejected", "resetsAt": resets });
    let (hour, minute) = (resets / 3600 % 24, resets / 60 % 60);
    let said = format!("You've hit your 5-hour limit · resets {hour:02}:{minute:02} (UTC)");
    let event = json!({ "type": "rate_limit_event", "rate_limit_info": info });
    let result = json!({
        "type": "result", "subtype": "success", "is_error": true, "session_id": session,
        "result": said, "num_turns": 1, "total_cost_usd": 0.0,
    });
    for line in [init, event, result] {
        println!("{line}");
    }
    Ok(())
}

/// Unix seconds.
fn now() -> Result<i64> {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    Ok(i64::try_from(since.as_secs())?)
}

/// Whether the CLI is asked for its sign-in, or to sign in: that ends at once, and
/// whether it is signed in then stays up to the test.
fn is_about_sign_in(args: &[String]) -> bool {
    if args.first().is_some_and(|a| a == "whoami") {
        return true;
    }
    let pair: Vec<&str> = args.iter().take(2).map(String::as_str).collect();
    matches!(
        pair.as_slice(),
        ["auth" | "login", "status"] | ["auth", "list" | "login"]
    )
}

/// Signed in unless the folder holds `signed-out`, or `signed-out-<driver>`.
fn signed_in(dir: &Path, driver: Driver, args: &[String]) -> Result<()> {
    let own = format!("signed-out-{}", driver.name());
    if dir.join("signed-out").exists() || dir.join(own).exists() {
        let pair: Vec<&str> = args.iter().take(2).map(String::as_str).collect();
        if matches!(pair.as_slice(), ["auth", "list"]) {
            // Match the real OpenCode CLI: no credentials still exits 0.
            println!("No authenticated integrations");
            return Ok(());
        }
        println!("Not logged in");
        // Match the real Grok CLI: `whoami` ends well and says it in words.
        if driver == Driver::Grok {
            return Ok(());
        }
        std::process::exit(1);
    }
    println!("Logged in to {}", driver.name());
    Ok(())
}

fn read_prompt() -> Result<String> {
    // Read through the device: `std::io::stdin` is denied in this workspace
    // because the daemon must never read from a terminal; this is not the
    // daemon, and its stdin is the prompt the daemon pipes in.
    let mut prompt = String::new();
    std::fs::File::open("/dev/stdin")?.read_to_string(&mut prompt)?;
    Ok(prompt)
}

/// The MCP servers the daemon gave the turn, by name, as the CLI reads
/// them: Claude Code's `--mcp-config` file, OpenCode's inline config,
/// IBM Bob's user-wide settings, Grok Build's project file; `null` when there
/// is none.
fn mcp_servers(driver: Driver, args: &[String]) -> Value {
    if driver == Driver::Grok {
        return grok_servers();
    }
    let config = match driver {
        Driver::Claude => std::fs::read_to_string(".amaru/mcp.json").ok(),
        Driver::Omp => std::fs::read_to_string(".omp/mcp.json").ok(),
        Driver::OpenCode => std::env::var("OPENCODE_CONFIG_CONTENT").ok(),
        Driver::Bob => std::env::var("HOME")
            .ok()
            .and_then(|h| std::fs::read_to_string(format!("{h}/.bob/settings/mcp.json")).ok()),
        Driver::Codex | Driver::Kimi | Driver::Grok => None,
    };
    let Some(config) = config.and_then(|c| serde_json::from_str::<Value>(&c).ok()) else {
        return Value::Null;
    };
    match driver {
        Driver::OpenCode => config["mcp"]["servers"].clone(),
        // Like the real omp: `--only-mcp` keeps only the servers it names. Amaru
        // passes a name no server has to reach none, so the repository's own
        // file is reached only when the flag actually selects one of its servers.
        Driver::Omp => only_named(&config["mcpServers"], args),
        _ => config["mcpServers"].clone(),
    }
}

/// The servers Grok Build reaches: those the user gave Claude Code, unless that
/// is switched off, and those of its project file, each as the TOML of its line.
/// Like the real one, it reads the project's only in a folder it trusts.
fn grok_servers() -> Value {
    let is_off = |name: &str| std::env::var(name).as_deref() == Ok("0");
    let mut servers = serde_json::Map::new();
    if !is_off("GROK_CLAUDE_MCPS_ENABLED")
        && let Ok(home) = std::env::var("HOME")
        && let Ok(file) = std::fs::read_to_string(format!("{home}/.claude.json"))
        && let Ok(config) = serde_json::from_str::<Value>(&file)
    {
        servers.extend(
            config["mcpServers"]
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
    }
    if is_off("GROK_FOLDER_TRUST")
        && let Ok(file) = std::fs::read_to_string(".grok/config.toml")
    {
        let lines = file.lines().filter_map(|l| l.split_once(" = "));
        servers.extend(lines.map(|(key, table)| (key.trim_matches('"').to_owned(), json!(table))));
    }
    servers.into()
}

/// The servers `--only-mcp` leaves, as omp applies it: it drops empty names, and
/// an empty allow-list (the flag absent, or only empty names) filters nothing,
/// so every server stays. A non-empty list keeps only the servers it names.
fn only_named(servers: &Value, args: &[String]) -> Value {
    let names: Vec<&str> = args
        .windows(2)
        .find(|w| w[0] == "--only-mcp")
        .map(|w| w[1].split(',').filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let kept = servers
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| names.is_empty() || names.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    Value::Object(kept)
}

/// The providers in OpenCode's inline config, with each `{env:NAME}` filled
/// in from the environment as OpenCode does; `null` when there are none.
fn opencode_providers(driver: Driver) -> Value {
    let Driver::OpenCode = driver else {
        return Value::Null;
    };
    let Ok(mut config) = std::env::var("OPENCODE_CONFIG_CONTENT") else {
        return Value::Null;
    };
    while let Some(start) = config.find("{env:") {
        let Some(len) = config[start..].find('}') else {
            break;
        };
        let name = &config[start + 5..start + len];
        let value = std::env::var(name).unwrap_or_default();
        config.replace_range(start..=start + len, &value);
    }
    serde_json::from_str::<Value>(&config).map_or(Value::Null, |c| c["providers"].clone())
}

/// Log the turn and give back how many turns of its kind came before. The
/// log is locked from the count to the write: two agents that start at once
/// (the parents of a ticket) would otherwise both count the same turns
/// before them and take the same scenario turn.
fn log_turn(
    dir: &Path,
    kind: &str,
    driver: Driver,
    args: &[String],
    prompt: &str,
) -> Result<usize> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(dir.join("turns.jsonl"))?;
    file.lock()?;
    let mut before = String::new();
    file.read_to_string(&mut before)?;
    let nth = before
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|l| l["kind"] == kind)
        .count();
    let entry = json!({
        "kind": kind,
        "driver": driver.name(),
        "at": now()?,
        "pid": std::process::id(),
        "args": args,
        "cwd": std::env::current_dir()?.display().to_string(),
        "mcp": mcp_servers(driver, args),
        "providers": opencode_providers(driver),
        "prompt": prompt,
    });
    // In one write, so that a test never reads half a line.
    file.write_all(format!("{entry}\n").as_bytes())?;
    Ok(nth)
}

/// The `nth` scenario turn for `kind`, or an empty object for the default.
fn scenario_turn(dir: &Path, kind: &str, nth: usize) -> Result<Value> {
    let path = dir.join("scenario.json");
    let scenario: Value = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).with_context(|| format!("{}", path.display()))?,
        Err(_) => json!({}),
    };
    let turns = scenario["turns"].as_array().cloned().unwrap_or_default();
    let mine: Vec<Value> = turns.into_iter().filter(|t| t["when"] == kind).collect();
    Ok(mine.get(nth).cloned().unwrap_or_else(|| json!({})))
}

/// Change the worktree, commit, and write `.amaru/result.json`.
async fn act(kind: &str, turn: &Value, prompt: &str) -> Result<()> {
    let mut files: Vec<(String, String)> = turn["files"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
                .collect()
        })
        .unwrap_or_default();
    if files.is_empty() && turn["run"].is_null() && kind == "implement" {
        files.push(("feature.txt".into(), "done\n".into()));
    }
    for (name, content) in &files {
        std::fs::write(name, content)?;
    }
    run_commands(turn).await?;
    commit(kind).await?;
    std::fs::create_dir_all(".amaru")?;
    if kind == "review_pr" {
        let text = turn["review"].as_str().unwrap_or("Found nothing.");
        std::fs::write(".amaru/review.md", text)?;
    }
    let result = turn
        .get("result")
        .cloned()
        .unwrap_or_else(|| default_result(kind, turn, prompt));
    std::fs::write(".amaru/result.json", with_files(result).await?.to_string())?;
    Ok(())
}

/// Who the scenario's commands commit as, whatever Git config they find, unless
/// the daemon says who.
const IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "agent"),
    ("GIT_AUTHOR_EMAIL", "agent@example.com"),
    ("GIT_COMMITTER_NAME", "agent"),
    ("GIT_COMMITTER_EMAIL", "agent@example.com"),
];

/// The scenario's shell commands, in the worktree.
async fn run_commands(turn: &Value) -> Result<()> {
    let commands = turn["run"].as_array().into_iter().flatten();
    for command in commands.filter_map(Value::as_str) {
        let status = Command::new("sh")
            .args(["-c", command])
            .envs(
                IDENTITY
                    .into_iter()
                    .filter(|(name, _)| std::env::var_os(name).is_none()),
            )
            .status()
            .await?;
        if !status.success() {
            bail!("scenario command failed: {command}");
        }
    }
    Ok(())
}

async fn git(args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=agent",
            "-c",
            "user.email=agent@example.com",
        ])
        .args(args)
        .output()
        .await?;
    if !output.status.success() {
        bail!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Commit what the turn changed, if anything.
async fn commit(kind: &str) -> Result<()> {
    // Amaru keeps .amaru/ out of Git itself (it is ignored in the worktree).
    git(&["add", "-A"]).await?;
    if !git(&["diff", "--cached", "--name-only"]).await?.is_empty() {
        git(&["commit", "-qm", &format!("simhub-agent: {kind}")]).await?;
    }
    Ok(())
}

fn reviewed(turn: &Value, summary: Option<&str>) -> Value {
    json!({ "contract": 2, "outcome": "completed",
            "summary": summary.unwrap_or("Reviewed the pull request"),
            "outputs": { "verdict": turn["verdict"].as_str().unwrap_or("comment"),
                         "comments": turn["comments"] } })
}

/// Every feedback item answered, with the turn's `reply` if it has one, and
/// the turn's `assumptions`.
fn addressed(turn: &Value, prompt: &str, summary: Option<&str>) -> Value {
    let body = |id| match turn["reply"].as_str() {
        Some(reply) => reply.to_owned(),
        None => format!("Addressed {id}"),
    };
    let replies: Vec<Value> = feedback_ids(prompt)
        .map(|id| json!({ "thread_id": id, "body": body(id) }))
        .collect();
    let assumptions = turn["assumptions"].as_array().cloned().unwrap_or_default();
    json!({ "status": "done", "summary": summary.unwrap_or("Addressed the feedback"),
            "complete": true, "replies": replies, "assumptions": assumptions })
}

fn default_result(kind: &str, turn: &Value, prompt: &str) -> Value {
    // A turn may set `summary` to tell its rounds apart, since a scenario can
    // run the same kind more than once.
    let summary = turn["summary"].as_str();
    match kind {
        "step" => {
            json!({ "contract": 2, "outcome": "completed", "summary": summary.unwrap_or("Did the step") })
        }
        "review_pr" => reviewed(turn, summary),
        "triage" => json!({ "contract": 2, "outcome": "completed",
            "summary": summary.unwrap_or("Triaged the effort"),
            "level": turn["level"].as_str().unwrap_or("balanced"),
            "plan_needed": turn["plan_needed"].as_bool().unwrap_or(true),
            "reasons": ["a normal change"] }),
        "plan" => json!({ "contract": 2, "outcome": "completed",
            "summary": summary.unwrap_or("Wrote the plan"),
            "plan": turn["plan"].as_str().unwrap_or(
                "Scope: do the work. Files: src/x.rs. Tests: a unit test. Open questions: none.") }),
        "review_triage" => json!({ "contract": 2, "outcome": "completed",
            "summary": summary.unwrap_or("Judged the review effort"),
            "level": turn["level"].as_str().unwrap_or("balanced"),
            "reasons": ["a normal change"] }),
        "address_review" => addressed(turn, prompt, summary),
        _ => {
            let did = format!("Did the {kind} turn");
            json!({ "status": "done", "summary": summary.unwrap_or(&did), "complete": true })
        }
    }
}

/// The ids of the feedback items a review prompt lists (``- id `X` ``).
fn feedback_ids(prompt: &str) -> impl Iterator<Item = &str> {
    prompt
        .lines()
        .filter_map(|l| l.strip_prefix("- id `"))
        .filter_map(|l| l.split('`').next())
}

/// Add the files the branch changes, unless the scenario listed them.
async fn with_files(mut result: Value) -> Result<Value> {
    if result.get("files").is_none() {
        let changed = git(&["diff", "--name-only", "upstream/main...HEAD"])
            .await
            .unwrap_or_default();
        let files: Vec<&str> = changed.lines().collect();
        result["files"] = json!(files);
    }
    Ok(result)
}

fn emit_start(driver: Driver, session: &str) {
    let line = match driver {
        Driver::Claude => json!({ "type": "system", "subtype": "init", "session_id": session }),
        Driver::Codex => json!({ "type": "thread.started", "thread_id": session }),
        Driver::OpenCode => {
            json!({ "type": "step_start", "sessionID": session, "part": { "type": "step-start" } })
        }
        Driver::Bob => json!({ "type": "message", "role": "assistant", "content": "Working." }),
        Driver::Omp => json!({ "type": "session", "id": session }),
        // The session comes only at the end of the turn.
        Driver::Kimi => json!({ "role": "meta", "type": "system.version", "version": "2.11.1" }),
        Driver::Grok => json!({ "type": "thought", "data": "Working." }),
    };
    println!("{line}");
    if driver == Driver::Claude {
        // A tool whose output comes after its call, as in every real turn.
        let call = json!({ "type": "tool_use", "id": "look", "name": "Bash", "input": { "command": "ls" } });
        println!(
            "{}",
            json!({ "type": "assistant", "message": { "content": [call] } })
        );
        let output =
            json!({ "type": "tool_result", "tool_use_id": "look", "content": "README.md" });
        println!(
            "{}",
            json!({ "type": "user", "message": { "content": [output] } })
        );
    }
}

/// Claude Code's `result` message, with the session's running totals.
fn claude_result(out: &Out<'_>, error: Option<&str>) -> Value {
    let (usd, ms) = out.spent;
    json!({ "type": "result", "is_error": error.is_some(), "result": error.unwrap_or("Done."),
            "session_id": out.session, "total_cost_usd": usd, "duration_api_ms": ms })
}

/// The rest of the stream: a message and the end of the turn, failed when
/// `error` is given.
fn emit(out: &Out<'_>, error: Option<&str>) {
    emit_start(out.driver, out.session);
    for line in end_lines(out, error) {
        println!("{line}");
    }
}

/// The closing lines of a turn, in the driver's own stream format.
fn end_lines(out: &Out<'_>, error: Option<&str>) -> Vec<Value> {
    let (driver, session) = (out.driver, out.session);
    let text = error.unwrap_or("Done.");
    match driver {
        Driver::Claude => vec![claude_result(out, error)],
        Driver::Codex => vec![
            json!({ "type": "item.completed", "item": { "type": "agent_message", "text": text } }),
            if error.is_some() {
                json!({ "type": "turn.failed", "error": { "message": text } })
            } else {
                json!({ "type": "turn.completed", "usage": {} })
            },
        ],
        Driver::Bob => vec![
            json!({ "type": "result", "status": if error.is_some() { "error" } else { "success" }, "last_message": text, "stats": { "task_id": session } }),
        ],
        Driver::OpenCode => vec![
            json!({ "type": "text", "sessionID": session, "part": { "type": "text", "text": text } }),
            if error.is_some() {
                json!({ "type": "error", "sessionID": session, "error": { "type": "simhub", "message": text } })
            } else {
                json!({ "type": "step_finish", "sessionID": session, "part": { "type": "step-finish", "reason": "stop", "cost": 0.01 } })
            },
        ],
        Driver::Omp => omp_end(text, error.is_some()),
        Driver::Kimi => kimi_end(session, error),
        Driver::Grok => grok_end(session, error),
    }
}

/// omp's `message_end` (with usage and cost) and `agent_end`.
fn omp_end(text: &str, failed: bool) -> Vec<Value> {
    let message = json!({
        "role": "assistant",
        "content": [{ "type": "text", "text": text }],
        // omp nests the cost inside `usage`.
        "usage": { "input": 1, "output": 1, "cost": { "total": 0.01 } },
        "stopReason": if failed { "error" } else { "end_turn" },
        "errorMessage": if failed { text } else { "" },
    });
    vec![
        json!({ "type": "message_end", "message": message }),
        json!({ "type": "agent_end" }),
    ]
}

/// A tool call with its output, the last message and the session of a Kimi
/// turn. A failed one says why on stderr, and names no session.
fn kimi_end(session: &str, error: Option<&str>) -> Vec<Value> {
    let call = json!({ "type": "function", "id": "look",
                       "function": { "name": "Bash", "arguments": "{\"command\":\"ls\"}" } });
    let mut lines = vec![
        json!({ "role": "assistant", "content": "Let me look.", "tool_calls": [call] }),
        json!({ "role": "tool", "tool_call_id": "look", "content": "README.md\n" }),
    ];
    if let Some(error) = error {
        eprintln!("error: failed to run prompt: {error}");
        return lines;
    }
    lines.extend([
        json!({ "role": "assistant", "content": "Done." }),
        json!({ "role": "meta", "type": "session.resume_hint", "session_id": session,
                "command": format!("kimi -r {session}") }),
    ]);
    lines
}

/// A tool call with its output, the last message and the session of a Grok
/// turn. A failed one ends with `error` and names no session.
fn grok_end(session: &str, error: Option<&str>) -> Vec<Value> {
    let mut lines = vec![
        json!({ "type": "text", "data": "Let me " }),
        json!({ "type": "text", "data": "look." }),
        json!({
            "type": "tool_call", "toolCallId": "look", "title": "Bash", "kind": "execute",
            "status": "in_progress", "toolName": "run_terminal_cmd",
            "rawInput": { "command": "ls" }, "content": [], "locations": []
        }),
        json!({
            "type": "tool_call_update", "toolCallId": "look", "status": "completed",
            "content": [], "rawOutput": "README.md\n", "locations": []
        }),
    ];
    if let Some(error) = error {
        lines.push(json!({ "type": "error", "message": error }));
        return lines;
    }
    lines.extend([
        json!({ "type": "text", "data": "Done." }),
        json!({
            "type": "end", "stopReason": "end_turn", "sessionId": session,
            "num_turns": 1, "total_cost_usd": 0.01
        }),
    ]);
    lines
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// Agents that start at once each take a turn of their own: no two of
    /// them count the same turns before them.
    #[test]
    fn turns_logged_at_once_each_get_their_own_number() {
        let dir = tempfile::tempdir().unwrap();
        let mut numbers: Vec<usize> = std::thread::scope(|scope| {
            let agents: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        (0..25)
                            .map(|_| log_turn(dir.path(), "implement", Driver::Claude, &[], "go"))
                            .collect::<Result<Vec<_>>>()
                            .unwrap()
                    })
                })
                .collect();
            agents.into_iter().flat_map(|a| a.join().unwrap()).collect()
        });
        numbers.sort_unstable();
        assert_eq!(numbers, (0..200).collect::<Vec<_>>());
    }
}
