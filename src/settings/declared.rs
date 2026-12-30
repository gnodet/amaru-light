//! What a daemon file still declares besides the bootstrap settings.
//!
//! Runtimes, projects and the policy are kept in the database. Until this
//! release the daemon file could declare them too, as `agents:`, `projects:`
//! and the policy keys. For one release these keys are still read, only to be
//! adopted into the database (`crate::configure::adopt`). After that this
//! module goes, and `DaemonSettings` refuses them like any other unknown key.

use super::{
    AgentSettings, DaemonSettings, GuardInput, GuardOnError, Policy, ProjectSettings, Settings,
    Sources, Span, read_yaml, validate_project_itself,
};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_yaml::{Mapping, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// Said of a key the daemon file may not have.
const HINT: &str = "the daemon file holds only what the daemon needs to start; \
    runtimes, projects and the policy are set on the web page or with `amaru config apply`";

/// The entities a daemon file declares.
#[derive(Clone, Debug, Default)]
pub struct Declared {
    /// Their `instructions` name a file, relative to the daemon file.
    pub runtimes: BTreeMap<String, AgentSettings>,
    /// Their agents may be runtimes, by name.
    pub projects: Vec<ProjectSettings>,
    pub policy: Policy,
}

impl Declared {
    pub fn is_empty(&self) -> bool {
        self.names().is_empty()
    }

    /// Each declared entity, as a person finds it in the file.
    pub fn names(&self) -> Vec<String> {
        let runtimes = self.runtimes.keys().map(|n| format!("agents.{n}"));
        let projects = self.projects.iter().map(|p| format!("project {}", p.repo));
        let policy = self.policy.file_keys().into_iter().map(String::from);
        runtimes.chain(projects).chain(policy).collect()
    }
}

/// The keys as the file writes them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Keys {
    #[serde(default)]
    agents: BTreeMap<String, AgentSettings>,
    #[serde(default)]
    projects: Vec<PathBuf>,
    poll_interval: Option<Span>,
    max_parallel: Option<usize>,
    paused: Option<bool>,
    bot_login: Option<String>,
    #[serde(default)]
    guard: GuardKeys,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct GuardKeys {
    enabled: Option<bool>,
    inputs: Option<Vec<GuardInput>>,
    on_error: Option<GuardOnError>,
    timeout: Option<Span>,
}

impl Keys {
    /// What the keys declare, with the project files read from `dir`.
    fn declared(self, dir: &Path) -> Result<Declared> {
        let projects = self.projects.iter().map(|p| read_yaml(&dir.join(p)));
        Ok(Declared {
            projects: projects.collect::<Result<_>>()?,
            runtimes: self.agents,
            policy: Policy {
                poll_interval: self.poll_interval,
                max_parallel: self.max_parallel,
                paused: self.paused,
                bot_login: self.bot_login,
                // Never a key of the daemon file.
                timezone: None,
                guard_enabled: self.guard.enabled,
                guard_inputs: self.guard.inputs,
                guard_on_error: self.guard.on_error,
                guard_timeout: self.guard.timeout,
            },
        })
    }
}

const KEYS: [&str; 6] = [
    "agents",
    "projects",
    "poll_interval",
    "max_parallel",
    "paused",
    "bot_login",
];
const GUARD_KEYS: [&str; 4] = ["enabled", "inputs", "on_error", "timeout"];

/// Move `keys` out of `from`.
fn take(from: &mut Mapping, keys: &[&str]) -> Mapping {
    keys.iter()
        .filter_map(|k| from.remove(*k).map(|v| (Value::from(*k), v)))
        .collect()
}

/// Whether `value` is a daemon file: it declares runtimes, or has a key only
/// the daemon file has.
pub fn is_daemon_file(value: &Value) -> bool {
    let bootstrap = ["state_dir", "web", "gh", "github_host", "guard", "wanaku"];
    let paths = value
        .get("projects")
        .and_then(Value::as_sequence)
        .is_some_and(|list| list.iter().any(Value::is_string));
    let own = |k: &&str| *k != "projects" && value.get(*k).is_some();
    paths || KEYS.iter().chain(&bootstrap).any(own)
}

/// The bootstrap settings of a daemon file, and the rest it declares.
fn split(text: &str) -> Result<(DaemonSettings, Keys)> {
    let mut all: Value = serde_yaml::from_str(text)?;
    let mut keys = Mapping::new();
    if let Some(map) = all.as_mapping_mut() {
        keys = take(map, &KEYS);
        if let Some(guard) = map.get_mut("guard").and_then(Value::as_mapping_mut) {
            let own = take(guard, &GUARD_KEYS);
            if !own.is_empty() {
                keys.insert("guard".into(), own.into());
            }
        }
    }
    let daemon = if keys.is_empty() {
        // The text itself: its errors name a line. An empty file has no keys.
        serde_yaml::from_str::<Option<DaemonSettings>>(text)
            .context(HINT)?
            .unwrap_or_default()
    } else {
        serde_yaml::from_value(all).context(HINT)?
    };
    Ok((daemon, serde_yaml::from_value(keys.into())?))
}

/// Read and check a daemon file, and the project files it lists.
pub(super) fn read(path: &Path) -> Result<Settings> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let (daemon, keys) = split(&text).with_context(|| format!("invalid {}", path.display()))?;
    // Absolute, as Git runs in other directories than the daemon's.
    let base_dir = std::path::absolute(path)?
        .parent()
        .unwrap_or(Path::new("/"))
        .to_path_buf();
    let declared = keys.declared(&base_dir)?;
    let settings = Settings {
        daemon,
        projects: Vec::new(),
        base_dir,
        sources: Sources {
            file: Some(path.to_path_buf()),
            declared: declared.names(),
            ..Sources::default()
        },
        declared,
    };
    settings.validate_daemon()?;
    settings.validate_declared()?;
    Ok(settings)
}

#[cfg(test)]
impl Settings {
    /// The settings once an empty database took what the file declares, but
    /// with the agents and instructions still as the file names them.
    pub(crate) fn load_declared(path: &Path) -> Result<Self> {
        let file = Self::load(path)?;
        let all = file.compose(&super::Stored {
            runtimes: file.declared.runtimes.clone(),
            projects: file.declared.projects.clone(),
            policy: file.declared.policy.clone(),
        });
        match all.sources.problems.as_slice() {
            [] => Ok(all),
            problems => bail!("{}", problems.join("; ")),
        }
    }
}

impl Settings {
    /// Check what the file declares by itself. Whether the runtimes a project
    /// names are there is for the adoption to say: the database may hold them,
    /// once a person removed them from the file.
    fn validate_declared(&self) -> Result<()> {
        self.declared.policy.validate()?;
        for (name, runtime) in &self.declared.runtimes {
            Self::validate_agent(name, runtime)?;
            if let Some(file) = &runtime.instructions {
                let path = self.base_dir.join(file);
                if !path.is_file() {
                    bail!(
                        "agent '{name}': instructions file {} does not exist",
                        path.display()
                    );
                }
            }
        }
        for project in &self.declared.projects {
            validate_project_itself(project)?;
        }
        Ok(())
    }
}
