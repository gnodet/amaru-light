//! Changing the settings from the web page: runtimes, projects, the
//! daemon-wide policy and secrets.
//!
//! Each change is checked against the settings as they are now, then
//! stored. The caller rebuilds the services afterwards (`Live::reload`), so
//! the change applies from the next scheduler round and request.

mod adopt;
mod transfer;

pub use adopt::{adopt, deprecation};
pub use transfer::{Applied, Document, Said, apply, apply_changes, export};

use crate::{
    agents::{AgentKey, InUse},
    db::AgentScope,
    lifecycle::Services,
    scheduler::log,
    settings::{
        AgentSettings, DriverKind, EndpointSettings, ProjectSettings, SelfReview, Settings,
    },
    ticket::Ticket,
};
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{collections::BTreeMap, time::Duration};

/// The longest secret value accepted, in bytes.
const MAX_SECRET: usize = 16 * 1024;

/// Variables a secret may not set: they would change how every process the
/// daemon starts runs, or the daemon's own access.
const RESERVED: [&str; 12] = [
    "PATH",
    "HOME",
    "USER",
    "SHELL",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "OPENCODE_CONFIG_DIR",
    "PI_CODING_AGENT_DIR",
    "KIMI_CODE_HOME",
    "GROK_HOME",
];

/// A runtime as the page sends it: the rest of [`AgentSettings`] (the sign-in
/// and install commands) stays as stored. Values of `env` that are keys belong
/// in secrets.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSpec {
    pub driver: DriverKind,
    /// The executable; the driver's usual one when empty. Left out on a change
    /// that keeps the driver, the stored one stays.
    #[serde(default)]
    pub command: Option<String>,
    /// Extra arguments the CLI gets on every turn. Left out on a change that
    /// keeps the driver, the stored ones stay.
    #[serde(default)]
    pub args: Option<Vec<String>>,
    /// The variables to change: a value sets one, `null` removes it, and the
    /// stored ones it does not name stay. The page never sees their values,
    /// so it cannot send them back.
    #[serde(default)]
    pub env: BTreeMap<String, Option<String>>,
    /// Left out on a change: the stored steps stay.
    #[serde(default)]
    pub setup: Option<Vec<Vec<String>>>,
    /// The self-hosted endpoint of an OpenCode runtime. Left out on a
    /// change, the stored one stays; `null` removes it.
    #[serde(default, deserialize_with = "present")]
    pub endpoint: Option<Option<Box<EndpointSettings>>>,
    /// The resource that becomes the CLI's own instructions, by id. Left out
    /// on a change, the stored one stays; `null` removes it.
    #[serde(default, deserialize_with = "present")]
    pub instructions: Option<Option<String>>,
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
    /// The runtime. What the page left out is as in `stored`, the runtime it
    /// changes; the commands and `args` only while the driver is the same, as
    /// another CLI has others. Lists that are there replace the
    /// stored ones; `env` changes only the variables it names.
    pub fn over(self, stored: Option<&AgentSettings>) -> AgentSettings {
        let mut runtime = kept(self.driver, stored);
        if let Some(command) = self.command {
            runtime.command = match command.trim() {
                "" => self.driver.cli().name.to_owned(),
                given => given.to_owned(),
            };
        }
        if let Some(args) = self.args {
            runtime.args = non_blank(args);
        }
        for (name, value) in self.env {
            match (name.trim(), value) {
                ("", _) => {}
                (name, Some(value)) => drop(runtime.env.insert(name.to_owned(), value)),
                (name, None) => drop(runtime.env.remove(name)),
            }
        }
        if let Some(setup) = self.setup {
            // The arguments as they are: an empty one can have a meaning.
            runtime.setup = setup
                .into_iter()
                .filter(|step| step.iter().any(|arg| !arg.trim().is_empty()))
                .collect();
        }
        if let Some(endpoint) = self.endpoint {
            runtime.endpoint = endpoint;
        }
        if let Some(instructions) = self.instructions {
            runtime.instructions = instructions.filter(|id| !id.trim().is_empty());
        }
        runtime
    }
}

/// What a runtime of `driver` keeps of `stored`, the runtime it was.
fn kept(driver: DriverKind, stored: Option<&AgentSettings>) -> AgentSettings {
    let bare = AgentSettings::bare(driver, driver.cli().name);
    match stored {
        Some(s) if s.driver == driver => s.clone(),
        Some(s) => AgentSettings {
            env: s.env.clone(),
            setup: s.setup.clone(),
            endpoint: s.endpoint.clone(),
            instructions: s.instructions.clone(),
            ..bare
        },
        None => bare,
    }
}

