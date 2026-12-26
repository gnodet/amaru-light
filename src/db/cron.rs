//! Periodic jobs and their execution logs.

use super::{Store, now};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const fn enabled_default() -> bool {
    true
}

/// A periodic job created on the web page or from the daemon settings.
#[derive(Clone, Debug, Serialize)]
pub struct CronJob {
    pub id: i64,
    pub name: String,
    pub schedule: String,
    #[serde(rename = "type")]
    pub job_type: String,
    pub config: Value,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
    pub last_run: Option<CronLogSummary>,
    /// When it runs next, filled in by the API; `None` when paused.
    pub next_run: Option<String>,
}

/// The outcome of the most recent run of a job.
#[derive(Clone, Debug, Serialize)]
pub struct CronLogSummary {
    pub started_at: String,
    pub finished_at: Option<String>,
    pub exit_code: Option<i32>,
}

/// One execution of a cron job.
#[derive(Clone, Debug, Serialize)]
pub struct CronLog {
    pub id: i64,
    pub job_id: i64,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub exit_code: Option<i32>,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
}

/// What the API accepts to create or update a cron job.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CronJobSpec {
    pub name: String,
    pub schedule: String,
    #[serde(rename = "type")]
    pub job_type: String,
    #[serde(default)]
    pub config: Value,
    #[serde(default = "enabled_default")]
    pub enabled: bool,
}

struct RawJob {
    name: String,
    schedule: String,
    job_type: String,
    config: String,
    enabled: bool,
    created_at: String,
    updated_at: String,
}

fn read_job(c: &Connection, id: i64) -> Result<Option<CronJob>> {
    let raw: Option<RawJob> = c
        .query_row(
            "SELECT name, schedule, type, config, enabled, created_at, updated_at
             FROM cron_jobs WHERE id = ?1",
            [id],
            |r| {
                Ok(RawJob {
                    name: r.get(0)?,
                    schedule: r.get(1)?,
                    job_type: r.get(2)?,
                    config: r.get(3)?,
                    enabled: r.get(4)?,
                    created_at: r.get(5)?,
                    updated_at: r.get(6)?,
                })
            },
        )
        .optional()?;
    raw.map(|r| build_job(c, id, r)).transpose()
}

fn build_job(c: &Connection, id: i64, r: RawJob) -> Result<CronJob> {
    let config = serde_json::from_str(&r.config).context("corrupt cron_jobs config")?;
    Ok(CronJob {
        id,
        name: r.name,
        schedule: r.schedule,
        job_type: r.job_type,
        config,
        enabled: r.enabled,
        created_at: r.created_at,
        updated_at: r.updated_at,
        last_run: last_run(c, id)?,
        next_run: None,
    })
}

