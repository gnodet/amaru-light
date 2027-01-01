//! The settings the database owns: runtimes, projects, the policy, the setup
//! state and the secrets. See `crate::settings::Stored`.
//!
//! A runtime and a project have an id and a column per setting, so that what
//! refers to them does so by foreign key. They are written and read back
//! through the JSON shape of their settings structs, so the types, defaults
//! and checks are those of the YAML files. Secrets are environment variables
//! set on the web page: their values never leave the daemon through the API.

use super::{Store, agents::names, now};
use crate::{
    agents::{AgentKey, InUse, PROFILE_PREFIX, ResourceKind, ResourceSpec, profile_key},
    settings::{AgentSettings, Policy, ProjectSettings, Stored},
};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params, types::Value as Sql};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const POLICY: &str = "policy";
const SETUP: &str = "setup";
const ADOPTED: &str = "adopted";

/// How a column holds a setting.
#[derive(Clone, Copy)]
enum Kind {
    Text,
    Number,
    Flag,
    Json,
}

type Columns = [(&'static str, Kind)];

const RUNTIME: &Columns = &[
    ("driver", Kind::Text),
    ("command", Kind::Text),
    ("args", Kind::Json),
    ("env", Kind::Json),
    ("login", Kind::Json),
    ("login_with_key", Kind::Json),
    ("login_status", Kind::Json),
    ("logout", Kind::Json),
    ("setup", Kind::Json),
    ("install", Kind::Json),
    ("uninstall", Kind::Json),
    ("endpoint", Kind::Json),
    ("instructions", Kind::Text),
];

/// `agent` and `reviewer` hold the ids of profiles.
const PROJECT: &Columns = &[
    ("agent", Kind::Text),
    ("reviewer", Kind::Text),
    ("base_branch", Kind::Text),
    ("fork", Kind::Text),
    ("branch_prefix", Kind::Text),
    ("delete_merged_branches", Kind::Flag),
    ("jira", Kind::Json),
    ("tickets_from", Kind::Text),
    ("tickets_work", Kind::Text),
    ("intake", Kind::Json),
    ("step_timeout", Kind::Text),
    ("idle_timeout", Kind::Text),
    ("own_accounts_only", Kind::Flag),
    ("checks", Kind::Json),
    ("max_fix_rounds", Kind::Number),
    ("review", Kind::Json),
    ("workspace", Kind::Json),
    ("plan", Kind::Text),
    ("effort", Kind::Json),
    ("pr_review", Kind::Json),
    ("attribution", Kind::Json),
    ("backport", Kind::Json),
];

/// A setting as its column holds it.
fn to_sql(kind: Kind, value: Option<Value>) -> Result<Sql> {
    Ok(match (kind, value) {
        (_, None | Some(Value::Null)) => Sql::Null,
        (Kind::Json, Some(value)) => Sql::Text(value.to_string()),
        (Kind::Text, Some(Value::String(text))) => Sql::Text(text),
        (Kind::Flag, Some(Value::Bool(on))) => Sql::Integer(on.into()),
        (Kind::Number, Some(Value::Number(n))) => {
            Sql::Integer(n.as_i64().context("a number out of range")?)
        }
        (_, Some(other)) => bail!("a column cannot hold {other}"),
    })
}

/// The settings of a row that selects `columns`, from its second column on. A
/// column without a value leaves its setting out, for the type's default.
fn from_row(row: &Row<'_>, columns: &Columns) -> Result<Map<String, Value>> {
    let mut out = Map::new();
    for (i, (name, kind)) in columns.iter().enumerate() {
        let value = match (kind, row.get::<_, Sql>(i + 1)?) {
            (_, Sql::Null) => continue,
            (Kind::Json, Sql::Text(text)) => serde_json::from_str(&text)
                .with_context(|| format!("corrupt {name} in a settings row"))?,
            (Kind::Text, Sql::Text(text)) => text.into(),
            (Kind::Flag, Sql::Integer(n)) => (n != 0).into(),
            (Kind::Number, Sql::Integer(n)) => n.into(),
            (_, other) => bail!("corrupt {name} in a settings row: {other:?}"),
        };
        out.insert((*name).to_owned(), value);
    }
    Ok(out)
}

/// The settings of each row, by the row's key.
type Rows = Vec<(String, Map<String, Value>)>;

/// Every defined row of `table`, by its `key` column.
fn select(c: &Connection, table: &str, key: &str, columns: &Columns) -> Result<Rows> {
    let list: Vec<&str> = columns.iter().map(|(name, _)| *name).collect();
    let mut stmt = c.prepare(&format!(
        "SELECT {key}, {} FROM {table} WHERE defined ORDER BY {key}",
        list.join(", ")
    ))?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push((row.get(0)?, from_row(row, columns)?));
    }
    Ok(out)
}

/// Create the row `name`, or fill it: its id stays, and so does all that
/// refers to it.
fn upsert(
    c: &Connection,
    (table, key): (&str, &str),
    name: &str,
    columns: &Columns,
    mut settings: Map<String, Value>,
) -> Result<()> {
    let list: Vec<&str> = columns.iter().map(|(name, _)| *name).collect();
    let mut values = vec![Sql::Text(name.to_owned()), Sql::Text(now())];
    for (name, kind) in columns {
        values.push(to_sql(*kind, settings.remove(*name)).with_context(|| (*name).to_owned())?);
    }
    let marks: Vec<String> = (3..values.len() + 1).map(|n| format!("?{n}")).collect();
    let set: Vec<String> = list
        .iter()
        .map(|name| format!("{name} = excluded.{name}"))
        .collect();
    c.execute(
        &format!(
            "INSERT INTO {table} ({key}, created_at, updated_at, {}) VALUES (?1, ?2, ?2, {})
             ON CONFLICT ({key}) DO UPDATE SET {key} = ?1, defined = 1, updated_at = ?2, {}",
            list.join(", "),
            marks.join(", "),
            set.join(", ")
        ),
        rusqlite::params_from_iter(values),
    )?;
    Ok(())
}

fn object<T: Serialize>(value: &T) -> Result<Map<String, Value>> {
    match serde_json::to_value(value)? {
        Value::Object(map) => Ok(map),
        other => bail!("not settings: {other}"),
    }
}

/// Delete the row `name`, or, while an account is limited to it, keep the bare
/// name: the account would be open to every project without the row, and the
/// limit holds again when the runtime or the project comes back.
fn remove(
    c: &Connection,
    (table, key, reference): (&str, &str, &str),
    name: &str,
    columns: &Columns,
) -> Result<bool> {
    let limits = format!(
        "EXISTS (SELECT 1 FROM account_projects a WHERE a.{reference} = {table}.id)
         AND {key} = ?1 AND defined"
    );
    let clear: Vec<String> = columns.iter().map(|(n, _)| format!("{n} = NULL")).collect();
    let kept = c.execute(
        &format!(
            "UPDATE {table} SET defined = 0, {} WHERE {limits}",
            clear.join(", ")
        ),
        [name],
    )?;
    let gone = c.execute(
        &format!("DELETE FROM {table} WHERE {key} = ?1 AND defined"),
        [name],
    )?;
    Ok(kept + gone > 0)
}

/// Where the time since when a repository reviews pull requests is kept.
fn reviews_since_key(repo: &str) -> String {
    format!("reviews_since:{}", repo.to_lowercase())
}

/// Where the time since when a repository takes backports is kept.
fn backports_since_key(repo: &str) -> String {
    format!("backports_since:{}", repo.to_lowercase())
}

/// What the daemon did about the failed builds of one workflow of a project.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct BrokenBuild {
    /// The last ticket about it, until the workflow passes again.
    #[serde(default)]
    pub ticket: Option<i64>,
    /// The newest run that ended while that ticket, or the issue it opened, was
    /// open: neither it nor an older one gets another ticket.
    #[serde(default)]
    pub covered: u64,
}