fn non_blank(items: Vec<String>) -> Vec<String> {
    items
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn valid_runtime_name(name: &str) -> Result<()> {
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

/// Create or change a runtime. `create` refuses a name that is taken;
/// otherwise the runtime must exist, and it keeps its name: a daemon file could
/// give it one that a new runtime may not have.
pub fn save_runtime(
    svc: &Services,
    name: &str,
    runtime: &AgentSettings,
    create: bool,
) -> Result<()> {
    if create {
        valid_runtime_name(name)?;
    }
    let exists = svc.store.runtimes()?.contains_key(name);
    if create && exists {
        bail!(InUse(format!("a runtime named {name} exists")));
    }
    if !create && !exists {
        bail!("no runtime {name}");
    }
    Settings::validate_agent(name, runtime)?;
    svc.store.save_runtime(name, runtime)?;
    log(&format!("settings: runtime {name} saved"));
    Ok(())
}

/// The unfinished tickets whose agent runs on `runtime`.
pub fn tickets_on(svc: &Services, runtime: &str) -> Result<Vec<Ticket>> {
    let mut found = Vec::new();
    for t in svc.store.unfinished()? {
        let Some(p) = svc.settings.project(&t.repo) else {
            continue;
        };
        let agent = svc.ticket_agent(p, &t)?;
        // An agent that no longer resolves runs on no runtime.
        if svc
            // The runtime is the same in every place: a host only
            // overrides how it is run, never which one it is.
            .resolve_pinned(&agent, t.session_pin.as_deref(), None)
            .is_ok_and(|r| r.runtime == runtime)
        {
            found.push(t);
        }
    }
    Ok(found)
}

/// The tickets being worked on whose job may still start a turn on `runtime`:
/// as the agent of the ticket or of a step at work, or of a later step or
/// review.
fn jobs_on(svc: &Services, runtime: &str) -> Result<Vec<Ticket>> {
    let mut found = tickets_on(svc, runtime)?;
    found.retain(|t| t.state.needs_slot());
    for t in svc.store.unfinished()? {
        if !t.state.needs_slot() || found.iter().any(|f| f.id == t.id) {
            continue;
        }
        let Some(p) = svc.settings.project(&t.repo) else {
            continue;
        };
        for agent in svc.job_agents(p, &t)? {
            if svc.store.runtime_of(&agent)?.as_deref() == Some(runtime) {
                found.push(t);
                break;
            }
        }
    }
    Ok(found)
}

/// Rename a runtime, and whatever names it. Refused while a ticket is being
/// worked on that may use it: its job goes by the old name until it ends.
pub fn rename_runtime(svc: &Services, from: &str, to: &str) -> Result<()> {
    valid_runtime_name(to)?;
    svc.store.together(|| {
        let busy: Vec<String> = jobs_on(svc, from)?
            .iter()
            .map(|t| format!("#{}", t.id))
            .collect();
        if !busy.is_empty() {
            bail!(InUse(format!(
                "tickets are being worked on with {from}: {}; rename it when they wait or are done",
                busy.join(", ")
            )));
        }
        svc.store.rename_runtime(from, to)
    })?;
    log(&format!("settings: runtime {from} renamed to {to}"));
    Ok(())
}

/// Delete a runtime that nothing uses.
pub fn delete_runtime(svc: &Services, name: &str) -> Result<()> {
    if !svc.store.delete_runtime(name)? {
        bail!("no runtime {name}");
    }
    log(&format!("settings: runtime {name} deleted"));
    Ok(())
}

/// Create or change a project, and limit `accounts` to it (besides the
/// projects each is limited to already), all or nothing. `create` refuses a
/// repository that is already a project; otherwise it must be one. Returns the
/// project as stored: an agent given as a runtime became a profile.
///
/// A change of the project's `agent` also drops the agent chosen for the
/// project (`/api/projects/agent`, `amaru default-agent`): that choice wins
/// over `agent`, so keeping it would make the change do nothing.
pub fn save_project(
    svc: &Services,
    project: &ProjectSettings,
    accounts: &[String],
    create: bool,
) -> Result<ProjectSettings> {
    let repo = &project.repo;
    let store = &svc.store;
    let saved = store.together(|| {
        let stored = store.project(repo)?;
        if create && stored.is_some() {
            bail!(InUse(format!("{repo} is already a project")));
        }
        if !create && stored.is_none() {
            bail!("{repo} is not a project");
        }
        svc.settings.validate_project(project)?;
        validate_project_agents(svc, project)?;
        let project = transfer::over_stored(store, project, stored.as_ref())?;
        let saved = store.save_project(&project)?;
        if stored.is_some_and(|before| before.agent != saved.agent) {
            store.choose_agent(&AgentScope::Project(repo.clone()), None)?;
        }
        for account in accounts {
            let mut projects = store.account_projects(account)?;
            if !projects.iter().any(|p| p.eq_ignore_ascii_case(repo)) {
                projects.push(repo.clone());
                limit_account(svc, account, &projects)?;
            }
        }
        check_project_accounts(svc, &saved)?;
        Ok(saved)
    })?;
    log(&format!("settings: project {repo} saved"));
    Ok(saved)
}

/// Refuse a project whose agents may not run on it with their accounts.
fn check_project_accounts(svc: &Services, project: &ProjectSettings) -> Result<()> {
    match refused_accounts(svc, project)?.first() {
        Some(why) => bail!("{why}"),
        None => Ok(()),
    }
}

/// Why agents of `project` may not run on it with their accounts, each reason
/// once: the agents its tickets get, and `project.agent`, which older sessions
/// use.
fn refused_accounts(svc: &Services, project: &ProjectSettings) -> Result<Vec<String>> {
    let mut refused = Vec::new();
    for key in svc.account_agents(project)? {
        // An agent that is not known is the settings check's to refuse.
        if !svc.knows_agent(&key)? {
            continue;
        }
        if let Some(why) = svc.account_refusal(project, &svc.resolve(&key)?.account)? {
            let why = format!("agent {key} cannot run on {}: {why}", project.repo);
            if !refused.contains(&why) {
                refused.push(why);
            }
        }
    }
    Ok(refused)
}

/// Limit an account, a runtime's default sign-in included, to projects; none
/// opens it to any. Refused while a project's fallback or reviewer agent signs
/// in with it and would lose it.
pub fn limit_account(svc: &Services, id: &str, projects: &[String]) -> Result<()> {
    svc.store.together(|| {
        let lost: Vec<String> = needed_by(svc, id)?
            .into_iter()
            .filter(|(p, _)| {
                if projects.is_empty() {
                    p.own_accounts_only
                } else {
                    !projects.iter().any(|r| r.eq_ignore_ascii_case(&p.repo))
                }
            })
            .map(|(p, why)| format!("{} ({why})", p.repo))
            .collect();
        if !lost.is_empty() {
            bail!(InUse(format!(
                "these projects sign in with this account: {}; change their agent first",
                lost.join(", ")
            )));
        }
        svc.store.set_account_projects(id, projects)
    })
}

/// The projects whose fallback or reviewer agent signs in with account `id`:
/// the agents [`check_project_accounts`] checks on a save, so that limiting an
/// account never leaves a project that cannot be saved. An agent the daemon no
/// longer knows needs no account.
fn needed_by<'a>(svc: &'a Services, id: &str) -> Result<Vec<(&'a ProjectSettings, &'static str)>> {
    let mut found = Vec::new();
    for p in &svc.settings.projects {
        for (i, key) in svc.account_agents(p)?.iter().enumerate() {
            if svc.knows_agent(key)? && svc.resolve(key)?.account == id {
                let role = if i == 0 || *key == p.agent {
                    "fallback agent"
                } else {
                    "reviewer"
                };
                found.push((p, role));
                break;
            }
        }
    }
    Ok(found)
}

/// The fallback agent, its reviewer under an independent review, and those
/// that review pull requests must be known: a runtime, or a profile.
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
    names.extend(project.pr_review.agents.iter().map(String::as_str));
    for key in names {
        known_agent(svc, repo, key)?;
    }
    Ok(())
}

