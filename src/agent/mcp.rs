//! A turn's MCP servers, in the configuration each CLI reads.
//!
//! Values keep their `${NAME}` references wherever the CLI can fill them
//! in from its environment, which already holds the secrets: Claude Code
//! reads `${NAME}`, OpenCode `{env:NAME}`, IBM Bob `${env:NAME}`, and Codex takes the names of
//! the variables. A value the CLI cannot take that way is filled in here
//! and passed as an environment variable of the CLI, never as an argument.

use crate::{
    mcp::{self, McpArgs, McpLaunch, McpServerSpec, McpSet, McpTransport, Part},
    process,
};
use serde_json::{Map, Value, json};

/// Where Claude Code's configuration goes, under the worktree; `.amaru/`
/// is kept out of Git.
pub const CLAUDE_FILE: &str = ".amaru/mcp.json";

/// Claude Code: a file that holds every server, read with `--mcp-config`;
/// with `exclusive`, `--strict-mcp-config` leaves out the servers of the
/// user's own files, so the agent gets exactly the profile's.
pub fn claude(servers: &[McpLaunch], exclusive: bool) -> McpArgs {
    let mut all = Map::new();
    for s in servers {
        all.insert(s.key.clone(), claude_server(&s.spec));
    }
    let mut args = vec!["--mcp-config".to_owned(), CLAUDE_FILE.to_owned()];
    if exclusive {
        args.push("--strict-mcp-config".to_owned());
    }
    McpArgs {
        args,
        files: vec![(
            CLAUDE_FILE.to_owned(),
            json!({ "mcpServers": all }).to_string(),
        )],
        ..McpArgs::default()
    }
}

fn claude_server(spec: &McpServerSpec) -> Value {
    match spec.transport {
        McpTransport::Stdio => json!({
            "type": "stdio", "command": spec.command, "args": spec.args, "env": spec.env,
        }),
        McpTransport::Http => json!({
            "type": "http", "url": spec.url, "headers": spec.headers,
        }),
    }
}

/// Where omp reads a turn's MCP servers, under the worktree. Unlike
/// Claude's file it is not inside `.amaru/`, so the worktree keeps it out of
/// Git itself (`worktree::exclude`), and the turn removes it afterwards.
pub const OMP_FILE: &str = ".omp/mcp.json";

/// oh-my-pi: a `.omp/mcp.json` holding every server, with `--only-mcp` so
/// the agent gets exactly the profile's and none of the user's own. omp
/// expands `${NAME}` from its environment, so references stay as written,
/// as for Claude Code; the server shape is the common `mcpServers` one.
pub fn omp(servers: &[McpLaunch]) -> McpArgs {
    let mut all = Map::new();
    for s in servers {
        all.insert(s.key.clone(), claude_server(&s.spec));
    }
    let keys = servers
        .iter()
        .map(|s| s.key.as_str())
        .collect::<Vec<_>>()
        .join(",");
    McpArgs {
        args: vec!["--only-mcp".to_owned(), keys],
        files: vec![(
            OMP_FILE.to_owned(),
            json!({ "mcpServers": all }).to_string(),
        )],
        ..McpArgs::default()
    }
}

/// OpenCode: the servers in `OPENCODE_CONFIG_CONTENT`, which OpenCode
/// merges over its own configuration.
pub fn opencode(servers: &[McpLaunch]) -> McpArgs {
    let wrap = |n: &str| format!("{{env:{n}}}");
    let map = |m: &std::collections::BTreeMap<String, String>| {
        m.iter()
            .map(|(k, v)| (k.clone(), Value::String(mcp::rewrite(v, &wrap))))
            .collect::<Map<_, _>>()
    };
    let mut all = Map::new();
    for s in servers {
        let spec = &s.spec;
        let server = match spec.transport {
            McpTransport::Stdio => {
                let command: Vec<String> = std::iter::once(&spec.command)
                    .chain(&spec.args)
                    .map(|v| mcp::rewrite(v, &wrap))
                    .collect();
                json!({ "type": "local", "command": command, "environment": map(&spec.env) })
            }
            McpTransport::Http => json!({
                "type": "remote", "url": mcp::rewrite(&spec.url, &wrap),
                "headers": map(&spec.headers), "oauth": false,
            }),
        };
        all.insert(s.key.clone(), server);
    }
    let config = json!({ "mcp": { "servers": all } });
    McpArgs {
        env: [(super::opencode::CONFIG.to_owned(), config.to_string())].into(),
        ..McpArgs::default()
    }
}

/// Codex: one `-c mcp_servers.<key>={...}` per server. Codex fills in no
/// references; it reads secrets from variables it is given the names of.
pub fn codex(servers: &[McpLaunch]) -> McpArgs {
    codex_with(servers, &process::env_var)
}

/// [`codex`], with the secrets that `lookup` gives.
fn codex_with(servers: &[McpLaunch], lookup: &Lookup) -> McpArgs {
    let mut out = McpArgs::default();
    for s in servers {
        match codex_server(&s.spec, &mut out.env, lookup) {
            Ok(table) => out
                .args
                .extend(["-c".to_owned(), format!("mcp_servers.{}={table}", s.key)]),
            Err(why) => out.skipped.push((s.key.clone(), why)),
        }
    }
    out
}

