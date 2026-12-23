//! Roles, resources, agent profiles and provider accounts.
//!
//! An agent is defined by its role, knowledge, capabilities and
//! responsibilities, not by the CLI or the model that runs it. The daemon
//! file still defines the CLIs, the runtimes; everything here is kept in
//! the database and edited from the web page.
//!
//! - A **role** says what a specialised coding agent owns and how it works.
//! - A **resource** is a skill, a set of agent instructions, a playbook or a
//!   knowledge base. Resources are versioned and shared between roles.
//! - A **profile** makes a role concrete: a runtime, a model, an account and
//!   the resources it may use, some only for one project.
//! - An **account** is one sign-in of a runtime, kept in its own directory so
//!   that two accounts of one provider never see each other's credentials.
//!
//! Projects and tickets name the agent that works on them with an agent key:
//! a runtime's name, as before, or `profile:<id>`.

use crate::{
    mcp::ProfileMcpServer,
    settings::{DriverKind, ReasoningEffort},
};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The prefix of an agent key that names a profile.
pub const PROFILE_PREFIX: &str = "profile:";
/// The prefix of an account id that stands for a runtime's own sign-in.
pub const DEFAULT_ACCOUNT_PREFIX: &str = "default:";
/// The longest name of a role, resource, profile or account.
pub const MAX_NAME: usize = 80;
/// The longest text of a resource version or a role field.
pub const MAX_TEXT: usize = 256 * 1024;

/// A refusal because something still uses the item: the page shows it as
/// a conflict, not as invalid input.
#[derive(Debug)]
pub struct InUse(pub String);

impl std::fmt::Display for InUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InUse {}

/// What a project or a ticket names as its agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentKey<'a> {
    /// A runtime of the daemon file, signed in with its own default account.
    Runtime(&'a str),
    /// A profile, by id.
    Profile(&'a str),
}

impl<'a> AgentKey<'a> {
    pub fn parse(key: &'a str) -> Self {
        key.strip_prefix(PROFILE_PREFIX)
            .map_or(Self::Runtime(key), Self::Profile)
    }
}

/// The key that names a profile.
pub fn profile_key(id: &str) -> String {
    format!("{PROFILE_PREFIX}{id}")
}

/// What files a role lets its agent touch.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FileAccess {
    /// Reads the code and writes nothing: reviews, analyses.
    ReadOnly,
    #[default]
    ReadWrite,
}

/// What commands a role lets its agent run.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CommandAccess {
    None,
    /// The project's build, tests and checks only.
    ProjectChecks,
    #[default]
    Any,
}

/// How a role's work is judged.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Evaluation {
    pub quality: Vec<String>,
    pub deliverables: Vec<String>,
    pub review: Vec<String>,
    pub success: Vec<String>,
}

impl Evaluation {
    const fn lists(&self) -> [(&'static str, &Vec<String>); 4] {
        [
            ("Quality standards", &self.quality),
            ("Expected deliverables", &self.deliverables),
            ("Review criteria", &self.review),
            ("Success conditions", &self.success),
        ]
    }
}

/// Everything an operator writes about a role.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct RoleSpec {
    pub name: String,
    pub description: String,
    pub responsibilities: Vec<String>,
    pub outcomes: Vec<String>,
    pub boundaries: Vec<String>,
    pub instructions: String,
    pub guidelines: String,
    pub principles: String,
    pub capabilities: Vec<String>,
    pub files: FileAccess,
    pub commands: CommandAccess,
    pub constraints: Vec<String>,
    pub approvals: Vec<String>,
    pub evaluation: Evaluation,
}

impl RoleSpec {
    /// Trim every field and check the limits.
    pub fn clean(mut self) -> Result<Self> {
        self.name = name(&self.name, "role")?;
        self.description = text(&self.description, "description")?;
        self.instructions = text(&self.instructions, "instructions")?;
        self.guidelines = text(&self.guidelines, "guidelines")?;
        self.principles = text(&self.principles, "principles")?;
        for list in self.lists_mut() {
            *list = items(list)?;
        }
        Ok(self)
    }