/// [`BrokenBuild`]s by the id of their workflow.
pub type BrokenBuilds = std::collections::BTreeMap<u64, BrokenBuild>;

/// Where the [`BrokenBuilds`] of a repository are kept.
fn broken_builds_key(repo: &str) -> String {
    format!("broken_builds:{}", repo.to_lowercase())
}

/// Where the id of the installation is kept.
const INSTALLATION: &str = "installation";

/// Where the usage limit of a login is kept.
const USAGE_LIMIT: &str = "usage_limit:";

/// A login that has no usage left, and until when no turn starts on it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct UsageLimit {
    /// The login (`Resolved::login`): several runtimes can share one.
    pub account: String,
    /// What the page calls the account whose turn hit the limit. For
    /// anything else, use [`logged_name`](Self::logged_name).
    pub name: String,
    /// What the CLI said.
    pub message: String,
    pub hit_at: DateTime<Utc>,
    /// When the CLI said it resets; none when it did not say.
    pub resets_at: Option<DateTime<Utc>>,
    /// When turns start again: the reset, or when to try without one.
    pub until: DateTime<Utc>,
}

impl UsageLimit {
    pub fn holds(&self) -> bool {
        Utc::now() < self.until
    }

    /// The account's name for the log and events, where no email belongs.
    pub fn logged_name(&self) -> String {
        amaru_support::without_emails(&self.name)
    }

