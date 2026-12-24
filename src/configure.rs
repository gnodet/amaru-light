//! Changing the settings from the web page: runtimes, projects, the
//! daemon-wide policy and secrets.
//!
//! Each change is checked against the settings as they are now, then
//! stored. The caller rebuilds the services afterwards (`Live::reload`), so
//! the change applies from the next scheduler round and request. Entries
//! the daemon file declares cannot be changed here: the file owns them.

use crate::{
    agents::{AgentKey, InUse},
    db::AgentScope,
    lifecycle::Services,
    scheduler::log,
    settings::{AgentSettings, DriverKind, EndpointSettings, Policy, ProjectSettings, SelfReview},
};
use anyhow::{Result, bail};
use serde::Deserialize;
use std::collections::BTreeMap;

/// The longest secret value accepted, in bytes.
const MAX_SECRET: usize = 16 * 1024;

/// Variables a secret may not set: they would change how every process the
/// daemon starts runs, or the daemon's own access.
const RESERVED: [&str; 9] = [
    "PATH",
    "HOME",
    "USER",
    "SHELL",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "OPENCODE_CONFIG_DIR",
];

/// A runtime as the page sends it: the rest of [`AgentSettings`] keeps the
/// driver's defaults. Values of `env` that are keys belong in secrets.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSpec {
    pub driver: DriverKind,
    /// The executable; the driver's usual one when empty.
    #[serde(default)]
    pub command: String,
    /// Extra arguments the CLI gets on every turn.
    #[serde(default)]
    pub args: Vec<String>,
    /// Left out on a change: the stored variables stay. The page never
    /// sees their values, so it cannot send them back.
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
    /// Left out on a change: the stored steps stay.
    #[serde(default)]
    pub setup: Option<Vec<Vec<String>>>,
    /// The self-hosted endpoint of an OpenCode runtime. Left out on a
    /// change, the stored one stays; `null` removes it.
    #[serde(default, deserialize_with = "present")]
    pub endpoint: Option<Option<Box<EndpointSettings>>>,
}

/// A field that is there, even as `null`: tells a left-out field from a
/// cleared one.
fn present<'de, D, T>(de: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(de).map(Some)
}

impl RuntimeSpec {
    /// Fill what the page left out from the runtime as it is stored.
    #[must_use]
    pub fn over(mut self, stored: &AgentSettings) -> Self {
        self.env.get_or_insert_with(|| stored.env.clone());
        self.setup.get_or_insert_with(|| stored.setup.clone());
        self.endpoint.get_or_insert_with(|| stored.endpoint.clone());
        self
    }

    /// The runtime, with blank items left out.
    pub fn clean(self) -> AgentSettings {
        let command = match self.command.trim() {
            "" => self.driver.cli().name.to_owned(),
            given => given.to_owned(),
        };
        let mut runtime = AgentSettings::bare(self.driver, &command);
        runtime.args = non_blank(self.args);
        runtime.env = self
            .env
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| (k.trim().to_owned(), v))
            .filter(|(k, _)| !k.is_empty())
            .collect();
        runtime.setup = self
            .setup
            .unwrap_or_default()
            .into_iter()
            .map(non_blank)
            .filter(|step| !step.is_empty())
            .collect();
        runtime.endpoint = self.endpoint.flatten();
        runtime
    }
}

fn non_blank(items: Vec<String>) -> Vec<String> {
    items
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 40
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if !ok {
        bail!("a runtime name is lowercase letters, digits, - and _, starting with a letter");
    }
    Ok(())
}

