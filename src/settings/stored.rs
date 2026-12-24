//! Settings kept in the database, next to the daemon file.
//!
//! Each runtime, project and policy key has one owner. What the daemon file
//! declares is owned by the file: the web page shows it and cannot change it.
//! Everything else is created and changed on the web page and stored in the
//! database. The two are never merged field by field; a stored entry with
//! the name of a file entry is left out, and the reason is kept in
//! [`Sources::problems`].

use super::{
    AgentSettings, DaemonSettings, GuardInput, GuardOnError, MAX_PARALLEL, ProjectSettings,
    Settings, Span,
};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

/// Where the settings came from.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Sources {
    /// The daemon file, when there is one.
    pub file: Option<PathBuf>,
    /// The projects the file declares, as lowercase `owner/name`.
    pub projects: BTreeSet<String>,
    /// The runtimes the file declares.
    pub runtimes: BTreeSet<String>,
    /// The policy keys the file sets (see [`Policy::KEYS`]).
    pub policy: BTreeSet<String>,
    /// The environment variables that replaced a value of the file.
    pub overridden: Vec<String>,
    /// Stored entries that were left out, and why.
    pub problems: Vec<String>,
}

impl Sources {
    pub(super) fn of_file(
        path: &Path,
        text: &str,
        daemon: &DaemonSettings,
        projects: &[ProjectSettings],
    ) -> Self {
        Self {
            file: Some(path.to_path_buf()),
            projects: projects.iter().map(|p| p.repo.to_lowercase()).collect(),
            runtimes: daemon.agents.keys().cloned().collect(),
            policy: Policy::keys_in(text),
            ..Self::default()
        }
    }

    /// Whether the daemon file declares the project `repo`.
    pub fn file_project(&self, repo: &str) -> bool {
        self.projects.contains(&repo.to_lowercase())
    }
}

/// The daemon-wide behaviour that can be changed on the web page, for the
/// keys the daemon file does not set. Unset keys keep their defaults.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval: Option<Span>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_login: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_inputs: Option<Vec<GuardInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_on_error: Option<GuardOnError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_timeout: Option<Span>,
}

impl Policy {
    /// The policy keys, as the daemon file writes them.
    pub const KEYS: [(&'static str, &'static str); 7] = [
        ("poll_interval", "poll_interval"),
        ("max_parallel", "max_parallel"),
        ("bot_login", "bot_login"),
        ("guard_enabled", "guard.enabled"),
        ("guard_inputs", "guard.inputs"),
        ("guard_on_error", "guard.on_error"),
        ("guard_timeout", "guard.timeout"),
    ];

    /// The policy keys a daemon file sets.
    fn keys_in(text: &str) -> BTreeSet<String> {
        let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(text) else {
            return BTreeSet::new();
        };
        Self::KEYS
            .iter()
            .filter(|(_, path)| {
                path.split('.')
                    .try_fold(&value, |v, part| v.get(part))
                    .is_some()
            })
            .map(|(key, _)| (*key).to_owned())
            .collect()
    }

    /// The keys this policy sets.
    pub fn set_keys(&self) -> Vec<&'static str> {
        let set = [
            self.poll_interval.is_some(),
            self.max_parallel.is_some(),
            self.bot_login.is_some(),
            self.guard_enabled.is_some(),
            self.guard_inputs.is_some(),
            self.guard_on_error.is_some(),
            self.guard_timeout.is_some(),
        ];
        Self::KEYS
            .iter()
            .zip(set)
            .filter(|(_, on)| *on)
            .map(|((key, _), _)| *key)
            .collect()
    }

    /// Check the values a person can set.
    pub fn validate(&self) -> Result<()> {
        if let Some(n) = self.max_parallel
            && n > MAX_PARALLEL
        {
            bail!("max_parallel must be between 0 and {MAX_PARALLEL}");
        }
        if let Some(poll) = self.poll_interval
            && poll.0.as_secs() < 10
        {
            bail!("poll_interval must be at least 10s");
        }
        if let Some(login) = &self.bot_login
            && (login.trim().is_empty() || login.contains(char::is_whitespace))
        {
            bail!("bot_login must be a GitHub login");
        }
        Ok(())
    }

    /// Set the daemon's values from this policy, except the keys in `skip`.
    fn apply(&self, daemon: &mut DaemonSettings, skip: &BTreeSet<String>) {
        let free = |key: &str| !skip.contains(key);
        if let Some(v) = self.poll_interval.filter(|_| free("poll_interval")) {
            daemon.poll_interval = v;
        }
        if let Some(v) = self.max_parallel.filter(|_| free("max_parallel")) {
            daemon.max_parallel = v;
        }
        if let Some(v) = self.bot_login.clone().filter(|_| free("bot_login")) {
            daemon.bot_login = Some(v);
        }
        let guard = &mut daemon.guard;
        if let Some(v) = self.guard_enabled.filter(|_| free("guard_enabled")) {
            guard.enabled = v;
        }
        if let Some(v) = self.guard_inputs.clone().filter(|_| free("guard_inputs")) {
            guard.inputs = v;
        }
        if let Some(v) = self.guard_on_error.filter(|_| free("guard_on_error")) {
            guard.on_error = v;
        }
        if let Some(v) = self.guard_timeout.filter(|_| free("guard_timeout")) {
            guard.timeout = v;
        }
    }
}

/// What the database holds of the settings.
#[derive(Clone, Debug, Default)]
pub struct Stored {
    pub runtimes: BTreeMap<String, AgentSettings>,
    pub projects: Vec<ProjectSettings>,
    pub policy: Policy,
}

impl Settings {
    /// These settings, read from the daemon file, completed with what the
    /// database holds. A stored entry that clashes with the file or does not
    /// check out is left out and recorded in `sources.problems`.
    pub fn compose(&self, stored: &Stored) -> Self {
        let mut all = self.clone();
        let policy_ok = stored.policy.validate();
        match policy_ok {
            Ok(()) => stored.policy.apply(&mut all.daemon, &self.sources.policy),
            Err(e) => all.sources.problems.push(format!("stored policy: {e:#}")),
        }
        // `Policy::validate` checks one key at a time and cannot see the
        // hosts, so the pair is checked here: a daemon that works on no
        // ticket and has no host would never run anything.
        if all.daemon.max_parallel == 0 && !all.daemon.hosts.enabled {
            all.sources.problems.push(
                "stored policy: max_parallel is 0 and hosts are off: nothing would run a \
                 ticket; keeping the daemon file's value"
                    .to_owned(),
            );
            all.daemon.max_parallel = self.daemon.max_parallel;
        }
        for (name, runtime) in &stored.runtimes {
            if let Err(e) = all.add_runtime(name, runtime) {
                all.sources.problems.push(format!("runtime {name}: {e:#}"));
            }
        }
        for project in &stored.projects {
            if let Err(e) = all.add_project(project) {
                let repo = &project.repo;
                all.sources.problems.push(format!("project {repo}: {e:#}"));
            }
        }
        all
    }

    fn add_runtime(&mut self, name: &str, runtime: &AgentSettings) -> Result<()> {
        if self.sources.runtimes.contains(name) {
            bail!("the daemon file defines it; the copy stored from the web page is ignored");
        }
        self.validate_agent(name, runtime)?;
        self.daemon.agents.insert(name.to_owned(), runtime.clone());
        Ok(())
    }

    fn add_project(&mut self, project: &ProjectSettings) -> Result<()> {
        if self.project(&project.repo).is_some() {
            bail!("the daemon file declares it; the copy stored from the web page is ignored");
        }
        self.validate_project(project)?;
        self.projects.push(project.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests;