    const fn lists_mut(&mut self) -> [&mut Vec<String>; 10] {
        let e = &mut self.evaluation;
        [
            &mut self.responsibilities,
            &mut self.outcomes,
            &mut self.boundaries,
            &mut self.capabilities,
            &mut self.constraints,
            &mut self.approvals,
            &mut e.quality,
            &mut e.deliverables,
            &mut e.review,
            &mut e.success,
        ]
    }
}

/// A role as stored.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Role {
    pub id: String,
    /// One of the roles Amaru starts with; it can be edited, not deleted.
    pub builtin: bool,
    #[serde(flatten)]
    pub spec: RoleSpec,
    /// The resources the role makes available, by id.
    pub resources: Vec<String>,
    /// The MCP servers the role makes available, by id.
    pub mcp_servers: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// The roles a new database starts with, from the examples of issue #70.
pub const BUILT_IN_ROLES: [(&str, &str); 8] = [
    (
        "Software Architect",
        "Shapes the structure of the system and the decisions behind it.",
    ),
    (
        "Senior Software Engineer",
        "Implements issues end to end, with tests, and owns the pull request.",
    ),
    (
        "Code Reviewer",
        "Reviews changes for correctness, clarity and risk.",
    ),
    (
        "QA Engineer",
        "Designs and runs the tests that show a change works.",
    ),
    (
        "Security Engineer",
        "Finds and fixes security weaknesses in the code and its dependencies.",
    ),
    (
        "Technical Writer",
        "Writes and reviews the documentation that ships with the code.",
    ),
    (
        "DevOps Engineer",
        "Builds and maintains the pipelines, builds and infrastructure code.",
    ),
    (
        "Triage",
        "Judges how much effort a ticket or a change needs, and why, without doing the work.",
    ),
];

/// The kinds of resources.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    /// How to perform one task, such as a code review.
    Skill,
    /// Contextual instructions, as in an AGENTS.md file.
    Instructions,
    /// A procedure for an engineering activity, with steps and outputs.
    Playbook,
    /// Technical or project context, read when relevant.
    Knowledge,
}

impl ResourceKind {
    pub const ALL: [Self; 4] = [
        Self::Skill,
        Self::Instructions,
        Self::Playbook,
        Self::Knowledge,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Instructions => "instructions",
            Self::Playbook => "playbook",
            Self::Knowledge => "knowledge",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == text)
    }

    /// Whether the resource goes into the prompt; the others are files the
    /// agent reads when it needs them.
    pub const fn in_prompt(self) -> bool {
        matches!(self, Self::Instructions | Self::Playbook)
    }
}

/// What an operator writes to create a resource or a new version of it.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ResourceSpec {
    pub kind: Option<ResourceKind>,
    pub name: String,
    pub description: String,
    pub content: String,
    /// Where a knowledge base comes from: a path in the repository or an
    /// `https` address.
    pub source: Option<String>,
    /// What changed in this version.
    pub note: Option<String>,
}

impl ResourceSpec {
    pub fn clean(mut self) -> Result<Self> {
        self.name = name(&self.name, "resource")?;
        self.description = text(&self.description, "description")?;
        self.content = text(&self.content, "content")?;
        self.note = optional(self.note.as_deref(), "note")?;
        self.source = self.source.as_deref().map(source).transpose()?.flatten();
        Ok(self)
    }
}

/// A resource at its current version.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Resource {
    pub id: String,
    pub kind: ResourceKind,
    pub name: String,
    pub description: String,
    pub version: i64,
    pub content: String,
    pub source: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// One saved version of a resource.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ResourceVersion {
    pub version: i64,
    pub content: String,
    pub source: Option<String>,
    pub note: Option<String>,
    pub at: String,
}

/// A resource a profile adds, or a role's resource it turns off.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProfileResource {
    pub resource: String,
    /// Only for this project; `None` for every project.
    #[serde(default)]
    pub project: Option<String>,
    /// Available but not used when false.
    #[serde(default = "yes")]
    pub active: bool,
}

const fn yes() -> bool {
    true
}

