//! Settings changed on the web page: see `crate::settings::Stored`.
//!
//! Runtimes and projects are stored as the JSON of their settings structs,
//! so they read back through the same types, defaults and checks as the
//! daemon file. Secrets are environment variables set on the web page: their
//! values never leave the daemon through the API.

use super::{Store, now};
use crate::settings::{AgentSettings, Policy, ProjectSettings, Stored};
use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;

const POLICY: &str = "policy";
const SETUP: &str = "setup";
const USAGE_LIMITS: &str = "usage_limits";

/// The usage limit one sign-in reached. It is kept in the store, so that a
/// restart during the wait does not try every ticket again at once.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct UsageLimitRecord {
    /// When turns on the sign-in may start again: the reset the CLI gave,
    /// or the end of a fixed wait, after which the turns try again.
    pub resets_at: chrono::DateTime<chrono::Utc>,
    /// Whether the CLI gave the reset.
    pub reset_known: bool,
    /// What the CLI said.
    pub detail: String,
    /// The agent and account whose turn hit the limit, for the page.
    pub agent: String,
    pub account: String,
    pub since: String,
}

/// Where the time since when a repository reviews pull requests is kept.
fn reviews_since_key(repo: &str) -> String {
    format!("reviews_since:{}", repo.to_lowercase())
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

/// A secret without its value.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SecretInfo {
    pub name: String,
    pub set_at: String,
}

fn decode<T: DeserializeOwned>(what: &str, text: &str) -> Result<T> {
    serde_json::from_str(text).with_context(|| format!("corrupt {what} row"))
}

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
            let mut stmt = c.prepare("SELECT name, data FROM runtimes ORDER BY name")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?;
            rows.map(|row| {
                let (name, data): (String, String) = row?;
                Ok((name, decode("runtime", &data)?))
            })
            .collect()
        })
    }

    /// Create or replace a runtime.
    pub fn save_runtime(&self, name: &str, runtime: &AgentSettings) -> Result<()> {
        let data = serde_json::to_string(runtime)?;
        self.with(|c| {
            let at = now();
            c.execute(
                "INSERT INTO runtimes (name, data, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)
                 ON CONFLICT (name) DO UPDATE SET data = ?2, updated_at = ?3",
                params![name, data, at],
            )?;
            Ok(())
        })
    }

    /// Delete a runtime; false when there was none.
    pub fn delete_runtime(&self, name: &str) -> Result<bool> {
        self.with(|c| Ok(c.execute("DELETE FROM runtimes WHERE name = ?1", [name])? > 0))
    }

    pub fn projects(&self) -> Result<Vec<ProjectSettings>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT data FROM projects ORDER BY repo")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.map(|data| decode("project", &data?)).collect()
        })
    }

    /// Create or replace a project, by its repository.
    pub fn save_project(&self, project: &ProjectSettings) -> Result<()> {
        let data = serde_json::to_string(project)?;
        self.with(|c| {
            let at = now();
            c.execute(
                "INSERT INTO projects (repo, data, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)
                 ON CONFLICT (repo) DO UPDATE SET repo = ?1, data = ?2, updated_at = ?3",
                params![project.repo, data, at],
            )?;
            Ok(())
        })
    }

    /// Delete a project's settings; false when there were none. Its tickets,
    /// workflows and mappings stay.
    pub fn delete_project(&self, repo: &str) -> Result<bool> {
        self.with(|c| Ok(c.execute("DELETE FROM projects WHERE repo = ?1", [repo])? > 0))
    }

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

    /// Since when `repo` reviews every pull request people open: older ones
    /// are not taken. `None` when it does not.
    pub fn reviews_since(&self, repo: &str) -> Result<Option<String>> {
        self.setting(&reviews_since_key(repo))
    }

    pub fn set_reviews_since(&self, repo: &str, since: Option<&str>) -> Result<()> {
        self.set_setting(&reviews_since_key(repo), &since)
    }

    /// The usage limits that have not reset yet, by sign-in
    /// (`agent::login_key`).
    pub fn usage_limits(&self) -> Result<BTreeMap<String, UsageLimitRecord>> {
        let all: BTreeMap<String, UsageLimitRecord> = self.setting(USAGE_LIMITS)?;
        let now = chrono::Utc::now();
        Ok(all.into_iter().filter(|(_, l)| l.resets_at > now).collect())
    }

    /// The usage limit of the sign-in `login`, while it has not reset.
    pub fn usage_limit(&self, login: &str) -> Result<Option<UsageLimitRecord>> {
        Ok(self.usage_limits()?.remove(login))
    }

    /// Keep the usage limit `login` reached, in place of an earlier one;
    /// the limits that have reset are dropped.
    pub fn record_usage_limit(&self, login: &str, limit: UsageLimitRecord) -> Result<()> {
        self.together(|| {
            let mut all = self.usage_limits()?;
            all.insert(login.to_owned(), limit);
            self.set_setting(USAGE_LIMITS, &all)
        })
    }

    /// Drop the usage limit of `login`; false when there was none.
    pub fn clear_usage_limit(&self, login: &str) -> Result<bool> {
        self.together(|| {
            let mut all = self.usage_limits()?;
            let had = all.remove(login).is_some();
            self.set_setting(USAGE_LIMITS, &all)?;
            Ok(had)
        })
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