/// Create or change a runtime set on the web page. `create` refuses a name
/// that is taken; otherwise the runtime must exist.
pub fn save_runtime(
    svc: &Services,
    name: &str,
    runtime: &AgentSettings,
    create: bool,
) -> Result<()> {
    check_name(name)?;
    let settings = &svc.settings;
    if settings.sources.runtimes.contains(name) {
        bail!(InUse(format!(
            "the daemon file defines {name}; change it there"
        )));
    }
    let exists = svc.store.runtimes()?.contains_key(name);
    if create && (exists || settings.daemon.agents.contains_key(name)) {
        bail!(InUse(format!("a runtime named {name} exists")));
    }
    if !create && !exists {
        bail!("no runtime {name} was set on the web page");
    }
    settings.validate_agent(name, runtime)?;
    svc.store.save_runtime(name, runtime)?;
    log(&format!("settings: runtime {name} saved from the web page"));
    Ok(())
}

/// The projects and profiles that run on runtime `name`.
fn runtime_users(svc: &Services, name: &str) -> Result<Vec<String>> {
    let projects = svc
        .settings
        .projects
        .iter()
        .filter(|p| p.agents().contains(&name))
        .map(|p| p.repo.clone());
    let profiles = svc
        .store
        .profiles()?
        .into_iter()
        .filter(|p| p.runtime == name)
        .map(|p| format!("profile {}", p.name));
    Ok(projects.chain(profiles).collect())
}

/// Delete a runtime set on the web page that nothing uses.
pub fn delete_runtime(svc: &Services, name: &str) -> Result<()> {
    if svc.settings.sources.runtimes.contains(name) {
        bail!(InUse(format!(
            "the daemon file defines {name}; remove it there"
        )));
    }
    let users = runtime_users(svc, name)?;
    if !users.is_empty() {
        bail!(InUse(format!("{name} is used by {}", users.join(", "))));
    }
    if !svc.store.delete_runtime(name)? {
        bail!("no runtime {name} was set on the web page");
    }
    log(&format!(
        "settings: runtime {name} deleted from the web page"
    ));
    Ok(())
}

/// Create or change a project set on the web page. `create` refuses a
/// repository that is already a project; otherwise it must be one.
///
/// A change of the project's `agent` also drops the agent chosen for the
/// project (`/api/projects/agent`, `amaru default-agent`): that choice wins
/// over `agent`, so keeping it would make the change do nothing.
pub fn save_project(svc: &Services, project: &ProjectSettings, create: bool) -> Result<()> {
    let settings = &svc.settings;
    let repo = &project.repo;
    if settings.sources.file_project(repo) {
        bail!(InUse(format!(
            "the daemon file declares {repo}; change it there"
        )));
    }
    let stored = svc
        .store
        .projects()?
        .into_iter()
        .find(|p| p.repo.eq_ignore_ascii_case(repo));
    if create && (stored.is_some() || settings.project(repo).is_some()) {
        bail!(InUse(format!("{repo} is already a project")));
    }
    if !create && stored.is_none() {
        bail!("{repo} was not set up on the web page");
    }
    settings.validate_project(project)?;
    validate_project_agents(svc, project)?;
    let replaces = replaces_chosen_agent(svc, project)?;
    svc.store.save_project(project)?;
    if replaces {
        svc.store
            .choose_agent(&AgentScope::Project(repo.clone()), None)?;
    }
    log(&format!("settings: project {repo} saved from the web page"));
    Ok(())
}

/// The fallback agent, and its reviewer under an independent review, must
/// be known: a daemon-file runtime, or a profile the store still has.
/// `Settings::validate_project` cannot check a profile itself, since
/// settings cannot read the database; this runs with the store, as
/// `choose_agent` does.
fn validate_project_agents(svc: &Services, project: &ProjectSettings) -> Result<()> {
    let repo = &project.repo;
    let mut names = vec![project.agent.as_str()];
    if project.review.self_review == SelfReview::OtherAgent
        && let Some(reviewer) = project.review.reviewer_agent.as_deref()
    {
        names.push(reviewer);
    }
    for key in names {
        known_agent(svc, repo, key)?;
    }
    Ok(())
}