    /// What the CLI said, for a message that gives the reset itself. A reset
    /// that could not be read stays: nothing else tells it.
    pub fn message_without_reset(&self) -> String {
        match self.resets_at {
            Some(_) => crate::agent::without_reset(&self.message),
            None => self.message.clone(),
        }
    }
}

/// Whether the web page shows the setting `key`.
pub(super) fn on_page(key: &str) -> bool {
    key == POLICY || key == SETUP || key.starts_with(USAGE_LIMIT)
}

/// Whether the first setup was finished, or skipped.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct SetupState {
    /// When the setup was finished; not set while it is still to do.
    #[serde(default)]
    pub completed_at: Option<String>,
    /// `finished` or `skipped`.
    #[serde(default)]
    pub how: Option<String>,
}

/// What was taken from the daemon file so far, each once: what a person
/// deletes afterwards does not come back at the next start.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Adopted {
    pub runtimes: BTreeSet<String>,
    /// In lowercase.
    pub projects: BTreeSet<String>,
    pub policy: BTreeSet<String>,
}

/// A secret without its value.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SecretInfo {
    pub name: String,
    pub set_at: String,
}

fn decode<T: DeserializeOwned>(what: &str, text: &str) -> Result<T> {
    serde_json::from_str(text).with_context(|| format!("corrupt {what} row"))
}

