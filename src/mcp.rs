//! MCP servers: tools an agent reaches through the Model Context Protocol.
//!
//! A server is a shared item, like a resource: roles link it, and a profile
//! adds one or switches a role's off, per project. Only enabled servers that
//! a turn's profile uses reach the agent, translated by the runtime's driver
//! into the configuration its CLI reads.
//!
//! Credentials are never stored here. A value names a secret with `${NAME}`;
//! every process the daemon starts already has the secrets as environment
//! variables, so the drivers pass the reference, not the value, and the
//! value never shows up in a command line, an event or a prompt.

pub mod catalog;
pub mod probe;

use crate::agents::{self, ProfileResource};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The most arguments, variables or headers one server may have.
const MAX_ITEMS: usize = 64;
/// The longest command, argument, URL, variable or header value.
const MAX_VALUE: usize = 8 * 1024;

/// How the agent's CLI talks to a server.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    /// A local process the CLI starts, speaking over stdin and stdout.
    #[default]
    Stdio,
    /// A remote server over streamable HTTP.
    Http,
}

/// What an operator writes about a server.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct McpServerSpec {
    pub name: String,
    pub description: String,
    pub transport: McpTransport,
    /// The program a stdio server runs.
    pub command: String,
    pub args: Vec<String>,
    /// Where an http server listens.
    pub url: String,
    /// Environment variables of a stdio server.
    pub env: BTreeMap<String, String>,
    /// Headers sent to an http server.
    pub headers: BTreeMap<String, String>,
    /// A page about the server, such as its entry on mcpcatalog.dev.
    pub docs_url: Option<String>,
    /// A disabled server keeps its links but reaches no agent.
    pub enabled: bool,
}

impl Default for McpServerSpec {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            transport: McpTransport::Stdio,
            command: String::new(),
            args: Vec::new(),
            url: String::new(),
            env: BTreeMap::new(),
            headers: BTreeMap::new(),
            docs_url: None,
            enabled: true,
        }
    }
}

/// The last time the server was tried from the page.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct McpTest {
    pub ok: bool,
    pub at: String,
    pub millis: u64,
    /// The tools it offered.
    pub tools: Vec<String>,
    /// Why it failed, with no secret value in it.
    pub error: Option<String>,
}

/// A server as stored.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct McpServer {
    pub id: String,
    /// The catalog entry it was added from; its transport and address stay
    /// as the catalog has them.
    pub catalog: Option<String>,
    #[serde(flatten)]
    pub spec: McpServerSpec,
    pub last_test: Option<McpTest>,
    pub created_at: String,
    pub updated_at: String,
}

/// A server a profile adds, or a role's server it switches off.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProfileMcpServer {
    pub server: String,
    /// Only for this project; `None` for every project.
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default = "yes")]
    pub active: bool,
}

const fn yes() -> bool {
    true
}

impl ProfileMcpServer {
    pub fn clean(&mut self) {
        self.server = self.server.trim().to_owned();
        self.project = self
            .project
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_lowercase);
    }
}

/// The servers a profile uses in `repo`: the role's, less those the profile
/// switches off there, and those the profile adds there.
pub fn active_servers(role: &[String], profile: &[ProfileMcpServer], repo: &str) -> Vec<String> {
    let links: Vec<ProfileResource> = profile
        .iter()
        .map(|p| ProfileResource {
            resource: p.server.clone(),
            project: p.project.clone(),
            active: p.active,
        })
        .collect();
    agents::active_resources(role, &links, repo)
}

/// Whether `url` is plain HTTP to this machine: the host itself must be
/// `localhost`, `127.0.0.1` or `[::1]`, optionally with a port, so that
/// `http://localhost.example.com` or `http://localhost@example.com` (headers,
/// secrets included, in plain text to another host) are refused.
fn local_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    ["localhost", "127.0.0.1", "[::1]"].iter().any(|host| {
        authority.strip_prefix(host).is_some_and(|port| {
            port.is_empty()
                || port
                    .strip_prefix(':')
                    .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        })
    })
}

impl McpServerSpec {
    /// Trim every field and check it, so that every driver can pass it on.
    pub fn clean(mut self) -> Result<Self> {
        self.name = agents::name(&self.name, "MCP server")?;
        self.description = agents::text(&self.description, "description")?;
        self.command = value(&self.command, "command")?;
        self.url = value(&self.url, "URL")?;
        self.args = self
            .args
            .iter()
            .map(|a| value(a, "argument"))
            .filter(|a| !matches!(a, Ok(a) if a.is_empty()))
            .collect::<Result<_>>()?;
        self.docs_url = docs_url(self.docs_url.as_deref())?;
        self.env = pairs(&self.env, "variable", is_env_name)?;
        self.headers = pairs(&self.headers, "header", is_header_name)?;
        match self.transport {
            McpTransport::Stdio => self.check_stdio()?,
            McpTransport::Http => self.check_http()?,
        }
        self.secrets()?;
        Ok(self)
    }

    fn check_stdio(&self) -> Result<()> {
        if self.command.is_empty() {
            bail!("a stdio server needs a command");
        }
        if !self.url.is_empty() || !self.headers.is_empty() {
            bail!("a stdio server has a command, not a URL or headers");
        }
        if self.args.len() > MAX_ITEMS {
            bail!("a server takes at most {MAX_ITEMS} arguments");
        }
        Ok(())
    }

    fn check_http(&self) -> Result<()> {
        if !self.command.is_empty() || !self.args.is_empty() || !self.env.is_empty() {
            bail!("an http server has a URL and headers, not a command or variables");
        }
        let url = &self.url;
        if !url.starts_with("https://") && !local_http(url) {
            bail!("the URL must start with https:// (http:// only for localhost)");
        }
        Ok(())
    }