/// What an operator writes about a profile.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ProfileSpec {
    pub name: String,
    pub role: String,
    /// A runtime of the daemon file.
    pub runtime: String,
    /// Passed to the CLI as its model; `None` uses the CLI's default.
    pub model: Option<String>,
    /// How hard the model thinks; `None` uses the CLI's default. Each driver
    /// turns it into its own flag, or ignores it when the CLI has none.
    pub reasoning_effort: Option<ReasoningEffort>,
    /// An account id; `None` is the runtime's own sign-in.
    pub account: Option<String>,
    pub resources: Vec<ProfileResource>,
    /// MCP servers the profile adds, or role servers it switches off.
    pub mcp_servers: Vec<ProfileMcpServer>,
}

impl ProfileSpec {
    pub fn clean(mut self) -> Result<Self> {
        self.name = name(&self.name, "profile")?;
        self.role = self.role.trim().to_owned();
        self.runtime = self.runtime.trim().to_owned();
        self.model = self.model.as_deref().map(model).transpose()?.flatten();
        self.account = self
            .account
            .map(|a| a.trim().to_owned())
            .filter(|a| !a.is_empty() && !a.starts_with(DEFAULT_ACCOUNT_PREFIX));
        for r in &mut self.resources {
            r.resource = r.resource.trim().to_owned();
            r.project = r
                .project
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_lowercase);
        }
        for m in &mut self.mcp_servers {
            m.clean();
        }
        Ok(self)
    }
}

/// A profile as stored.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Profile {
    pub id: String,
    /// `profile:<id>`, what projects and tickets store.
    pub key: String,
    pub name: String,
    pub role: String,
    pub runtime: String,
    pub model: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub account: Option<String>,
    pub resources: Vec<ProfileResource>,
    pub mcp_servers: Vec<ProfileMcpServer>,
    pub created_at: String,
    pub updated_at: String,
}

/// How an account signs in.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SignInMethod {
    /// The CLI's own sign-in: a browser or a device code.
    #[default]
    Browser,
    /// An API key, given once to the CLI and kept by it.
    ApiKey,
}

/// What an operator writes about an account.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AccountSpec {
    pub name: String,
    pub driver: DriverKind,
    #[serde(default)]
    pub method: SignInMethod,
}

/// A provider account as stored. It holds no secret: the CLI keeps its
/// credentials in the account's directory.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub driver: DriverKind,
    pub method: SignInMethod,
    pub created_at: String,
}

/// Who makes a driver's CLI, for the page.
pub const fn provider(driver: DriverKind) -> &'static str {
    match driver {
        DriverKind::Claude => "Anthropic",
        DriverKind::Codex => "OpenAI",
        DriverKind::Bob => "IBM",
        DriverKind::OpenCode => "OpenCode",
        DriverKind::Omp => "oh-my-pi",
    }
}

/// The directory that holds an account's credentials and sessions.
pub fn account_dir(state_dir: &Path, id: &str) -> Result<PathBuf> {
    if !is_slug(id) {
        bail!("invalid account id {id:?}");
    }
    Ok(state_dir.join("accounts").join(id))
}

/// The variable that points a CLI at an account's directory.
pub const fn account_variable(driver: DriverKind) -> &'static str {
    match driver {
        DriverKind::Claude => "CLAUDE_CONFIG_DIR",
        DriverKind::Codex => "CODEX_HOME",
        // Bob keeps everything under its home directory; so does OpenCode,
        // whose credentials and config sit under ~/.local and ~/.config.
        DriverKind::Bob | DriverKind::OpenCode => "HOME",
        // omp keeps its settings, credentials (agent.db) and sessions under
        // this directory, so an account is one such directory.
        DriverKind::Omp => "PI_CODING_AGENT_DIR",
    }
}

/// A lower-case id from a name: `Code Reviewer` becomes `code-reviewer`.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    let out: String = out.chars().take(48).collect();
    if out.is_empty() {
        "item".to_owned()
    } else {
        out.trim_end_matches('-').to_owned()
    }
}

/// Whether `id` is a slug: safe in a path and in a key.
pub fn is_slug(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub(crate) fn name(value: &str, what: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        bail!("the {what} needs a name");
    }
    if value.chars().count() > MAX_NAME {
        bail!("the {what} name is longer than {MAX_NAME} characters");
    }
    Ok(value.to_owned())
}

