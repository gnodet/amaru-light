//! Settings kept in the database.
//!
//! Runtimes, projects and the daemon-wide policy have one owner, the
//! database: they are changed on the web page, or with `amaru config apply`.
//! [`Settings::compose`] lays them on the daemon file's bootstrap settings.

use super::{
    AgentSettings, DaemonSettings, GuardInput, GuardOnError, GuardSettings, MAX_PARALLEL,
    ProjectSettings, Settings, Span,
};
use anyhow::{Result, bail};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

/// Where the settings came from.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Sources {
    /// The daemon file, when there is one.
    pub file: Option<PathBuf>,
    /// The runtimes, projects and policy keys the file still declares. The
    /// database adopted them; they are to be removed from the file.
    pub declared: Vec<String>,
    /// The environment variables that replaced a value of the file.
    pub overridden: Vec<String>,
    /// Stored entries that were left out, and what the file declares
    /// differently from the database, with why.
    pub problems: Vec<String>,
}

/// The daemon-wide behaviour. Unset keys have their defaults.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval: Option<Span>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<usize>,
    /// Start no step that takes a worker, on any machine; see
    /// [`DaemonSettings::paused`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_login: Option<String>,
    /// The time zone people read times in, by its IANA name. Unset: the
    /// browser's on the web page, this machine's in the daemon's messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<Tz>,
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
    pub const KEYS: [(&'static str, &'static str); 9] = [
        ("poll_interval", "poll_interval"),
        ("max_parallel", "max_parallel"),
        ("paused", "paused"),
        ("bot_login", "bot_login"),
        ("timezone", "timezone"),
        ("guard_enabled", "guard.enabled"),
        ("guard_inputs", "guard.inputs"),
        ("guard_on_error", "guard.on_error"),
        ("guard_timeout", "guard.timeout"),
    ];

    /// The keys this policy sets, as the daemon file writes them.
    pub fn file_keys(&self) -> Vec<&'static str> {
        let set = self.set_keys();
        Self::KEYS
            .iter()
            .filter(|(key, _)| set.contains(key))
            .map(|(_, path)| *path)
            .collect()
    }

    /// The keys this policy sets.
    pub fn set_keys(&self) -> Vec<&'static str> {
        let set = [
            self.poll_interval.is_some(),
            self.max_parallel.is_some(),
            self.paused.is_some(),
            self.bot_login.is_some(),
            self.timezone.is_some(),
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

    pub fn is_empty(&self) -> bool {
        self.set_keys().is_empty()
    }

    /// The value of `key`, one of [`Self::KEYS`], when it is set.
    pub fn get(&self, key: &str) -> Result<Option<serde_json::Value>> {
        Ok(serde_json::to_value(self)?
            .get_mut(key)
            .map(serde_json::Value::take))
    }

    /// This policy with `changes`, by key: what they do not name stays, and
    /// `null` gives a key its default again.
    pub fn with(&self, changes: serde_json::Map<String, serde_json::Value>) -> Result<Self> {
        let mut all = serde_json::to_value(self)?;
        for (key, value) in changes {
            all[key] = value;
        }
        Ok(serde_json::from_value(all)?)
    }

    /// Set `key`, one of [`Self::KEYS`].
    pub fn set(&mut self, key: &str, value: serde_json::Value) -> Result<()> {
        *self = self.with([(key.to_owned(), value)].into_iter().collect())?;
        Ok(())
    }

    /// Check the values.
    pub fn validate(&self) -> Result<()> {
        if let Some(n) = self.max_parallel
            && n > MAX_PARALLEL
        {
            bail!("max_parallel must be between 0 and {MAX_PARALLEL}");
        }
        if let Some(login) = &self.bot_login
            && (login.trim().is_empty() || login.contains(char::is_whitespace))
        {
            bail!("bot_login must be a GitHub login");
        }
        Ok(())
    }

    /// Set the daemon's values from this policy, or their defaults.
    fn apply(&self, daemon: &mut DaemonSettings) {
        let default = DaemonSettings::default();
        daemon.poll_interval = self.poll_interval.unwrap_or(default.poll_interval);
        daemon.max_parallel = self.max_parallel.unwrap_or(default.max_parallel);
        daemon.paused = self.paused.unwrap_or(default.paused);
        daemon.bot_login.clone_from(&self.bot_login);
        daemon.timezone = self.timezone;
        let (guard, default) = (&mut daemon.guard, GuardSettings::default());
        guard.enabled = self.guard_enabled.unwrap_or(default.enabled);
        guard.inputs = self.guard_inputs.clone().unwrap_or(default.inputs);
        guard.on_error = self.guard_on_error.unwrap_or(default.on_error);
        guard.timeout = self.guard_timeout.unwrap_or(default.timeout);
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
    /// These bootstrap settings with the runtimes, projects and policy of the
    /// database. An entry that does not check out is left out and recorded in
    /// `sources.problems`.
    pub fn compose(&self, stored: &Stored) -> Self {
        let mut all = self.clone();
        all.daemon.agents.clear();
        all.projects.clear();
        self.compose_policy(&mut all, &stored.policy);
        for (name, runtime) in &stored.runtimes {
            match Self::validate_agent(name, runtime) {
                Ok(()) => {
                    all.daemon.agents.insert(name.clone(), runtime.clone());
                }
                Err(e) => all.sources.problems.push(format!("runtime {name}: {e:#}")),
            }
        }
        for project in &stored.projects {
            match all.validate_project(project) {
                Ok(()) => all.projects.push(project.clone()),
                Err(e) => {
                    let repo = &project.repo;
                    all.sources.problems.push(format!("project {repo}: {e:#}"));
                }
            }
        }
        all
    }

    /// Put the stored `policy` in `all`, or the default when it does not
    /// check out.
    fn compose_policy(&self, all: &mut Self, policy: &Policy) {
        match policy.validate() {
            Ok(()) => policy.apply(&mut all.daemon),
            Err(e) => {
                Policy::default().apply(&mut all.daemon);
                all.sources.problems.push(format!("policy: {e:#}"));
            }
        }
        // `Policy::validate` checks one key at a time and cannot see the
        // hosts, so the pair is checked here: a daemon that works on no
        // ticket and has no host would never run anything.
        if all.daemon.max_parallel == 0 && !all.daemon.hosts.enabled {
            all.sources.problems.push(
                "stored policy: max_parallel is 0 and hosts are off: nothing would run a \
                 ticket; using the default"
                    .to_owned(),
            );
            all.daemon.max_parallel = self.daemon.max_parallel;
        }
    }
}

#[cfg(test)]
mod tests;