    /// The secrets the server's values name, each once.
    pub fn secrets(&self) -> Result<BTreeSet<String>> {
        let mut names = BTreeSet::new();
        let texts = [&self.command, &self.url]
            .into_iter()
            .chain(&self.args)
            .chain(self.env.values())
            .chain(self.headers.values());
        for text in texts {
            names.extend(references(text)?);
        }
        Ok(names)
    }

    /// The secrets the server names that `known` does not have.
    pub fn missing(&self, known: &dyn Fn(&str) -> bool) -> Vec<String> {
        // A spec that was cleaned has valid references.
        self.secrets()
            .unwrap_or_default()
            .into_iter()
            .filter(|n| !known(n))
            .collect()
    }
}

/// One trimmed value, without line breaks.
fn value(text: &str, what: &str) -> Result<String> {
    let text = text.trim();
    if text.len() > MAX_VALUE {
        bail!("the {what} is longer than {MAX_VALUE} bytes");
    }
    if text.contains(['\n', '\r', '\0']) {
        bail!("the {what} must be one line");
    }
    Ok(text.to_owned())
}

fn docs_url(text: Option<&str>) -> Result<Option<String>> {
    let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(None);
    };
    if !text.starts_with("https://") || text.len() > 2048 || text.contains(char::is_whitespace) {
        bail!("the docs page must be an https:// address");
    }
    Ok(Some(text.to_owned()))
}

fn pairs(
    map: &BTreeMap<String, String>,
    what: &str,
    valid: fn(&str) -> bool,
) -> Result<BTreeMap<String, String>> {
    if map.len() > MAX_ITEMS {
        bail!("a server takes at most {MAX_ITEMS} of each kind of {what}");
    }
    let mut out = BTreeMap::new();
    for (key, text) in map {
        let key = key.trim();
        if !valid(key) {
            bail!("invalid {what} name {key:?}");
        }
        out.insert(key.to_owned(), value(text, what)?);
    }
    Ok(out)
}

/// An environment variable name: letters, digits and `_`, not first a digit.
pub fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name.len() <= 128
}

/// An HTTP header name: a token.
fn is_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c))
}

/// A secret's name, as the secrets page accepts it.
fn is_secret_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// One part of a value: text as written, or a secret it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part<'a> {
    Text(&'a str),
    Secret(&'a str),
}

/// Split a value into text and `${NAME}` references.
pub fn parts(text: &str) -> Result<Vec<Part<'_>>> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        if start > 0 {
            out.push(Part::Text(&rest[..start]));
        }
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            bail!("unclosed ${{ in {text:?}");
        };
        let name = &after[..end];
        if !is_secret_name(name) {
            bail!("${{{name}}} does not name a secret: use A-Z, 0-9 and _");
        }
        out.push(Part::Secret(name));
        rest = &after[end + 1..];
    }
    if !rest.is_empty() {
        out.push(Part::Text(rest));
    }
    Ok(out)
}

/// The secrets a value names.
pub fn references(text: &str) -> Result<Vec<String>> {
    Ok(parts(text)?
        .into_iter()
        .filter_map(|p| match p {
            Part::Secret(n) => Some(n.to_owned()),
            Part::Text(_) => None,
        })
        .collect())
}

/// A value with every reference written as `wrap` makes it.
pub fn rewrite(text: &str, wrap: &dyn Fn(&str) -> String) -> String {
    let Ok(parts) = parts(text) else {
        return text.to_owned();
    };
    parts
        .into_iter()
        .map(|p| match p {
            Part::Text(t) => t.to_owned(),
            Part::Secret(n) => wrap(n),
        })
        .collect()
}

/// A value with every reference replaced by the secret's value; `None`
/// when one is not set.
pub fn expand(text: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let mut out = String::new();
    for part in parts(text).ok()? {
        match part {
            Part::Text(t) => out.push_str(t),
            Part::Secret(n) => out.push_str(&lookup(n)?),
        }
    }
    Some(out)
}

/// A value without the secrets' values: for error messages from a server
/// that may echo what it was given.
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_owned();
    for value in secrets.iter().filter(|v| v.len() >= 4) {
        out = out.replace(value.as_str(), "•••");
    }
    out
}

/// A server as a turn starts it: its key in the CLI's configuration, and
/// its spec with references still in place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpLaunch {
    pub key: String,
    pub spec: McpServerSpec,
}

/// The MCP servers of a turn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpSet {
    pub launches: Vec<McpLaunch>,
    /// Only these servers: the CLI leaves out the ones of its own
    /// configuration where it can (Claude Code's `--strict-mcp-config`).
    pub exclusive: bool,
    /// The one launch is Wanaku's gateway, the same for every turn, so a
    /// CLI may keep it in its user-wide settings (IBM Bob).
    pub gateway: bool,
}

/// What a driver adds to a turn for its MCP servers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpArgs {
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Files to write under the worktree before the turn, and remove after:
    /// path and content.
    pub files: Vec<(String, String)>,
    /// JSON settings files under the CLI's home, path relative to it, and
    /// the servers to put there: each entry of each top-level object of the
    /// value replaces the file's entry of that name, and the rest of the
    /// file stays. Written before the turn and kept.
    pub home_files: Vec<(String, serde_json::Value)>,
    /// Servers the CLI cannot take, with the reason.
    pub skipped: Vec<(String, String)>,
}

#[cfg(test)]
mod tests;