/// A TOML string.
fn toml(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

fn toml_table<'a>(pairs: impl Iterator<Item = (&'a str, String)>) -> String {
    let inner: Vec<String> = pairs.map(|(k, v)| format!("{} = {v}", toml(k))).collect();
    format!("{{{}}}", inner.join(", "))
}

fn plain(text: &str) -> Option<&str> {
    match mcp::parts(text).ok()?.as_slice() {
        [] => Some(""),
        [Part::Text(t)] => Some(t),
        _ => None,
    }
}

type Lookup = dyn Fn(&str) -> Option<String>;

fn codex_server(
    spec: &McpServerSpec,
    env: &mut std::collections::BTreeMap<String, String>,
    lookup: &Lookup,
) -> Result<String, String> {
    match spec.transport {
        McpTransport::Stdio => codex_stdio(spec, env, lookup),
        McpTransport::Http => codex_http(spec),
    }
}

fn codex_stdio(
    spec: &McpServerSpec,
    env: &mut std::collections::BTreeMap<String, String>,
    lookup: &Lookup,
) -> Result<String, String> {
    let command = plain(&spec.command).ok_or("Codex cannot take a secret in the command")?;
    let args: Option<Vec<String>> = spec.args.iter().map(|a| plain(a).map(toml)).collect();
    let args = args.ok_or("Codex cannot take a secret in an argument")?;
    let mut fixed = Vec::new();
    let mut passed = Vec::new();
    for (name, value) in &spec.env {
        if let Some(text) = plain(value) {
            fixed.push((name.as_str(), toml(text)));
            continue;
        }
        // The variable is set on Codex itself, which passes it on by name.
        let filled = mcp::expand(value, lookup)
            .ok_or_else(|| format!("a secret that {name} names is not set"))?;
        if env.get(name).is_some_and(|v| *v != filled) {
            return Err(format!("another server sets {name} to something else"));
        }
        env.insert(name.clone(), filled);
        passed.push(toml(name));
    }
    let mut table = vec![
        ("command", toml(command)),
        ("args", format!("[{}]", args.join(", "))),
    ];
    if !fixed.is_empty() {
        table.push(("env", toml_table(fixed.into_iter())));
    }
    if !passed.is_empty() {
        table.push(("env_vars", format!("[{}]", passed.join(", "))));
    }
    Ok(toml_table(table.into_iter()))
}

fn codex_http(spec: &McpServerSpec) -> Result<String, String> {
    let url = plain(&spec.url).ok_or("Codex cannot take a secret in the URL")?;
    let mut table = vec![("url", toml(url))];
    let mut fixed = Vec::new();
    let mut from_env = Vec::new();
    for (name, value) in &spec.headers {
        let parts = mcp::parts(value).map_err(|e| format!("{e:#}"))?;
        match parts.as_slice() {
            [] => fixed.push((name.as_str(), toml(""))),
            [Part::Text(t)] => fixed.push((name.as_str(), toml(t))),
            [Part::Secret(n)] => from_env.push((name.as_str(), toml(n))),
            [Part::Text("Bearer "), Part::Secret(n)]
                if name.eq_ignore_ascii_case("authorization") =>
            {
                table.push(("bearer_token_env_var", toml(n)));
            }
            _ => {
                return Err(format!(
                    "Codex takes a header from a secret only as the whole value, or as Authorization: Bearer ${{NAME}}; {name} mixes them"
                ));
            }
        }
    }
    if !fixed.is_empty() {
        table.push(("http_headers", toml_table(fixed.into_iter())));
    }
    if !from_env.is_empty() {
        table.push(("env_http_headers", toml_table(from_env.into_iter())));
    }
    Ok(toml_table(table.into_iter()))
}

/// Runtimes that take no servers from Amaru: each is skipped, with why.
/// IBM Bob's user-wide MCP settings, under its home. Bob takes MCP
/// servers from no flag or variable, only from this file and the
/// workspace's `.bob/mcp.json`, which may belong to the project.
pub const BOB_FILE: &str = ".bob/settings/mcp.json";

/// IBM Bob: Wanaku's gateway, which is the same for every turn, goes into
/// [`BOB_FILE`] next to the user's own servers, with `${env:NAME}` in its
/// headers. Any other set differs from turn to turn and would stay behind
/// in that file, so its servers are left out.
pub fn bob(set: &McpSet) -> McpArgs {
    if !set.gateway {
        return unsupported(
            &set.launches,
            "IBM Bob takes only the Wanaku gateway from Amaru; it reads other MCP servers from its own settings files",
        );
    }
    let wrap = |n: &str| format!("${{env:{n}}}");
    let mut all = Map::new();
    for s in &set.launches {
        let headers: Map<_, _> = s
            .spec
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(mcp::rewrite(v, &wrap))))
            .collect();
        let url = mcp::rewrite(&s.spec.url, &wrap);
        all.insert(s.key.clone(), json!({ "url": url, "headers": headers }));
    }
    McpArgs {
        home_files: vec![(BOB_FILE.to_owned(), json!({ "mcpServers": all }))],
        ..McpArgs::default()
    }
}

pub fn unsupported(servers: &[McpLaunch], why: &str) -> McpArgs {
    McpArgs {
        skipped: servers
            .iter()
            .map(|s| (s.key.clone(), why.to_owned()))
            .collect(),
        ..McpArgs::default()
    }
}

#[cfg(test)]
mod tests;