fn last_run(c: &Connection, job_id: i64) -> Result<Option<CronLogSummary>> {
    let row: Option<(String, Option<String>, Option<i32>)> = c
        .query_row(
            "SELECT started_at, finished_at, exit_code FROM cron_logs
             WHERE job_id = ?1 ORDER BY id DESC LIMIT 1",
            [job_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(
        row.map(|(started_at, finished_at, exit_code)| CronLogSummary {
            started_at,
            finished_at,
            exit_code,
        }),
    )
}

impl Store {
    /// Every cron job, with its most recent log entry.
    pub fn cron_jobs(&self) -> Result<Vec<CronJob>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT id FROM cron_jobs ORDER BY name")?;
            let ids: Vec<i64> = stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            ids.into_iter()
                .filter_map(|id| read_job(c, id).transpose())
                .collect()
        })
    }

    /// One cron job by id.
    pub fn cron_job(&self, id: i64) -> Result<Option<CronJob>> {
        self.with(|c| read_job(c, id))
    }

    /// Only the enabled cron jobs, for the scheduler.
    pub fn enabled_cron_jobs(&self) -> Result<Vec<CronJob>> {
        self.with(|c| {
            let mut stmt = c.prepare("SELECT id FROM cron_jobs WHERE enabled = 1 ORDER BY name")?;
            let ids: Vec<i64> = stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            ids.into_iter()
                .filter_map(|id| read_job(c, id).transpose())
                .collect()
        })
    }

    /// Create a cron job from a spec.
    pub fn create_cron_job(&self, spec: &CronJobSpec) -> Result<CronJob> {
        let config = serde_json::to_string(&spec.config)?;
        let id = self.with(|c| {
            let at = now();
            c.execute(
                "INSERT INTO cron_jobs (name, schedule, type, config, enabled, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![spec.name, spec.schedule, spec.job_type, config, spec.enabled, at],
            )?;
            Ok(c.last_insert_rowid())
        })?;
        self.cron_job(id)?
            .context("cron job not found after insert")
    }

    /// Update a cron job.
    pub fn update_cron_job(&self, id: i64, spec: &CronJobSpec) -> Result<CronJob> {
        let config = serde_json::to_string(&spec.config)?;
        self.with(|c| {
            let at = now();
            c.execute(
                "UPDATE cron_jobs SET name = ?1, schedule = ?2, type = ?3, config = ?4,
                 enabled = ?5, updated_at = ?6 WHERE id = ?7",
                params![
                    spec.name,
                    spec.schedule,
                    spec.job_type,
                    config,
                    spec.enabled,
                    at,
                    id
                ],
            )?;
            Ok(())
        })?;
        self.cron_job(id)?
            .context("cron job not found after update")
    }

    /// Delete a cron job and all its logs.
    pub fn delete_cron_job(&self, id: i64) -> Result<()> {
        self.write(|c| {
            super::notifications::forget_cron(c, id)?;
            c.execute("DELETE FROM cron_logs WHERE job_id = ?1", [id])?;
            c.execute("DELETE FROM cron_jobs WHERE id = ?1", [id])?;
            Ok(())
        })
    }

    /// Record that a job started running; returns the log entry id.
    pub fn cron_log_start(&self, job_id: i64) -> Result<i64> {
        self.with(|c| {
            c.execute(
                "INSERT INTO cron_logs (job_id, started_at) VALUES (?1, ?2)",
                params![job_id, now()],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    /// Record how a job run ended, with the notification a failure causes.
    pub fn cron_log_finish(
        &self,
        id: i64,
        exit_code: i32,
        stdout: &str,
        stderr: &str,
    ) -> Result<()> {
        self.write(|c| {
            c.execute(
                "UPDATE cron_logs SET finished_at = ?1, exit_code = ?2, stdout = ?3, stderr = ?4
                 WHERE id = ?5",
                params![now(), exit_code, stdout, stderr, id],
            )?;
            super::notifications::cron_finished(c, id, exit_code, stderr)
        })
    }

    /// The logs of a job, newest first.
    pub fn cron_logs(&self, job_id: i64, limit: i64) -> Result<Vec<CronLog>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT id, job_id, started_at, finished_at, exit_code, stdout, stderr
                 FROM cron_logs WHERE job_id = ?1 ORDER BY id DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![job_id, limit], |r| {
                Ok(CronLog {
                    id: r.get(0)?,
                    job_id: r.get(1)?,
                    started_at: r.get(2)?,
                    finished_at: r.get(3)?,
                    exit_code: r.get(4)?,
                    stdout: r.get(5)?,
                    stderr: r.get(6)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Delete logs older than `before` (an RFC 3339 timestamp). Returns the
    /// number of rows removed.
    #[allow(clippy::cast_sign_loss)]
    pub fn cron_prune_logs(&self, before: &str) -> Result<u64> {
        self.with(|c| {
            let deleted = c.execute("DELETE FROM cron_logs WHERE started_at < ?1", [before])?;
            Ok(deleted as u64)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Store;
    use serde_json::json;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("state/amaru.db")).unwrap();
        (dir, store)
    }

    fn shell_spec(name: &str) -> CronJobSpec {
        CronJobSpec {
            name: name.to_owned(),
            schedule: "0 3 * * *".to_owned(),
            job_type: "shell".to_owned(),
            config: json!({ "command": "amaru clean" }),
            enabled: true,
        }
    }

    #[test]
    fn creates_and_lists_cron_jobs() {
        let (_dir, store) = store();
        assert!(store.cron_jobs().unwrap().is_empty());
        let job = store.create_cron_job(&shell_spec("cleanup")).unwrap();
        assert_eq!(job.name, "cleanup");
        assert_eq!(job.job_type, "shell");
        assert!(job.enabled);
        assert!(job.last_run.is_none());
        let all = store.cron_jobs().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "cleanup");
    }

    #[test]
    fn gets_a_single_job() {
        let (_dir, store) = store();
        let job = store.create_cron_job(&shell_spec("test")).unwrap();
        let found = store.cron_job(job.id).unwrap().unwrap();
        assert_eq!(found.name, "test");
        assert!(store.cron_job(999).unwrap().is_none());
    }

    #[test]
    fn updates_a_cron_job() {
        let (_dir, store) = store();
        let job = store.create_cron_job(&shell_spec("old")).unwrap();
        let mut spec = shell_spec("renamed");
        spec.enabled = false;
        let updated = store.update_cron_job(job.id, &spec).unwrap();
        assert_eq!(updated.name, "renamed");
        assert!(!updated.enabled);
    }

    #[test]
    fn deletes_a_cron_job_and_its_logs() {
        let (_dir, store) = store();
        let job = store.create_cron_job(&shell_spec("temp")).unwrap();
        let log_id = store.cron_log_start(job.id).unwrap();
        store.cron_log_finish(log_id, 0, "out", "").unwrap();
        store.delete_cron_job(job.id).unwrap();
        assert!(store.cron_job(job.id).unwrap().is_none());
        assert!(store.cron_logs(job.id, 10).unwrap().is_empty());
    }

    #[test]
    fn records_and_lists_logs() {
        let (_dir, store) = store();
        let job = store.create_cron_job(&shell_spec("logged")).unwrap();
        let log_id = store.cron_log_start(job.id).unwrap();
        store
            .cron_log_finish(log_id, 0, "hello\n", "warn\n")
            .unwrap();
        let logs = store.cron_logs(job.id, 10).unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].exit_code, Some(0));
        assert_eq!(logs[0].stdout.as_deref(), Some("hello\n"));
        assert_eq!(logs[0].stderr.as_deref(), Some("warn\n"));
        assert!(logs[0].finished_at.is_some());
        let refreshed = store.cron_job(job.id).unwrap().unwrap();
        let last = refreshed.last_run.unwrap();
        assert_eq!(last.exit_code, Some(0));
    }

    #[test]
    fn lists_only_enabled_jobs() {
        let (_dir, store) = store();
        store.create_cron_job(&shell_spec("on")).unwrap();
        let mut off = shell_spec("off");
        off.enabled = false;
        store.create_cron_job(&off).unwrap();
        let enabled = store.enabled_cron_jobs().unwrap();
        assert_eq!(enabled.len(), 1);
        assert_eq!(enabled[0].name, "on");
    }

    #[test]
    fn prunes_old_logs() {
        let (_dir, store) = store();
        let job = store.create_cron_job(&shell_spec("pruned")).unwrap();
        let log_id = store.cron_log_start(job.id).unwrap();
        store.cron_log_finish(log_id, 0, "", "").unwrap();
        let pruned = store.cron_prune_logs("9999-01-01T00:00:00Z").unwrap();
        assert_eq!(pruned, 1);
        assert!(store.cron_logs(job.id, 10).unwrap().is_empty());
        let kept = store.cron_prune_logs("9999-01-01T00:00:00Z").unwrap();
        assert_eq!(kept, 0);
    }
}