/// `key` as a runtime the daemon file defines, or a profile whose runtime
/// it still defines; the precise reason otherwise, so a missing profile is
/// not reported the same way as one whose runtime is gone.
fn known_agent(svc: &Services, repo: &str, key: &str) -> Result<()> {
    match AgentKey::parse(key) {
        AgentKey::Runtime(name) if !svc.settings.daemon.agents.contains_key(name) => {
            bail!("{repo}: agent '{key}' is not defined in the daemon file");
        }
        AgentKey::Profile(id) => match svc.store.profile(id)? {
            None => bail!("{repo}: no agent profile '{id}'"),
            Some(p) if !svc.settings.daemon.agents.contains_key(&p.runtime) => bail!(
                "{repo}: agent profile '{id}' runs on '{}', which the daemon file no longer defines",
                p.runtime
            ),
            Some(_) => {}
        },
        AgentKey::Runtime(_) => {}
    }
    Ok(())
}

/// Whether saving `project` drops the agent chosen for it: the save changes
/// the `agent` of a project stored from the web page.
pub fn replaces_chosen_agent(svc: &Services, project: &ProjectSettings) -> Result<bool> {
    Ok(svc
        .store
        .projects()?
        .into_iter()
        .find(|p| p.repo.eq_ignore_ascii_case(&project.repo))
        .is_some_and(|before| before.agent != project.agent))
}

/// Delete a project set on the web page that has no unfinished ticket. Its
/// tickets, workflows and label mappings stay, for when it comes back.
pub fn delete_project(svc: &Services, repo: &str) -> Result<()> {
    if svc.settings.sources.file_project(repo) {
        bail!(InUse(format!(
            "the daemon file declares {repo}; remove it there"
        )));
    }
    let busy = svc
        .store
        .unfinished()?
        .into_iter()
        .filter(|t| t.repo.eq_ignore_ascii_case(repo))
        .count();
    if busy > 0 {
        bail!(InUse(format!(
            "{repo} has {busy} unfinished ticket(s); finish or cancel them first"
        )));
    }
    if !svc.store.delete_project(repo)? {
        bail!("{repo} was not set up on the web page");
    }
    log(&format!(
        "settings: project {repo} deleted from the web page"
    ));
    Ok(())
}

/// Replace the stored policy. Keys the daemon file sets may not be given.
pub fn save_policy(svc: &Services, policy: &Policy) -> Result<()> {
    let owned = &svc.settings.sources.policy;
    let clash: Vec<&str> = policy
        .set_keys()
        .into_iter()
        .filter(|k| owned.contains(*k))
        .collect();
    if !clash.is_empty() {
        bail!("the daemon file sets {}; change it there", clash.join(", "));
    }
    // `Policy::validate` sees one key at a time; 0 also needs the hosts.
    if let Some(n) = policy.max_parallel {
        crate::settings::check_max_parallel(n, svc.settings.daemon.hosts.enabled)?;
    }
    policy.validate()?;
    svc.store.save_policy(policy)?;
    log("settings: policy saved from the web page");
    Ok(())
}

/// Whether `name` can be a secret: an environment variable name that does
/// not change how processes run.
pub fn check_secret_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    if !ok {
        bail!("a secret is named like an environment variable: A-Z, 0-9 and _");
    }
    if RESERVED.contains(&name) || name.starts_with("AMARU_") {
        bail!("{name} cannot be set as a secret");
    }
    Ok(())
}

/// Store a secret: every process the daemon starts gets it as an
/// environment variable, unless the daemon's own environment sets it.
pub fn set_secret(svc: &Services, name: &str, value: &str) -> Result<()> {
    check_secret_name(name)?;
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_SECRET {
        bail!("a secret value is between 1 and {MAX_SECRET} bytes");
    }
    svc.store.set_secret(name, value)?;
    log(&format!("settings: secret {name} set from the web page"));
    Ok(())
}

pub fn delete_secret(svc: &Services, name: &str) -> Result<()> {
    if !svc.store.delete_secret(name)? {
        bail!("no secret {name}");
    }
    log(&format!(
        "settings: secret {name} deleted from the web page"
    ));
    Ok(())
}

#[cfg(test)]
mod tests;