/// Say what uses a runtime: how many of each, and which. `None` for nothing.
fn used_by(projects: &[String], profiles: &[String]) -> Option<String> {
    let count = |n: usize, what: &str| match n {
        0 => None,
        1 => Some(format!("1 {what}")),
        n => Some(format!("{n} {what}s")),
    };
    let counts: Vec<String> = [
        count(projects.len(), "project"),
        count(profiles.len(), "profile"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let profiles = profiles.iter().map(|id| profile_key(id));
    let users: Vec<String> = projects.iter().cloned().chain(profiles).collect();
    (!counts.is_empty()).then(|| format!("used by {}: {}", counts.join(" and "), users.join(", ")))
}

/// Name the runtime `to` in every agent of `project` that names `from`.
fn rename_agents(project: &mut ProjectSettings, from: &str, to: &str) {
    let effort = &mut project.effort;
    let maps = [
        &mut effort.agents.plan,
        &mut effort.agents.implement,
        &mut effort.agents.review,
    ];
    let agents = maps.into_iter().flat_map(BTreeMap::values_mut);
    let agents = agents.chain(&mut effort.triage);
    for agent in agents.chain(&mut project.pr_review.agents) {
        if agent == from {
            to.clone_into(agent);
        }
    }
}

// Runtimes.
impl Store {
    /// Everything the database holds of the settings.
    pub fn stored(&self) -> Result<Stored> {
        Ok(Stored {
            runtimes: self.runtimes()?,
            projects: self.projects()?,
            policy: self.policy()?,
        })
    }

    pub fn runtimes(&self) -> Result<BTreeMap<String, AgentSettings>> {
        self.with(|c| {
            select(c, "runtimes", "name", RUNTIME)?
                .into_iter()
                .map(|(name, data)| {
                    let runtime = serde_json::from_value(data.into())
                        .with_context(|| format!("corrupt runtime {name}"))?;
                    Ok((name, runtime))
                })
                .collect()
        })
    }

    /// Create or replace a runtime.
    pub fn save_runtime(&self, name: &str, runtime: &AgentSettings) -> Result<()> {
        self.write(|c| {
            if let Some(id) = &runtime.instructions {
                let kind = self.resource(id)?.map(|r| r.kind);
                if kind != Some(ResourceKind::Instructions) {
                    bail!("runtime {name}: no instructions resource {id}");
                }
            }
            upsert(c, ("runtimes", "name"), name, RUNTIME, object(runtime)?)
        })
    }

    /// The text that becomes the CLI's own instructions, if the runtime has any.
    pub fn instructions(&self, runtime: &AgentSettings) -> Result<Option<String>> {
        let Some(id) = &runtime.instructions else {
            return Ok(None);
        };
        let found = self.resource(id)?;
        Ok(Some(
            found.with_context(|| format!("no resource {id}"))?.content,
        ))
    }

    /// The resource that holds the instructions `text`, made when there is none.
    pub fn instructions_resource(&self, name: &str, text: &str) -> Result<String> {
        let spec = ResourceSpec {
            kind: Some(ResourceKind::Instructions),
            name: name.to_owned(),
            content: text.to_owned(),
            ..ResourceSpec::default()
        }
        .clean()?;
        let known = self.resources(Some(ResourceKind::Instructions))?;
        if let Some(same) = known.into_iter().find(|r| r.content == spec.content) {
            return Ok(same.id);
        }
        Ok(self.create_resource(&spec)?.id)
    }

    /// Why runtime `name` cannot go: the projects and profiles that use it.
    pub fn runtime_users(&self, name: &str) -> Result<Option<String>> {
        let profiles = self.with(|c| {
            names(
                c,
                "SELECT p.id FROM profiles p JOIN runtimes r ON r.id = p.runtime_id
                 WHERE r.name = ?1 ORDER BY p.name",
                name,
            )
        })?;
        let runs_here = |key: &str| match AgentKey::parse(key) {
            AgentKey::Runtime(n) => n == name,
            AgentKey::Profile(id) => profiles.iter().any(|p| p == id),
        };
        let projects: Vec<String> = self
            .projects()?
            .into_iter()
            .filter(|p| p.agents().into_iter().any(runs_here))
            .map(|p| p.repo)
            .collect();
        Ok(used_by(&projects, &profiles))
    }

    /// Delete a runtime that nothing uses; false when there was none.
    pub fn delete_runtime(&self, name: &str) -> Result<bool> {
        self.write(|c| {
            if let Some(users) = self.runtime_users(name)? {
                bail!(InUse(format!("{name} is {users}")));
            }
            remove(c, ("runtimes", "name", "runtime_id"), name, RUNTIME)
        })
    }

    /// Rename a runtime. What refers to it by id follows; the agents that JSON
    /// names (a project's effort and reviewers, workflow steps, the sessions of
    /// unfinished tickets) are renamed with it. The caller checks that no
    /// ticket works on it now.
    pub fn rename_runtime(&self, from: &str, to: &str) -> Result<()> {
        self.write(|c| {
            let taken = "SELECT 1 FROM runtimes WHERE name = ?1";
            if c.query_row(taken, [to], |_| Ok(())).optional()?.is_some() {
                bail!(InUse(format!("a runtime named {to} exists, or existed")));
            }
            let changed = c.execute(
                "UPDATE runtimes SET name = ?2, updated_at = ?3 WHERE name = ?1 AND defined",
                params![from, to, now()],
            )?;
            super::agents::found(changed, "runtime", from)?;
            for mut project in self.projects()? {
                rename_agents(&mut project, from, to);
                self.save_project(&project)?;
            }
            c.execute(
                "UPDATE session_costs SET runtime = ?2 WHERE runtime = ?1",
                [from, to],
            )?;
            rename_in_tickets(c, from, to)?;
            rename_in_graphs(c, from, to)
        })
    }
}

/// The tickets' sessions stay on the runtime under its new name.
fn rename_in_tickets(c: &Connection, from: &str, to: &str) -> Result<()> {
    for path in ["$.session_agent", "$.session_pin.runtime"] {
        c.execute(
            "UPDATE tickets SET data = json_set(data, ?3, ?2), version = version + 1
             WHERE json_extract(data, ?3) = ?1",
            params![from, to, path],
        )?;
    }
    Ok(())
}

fn rename_in_graphs(c: &Connection, from: &str, to: &str) -> Result<()> {
    let rows: Vec<(i64, String)> = c
        .prepare("SELECT rowid, graph FROM workflow_versions WHERE instr(graph, ?1) > 0")?
        .query_map([from], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, graph) in rows {
        let mut graph: Value = decode("workflow graph", &graph)?;
        let nodes = graph.get_mut("nodes").and_then(Value::as_array_mut);
        for agent in nodes
            .into_iter()
            .flatten()
            .filter_map(|n| n.get_mut("agent"))
        {
            if agent == from {
                *agent = to.into();
            }
        }
        c.execute(
            "UPDATE workflow_versions SET graph = ?2 WHERE rowid = ?1",
            params![id, graph.to_string()],
        )?;
    }
    Ok(())
}

// Projects.
impl Store {
    pub fn projects(&self) -> Result<Vec<ProjectSettings>> {
        self.with(|c| {
            select(c, "projects", "repo", PROJECT)?
                .into_iter()
                .map(|(repo, data)| {
                    project_of(&repo, data).with_context(|| format!("corrupt project {repo}"))
                })
                .collect()
        })
    }

    pub fn project(&self, repo: &str) -> Result<Option<ProjectSettings>> {
        let all = self.projects()?;
        Ok(all.into_iter().find(|p| p.repo.eq_ignore_ascii_case(repo)))
    }

    /// Create or replace a project, by its repository. Where its agent or its
    /// reviewer is a runtime's name, it gets that runtime's plain profile, made
    /// when there is none. Returns the project as saved.
    pub fn save_project(&self, project: &ProjectSettings) -> Result<ProjectSettings> {
        self.write(|c| {
            let mut saved = project.clone();
            saved.agent = own_profile(c, &project.agent, super::agents::ENGINEER)?;
            saved.review.reviewer_agent = match &project.review.reviewer_agent {
                Some(same) if *same == project.agent => Some(saved.agent.clone()),
                Some(key) => Some(own_profile(c, key, super::agents::REVIEWER)?),
                None => None,
            };
            let mut data = object(&saved)?;
            data.insert("agent".into(), bare(&saved.agent).into());
            let reviewer = saved.review.reviewer_agent.as_deref().map(bare);
            data.insert("reviewer".into(), reviewer.into());
            if let Some(review) = data.get_mut("review").and_then(Value::as_object_mut) {
                review.remove("reviewer_agent");
            }
            upsert(c, ("projects", "repo"), &saved.repo, PROJECT, data)?;
            Ok(saved)
        })
    }

    /// Delete a project's settings; false when there were none. Its tickets,
    /// workflows, mappings and the accounts limited to it stay.
    pub fn delete_project(&self, repo: &str) -> Result<bool> {
        self.write(|c| remove(c, ("projects", "repo", "project_id"), repo, PROJECT))
    }

    /// The runtime the agent `key` runs on, when it is there.
    pub fn runtime_of(&self, key: &str) -> Result<Option<String>> {
        let name = match AgentKey::parse(key) {
            AgentKey::Runtime(name) => name.to_owned(),
            AgentKey::Profile(id) => match self.profile(id)? {
                Some(p) => p.runtime,
                None => return Ok(None),
            },
        };
        Ok(self.runtimes()?.contains_key(&name).then_some(name))
    }
}

/// A profile's key without its prefix: its id.
fn bare(key: &str) -> &str {
    key.strip_prefix(PROFILE_PREFIX).unwrap_or(key)
}

fn project_of(repo: &str, mut data: Map<String, Value>) -> Result<ProjectSettings> {
    let mut key = |column: &str| {
        let id = data.remove(column)?;
        id.as_str().map(profile_key)
    };
    let (agent, reviewer) = (key("agent"), key("reviewer"));
    data.insert("repo".into(), repo.into());
    // Without one the settings check asks for it.
    data.insert("agent".into(), agent.unwrap_or_default().into());
    let mut project: ProjectSettings = serde_json::from_value(data.into())?;
    project.review.reviewer_agent = reviewer;
    Ok(project)
}

#[cfg(test)]
impl Store {
    /// The runtime `claude`, for tests of what runs on one.
    pub(crate) fn add_claude(&self) {
        let claude = AgentSettings::bare(crate::settings::DriverKind::Claude, "claude");
        self.save_runtime("claude", &claude).unwrap();
    }
}

/// `key` as the key of a profile that exists: the one it names, or the plain
/// profile of the runtime it names, in `role`.
fn own_profile(c: &Connection, key: &str, role: &str) -> Result<String> {
    match AgentKey::parse(key) {
        AgentKey::Profile(id) => {
            let known = "SELECT 1 FROM profiles WHERE id = ?1";
            let known = c.query_row(known, [id], |_| Ok(())).optional()?;
            known.with_context(|| format!("no agent profile '{id}'"))?;
            Ok(key.to_owned())
        }
        AgentKey::Runtime(name) => match super::agents::plain_profile(c, name, role)? {
            Some(found) => Ok(found),
            None => super::agents::make_plain_profile(c, name, role),
        },
    }
}

// The policy, the setup state and what was adopted.
impl Store {
    fn setting<T: DeserializeOwned + Default>(&self, key: &str) -> Result<T> {
        let text: Option<String> = self.with(|c| {
            Ok(
                c.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                    r.get(0)
                })
                .optional()?,
            )
        })?;
        text.map_or_else(|| Ok(T::default()), |t| decode(key, &t))
    }

    fn set_setting<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let text = serde_json::to_string(value)?;
        self.with(|c| {
            c.execute(
                "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT (key) DO UPDATE SET value = ?2, updated_at = ?3",
                params![key, text, now()],
            )?;
            Ok(())
        })
    }

    pub fn policy(&self) -> Result<Policy> {
        self.setting(POLICY)
    }

    pub fn save_policy(&self, policy: &Policy) -> Result<()> {
        self.set_setting(POLICY, policy)
    }

    pub fn adopted(&self) -> Result<Adopted> {
        self.setting(ADOPTED)
    }

    pub fn save_adopted(&self, adopted: &Adopted) -> Result<()> {
        self.set_setting(ADOPTED, adopted)
    }

    /// Since when `repo` reviews every pull request people open: older ones
    /// are not taken. `None` when it does not.
    pub fn reviews_since(&self, repo: &str) -> Result<Option<String>> {
        self.setting(&reviews_since_key(repo))
    }

    pub fn set_reviews_since(&self, repo: &str, since: Option<&str>) -> Result<()> {
        self.set_setting(&reviews_since_key(repo), &since)
    }

    /// Since when `repo` takes the merged pull requests with a backport label:
    /// those that merged before are not taken. `None` when it does not.
    pub fn backports_since(&self, repo: &str) -> Result<Option<String>> {
        self.setting(&backports_since_key(repo))
    }

    pub fn set_backports_since(&self, repo: &str, since: Option<&str>) -> Result<()> {
        self.set_setting(&backports_since_key(repo), &since)
    }

    pub fn broken_builds(&self, repo: &str) -> Result<BrokenBuilds> {
        self.setting(&broken_builds_key(repo))
    }

    pub fn save_broken_builds(&self, repo: &str, builds: &BrokenBuilds) -> Result<()> {
        self.set_setting(&broken_builds_key(repo), builds)
    }

    /// The id of this installation, which tells its claims from those of
    /// other installations that share a repository (`intake.shared_claims`):
    /// made the first time it is asked for, then kept.
    pub fn installation_id(&self) -> Result<String> {
        if let Some(id) = self.setting::<Option<String>>(INSTALLATION)? {
            return Ok(id);
        }
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes)
            .map_err(|e| anyhow::anyhow!("no randomness for the installation id: {e}"))?;
        let made: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let text = serde_json::to_string(&made)?;
        // Two callers at once keep the first id.
        self.with(|c| {
            c.execute(
                "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT (key) DO NOTHING",
                params![INSTALLATION, text, now()],
            )?;
            Ok(())
        })?;
        self.setting::<Option<String>>(INSTALLATION)?
            .context("the installation id was not kept")
    }

    /// The usage limit recorded for `login`, also when it is over.
    pub fn usage_limit(&self, login: &str) -> Result<Option<UsageLimit>> {
        self.setting(&format!("{USAGE_LIMIT}{login}"))
    }

    /// Every recorded usage limit, also those that are over.
    pub fn usage_limits(&self) -> Result<Vec<UsageLimit>> {
        self.with(|c| {
            let mut stmt =
                c.prepare("SELECT value FROM settings WHERE key GLOB ?1 || '*' ORDER BY key")?;
            let rows = stmt.query_map([USAGE_LIMIT], |r| r.get::<_, String>(0))?;
            rows.map(|value| decode("usage limit", &value?)).collect()
        })
    }

    pub fn save_usage_limit(&self, limit: &UsageLimit) -> Result<()> {
        self.set_setting(&format!("{USAGE_LIMIT}{}", limit.account), limit)
    }

    /// Forget the limit of `login`; false when there was none.
    pub fn clear_usage_limit(&self, login: &str) -> Result<bool> {
        let key = format!("{USAGE_LIMIT}{login}");
        self.with(|c| Ok(c.execute("DELETE FROM settings WHERE key = ?1", [key])? > 0))
    }

    pub fn setup_state(&self) -> Result<SetupState> {
        self.setting(SETUP)
    }

    /// Mark the setup as done, `how` being `finished` or `skipped`, unless
    /// it already is. Returns the state as it is now.
    pub fn complete_setup(&self, how: &str) -> Result<SetupState> {
        let current = self.setup_state()?;
        if current.completed_at.is_some() {
            return Ok(current);
        }
        let done = SetupState {
            completed_at: Some(now()),
            how: Some(how.to_owned()),
        };
        self.set_setting(SETUP, &done)?;
        Ok(done)
    }

    /// The secrets' names and when each was set.
    pub fn secrets(&self) -> Result<Vec<SecretInfo>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT name, set_at FROM secrets ORDER BY name")?;
            let rows = stmt.query_map([], |r| {
                Ok(SecretInfo {
                    name: r.get(0)?,
                    set_at: r.get(1)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// The secrets with their values, for the processes the daemon starts.
    pub fn secret_values(&self) -> Result<BTreeMap<String, String>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT name, value FROM secrets")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<BTreeMap<_, _>>>()?)
        })
    }

    pub fn set_secret(&self, name: &str, value: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO secrets (name, value, set_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT (name) DO UPDATE SET value = ?2, set_at = ?3",
                params![name, value, now()],
            )?;
            Ok(())
        })
    }

    /// Delete a secret; false when there was none.
    pub fn delete_secret(&self, name: &str) -> Result<bool> {
        self.with(|c| Ok(c.execute("DELETE FROM secrets WHERE name = ?1", [name])? > 0))
    }
}

#[cfg(test)]
mod tests;