/// `key` as a runtime, or a profile whose runtime is in use; the precise
/// reason otherwise, so a missing profile is not reported the same way as one
/// whose runtime the settings check left out.
fn known_agent(svc: &Services, repo: &str, key: &str) -> Result<()> {
    match AgentKey::parse(key) {
        AgentKey::Runtime(name) if !svc.settings.daemon.agents.contains_key(name) => {
            bail!("{repo}: agent '{key}' is no runtime");
        }
        AgentKey::Profile(id) => match svc.store.profile(id)? {
            None => bail!("{repo}: no agent profile '{id}'"),
            Some(p) if !svc.settings.daemon.agents.contains_key(&p.runtime) => bail!(
                "{repo}: agent profile '{id}' runs on '{}', which is no usable runtime",
                p.runtime
            ),
            Some(_) => {}
        },
        AgentKey::Runtime(_) => {}
    }
    Ok(())
}

/// Delete a project that has no unfinished ticket. Its tickets, workflows and
/// assignment stay, for when it comes back.
pub fn delete_project(svc: &Services, repo: &str) -> Result<()> {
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
        bail!("{repo} is not a project");
    }
    log(&format!("settings: project {repo} deleted"));
    Ok(())
}

/// The shortest `poll_interval` the page takes: each round costs GitHub calls.
const MIN_POLL: Duration = Duration::from_secs(10);

/// Change the stored policy: keys that `changes` does not name stay as they are,
/// and `null` gives one its default again (`Policy::with`).
pub fn save_policy(svc: &Services, changes: Map<String, Value>) -> Result<()> {
    // Together, so that another change made meanwhile is not lost.
    svc.store.together(|| {
        let before = svc.store.policy()?;
        let policy = before.with(changes)?;
        policy.validate()?;
        // Only the daemon file can turn hosts on, so the pair is checked here: a
        // daemon that works on no ticket and has no host would never run anything.
        if policy.max_parallel == Some(0) && !svc.settings.daemon.hosts.enabled {
            bail!("max_parallel is 0 and hosts are off: nothing would run a ticket");
        }
        // One that was stored before, as from the daemon file, may be shorter.
        let polls = policy.poll_interval != before.poll_interval;
        if polls && policy.poll_interval.is_some_and(|i| i.0 < MIN_POLL) {
            bail!("poll_interval must be at least 10s");
        }
        svc.store.save_policy(&policy)
    })?;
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