pub(crate) fn text(value: &str, what: &str) -> Result<String> {
    if value.len() > MAX_TEXT {
        bail!("the {what} is larger than 256 KiB");
    }
    Ok(value.trim().to_owned())
}

fn optional(value: Option<&str>, what: &str) -> Result<Option<String>> {
    let Some(value) = value else { return Ok(None) };
    let value = text(value, what)?;
    Ok((!value.is_empty()).then_some(value))
}

fn items(list: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for item in list {
        let item = text(item, "list item")?;
        if !item.is_empty() {
            out.push(item);
        }
    }
    Ok(out)
}

/// A model name, as the CLI takes it after `--model`.
fn model(value: &str) -> Result<Option<String>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let fits = value.len() <= 100
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:/-[]".contains(c));
    if !fits {
        bail!("invalid model {value:?}: use the name the runtime takes, such as sonnet");
    }
    Ok(Some(value.to_owned()))
}

/// A knowledge source: a relative path inside the repository, or https.
fn source(value: &str) -> Result<Option<String>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.starts_with("https://") {
        return Ok(Some(value.to_owned()));
    }
    let path = Path::new(value);
    let inside = path.is_relative()
        && !value.contains(':')
        && path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    if !inside {
        bail!("the source {value:?} must be a path inside the repository or an https address");
    }
    Ok(Some(value.to_owned()))
}

/// The resources a profile uses in `repo`: the role's, less those the
/// profile turns off there, and those the profile adds there.
pub fn active_resources(role: &[String], profile: &[ProfileResource], repo: &str) -> Vec<String> {
    let repo = repo.to_lowercase();
    let here: Vec<&ProfileResource> = profile
        .iter()
        .filter(|r| r.project.as_deref().is_none_or(|p| p == repo))
        .collect();
    let off = |id: &str| here.iter().any(|r| r.resource == id && !r.active);
    let mut out: Vec<String> = role.iter().filter(|id| !off(id)).cloned().collect();
    for r in here.iter().filter(|r| r.active) {
        if !out.contains(&r.resource) && !off(&r.resource) {
            out.push(r.resource.clone());
        }
    }
    out
}

/// The role, as the agent reads it in its first prompt.
pub fn role_prompt(spec: &RoleSpec) -> String {
    let mut out = format!("## Your role: {}\n", spec.name);
    if !spec.description.is_empty() {
        out.push_str(&format!("\n{}\n", spec.description));
    }
    let lists = [
        ("Responsibilities", &spec.responsibilities),
        ("Expected outcomes", &spec.outcomes),
        ("Decision boundaries", &spec.boundaries),
        ("Capabilities", &spec.capabilities),
        ("Constraints", &spec.constraints),
        ("Ask for approval before", &spec.approvals),
    ];
    for (title, list) in lists.into_iter().chain(spec.evaluation.lists()) {
        push_list(&mut out, title, list);
    }
    for (title, body) in [
        ("Instructions", &spec.instructions),
        ("Behavioral guidelines", &spec.guidelines),
        ("Engineering principles", &spec.principles),
    ] {
        if !body.is_empty() {
            out.push_str(&format!("\n### {title}\n\n{body}\n"));
        }
    }
    out.push_str(&format!("\n{}\n", access_line(spec)));
    out
}

fn push_list(out: &mut String, title: &str, list: &[String]) {
    if list.is_empty() {
        return;
    }
    out.push_str(&format!("\n### {title}\n\n"));
    for item in list {
        out.push_str(&format!("- {item}\n"));
    }
}

fn access_line(spec: &RoleSpec) -> String {
    let files = match spec.files {
        FileAccess::ReadOnly => "Read the code but change no file.",
        FileAccess::ReadWrite => "You may change the files your work needs.",
    };
    let commands = match spec.commands {
        CommandAccess::None => "Run no commands.",
        CommandAccess::ProjectChecks => "Run only the project's build, tests and checks.",
        CommandAccess::Any => "You may run the commands your work needs.",
    };
    format!("Permissions: {files} {commands}")
}

#[cfg(test)]
mod tests;
