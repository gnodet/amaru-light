//! Storage and queries for agent session costs.

use super::{Store, now};
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

/// The cost of one agent session (one turn).
#[derive(Clone, Debug, Default, Serialize)]
pub struct SessionCost {
    pub id: i64,
    pub ticket_id: Option<i64>,
    pub repo: String,
    pub runtime: String,
    pub agent_profile: Option<String>,
    pub model: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub turns: Option<u32>,
    pub duration_secs: u64,
    pub created_at: String,
}

/// What to record after one agent turn finishes.
#[derive(Clone, Debug, Default)]
pub struct RecordCost {
    pub ticket_id: Option<i64>,
    pub repo: String,
    pub runtime: String,
    pub agent_profile: Option<String>,
    pub model: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub turns: Option<u32>,
    pub duration_secs: u64,
    /// The session the turn ran in.
    pub session_id: Option<String>,
    /// The session's running totals after this turn, when the CLI reports
    /// them (Claude Code): the next turn that resumes the session records
    /// the difference.
    pub session_cost_usd: Option<f64>,
    pub session_api_ms: Option<u64>,
}

/// The running totals last recorded for a session.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SessionTotals {
    pub cost_usd: Option<f64>,
    pub api_ms: Option<u64>,
}

/// Aggregated cost over a time range.
#[derive(Clone, Debug, Default, Serialize)]
pub struct CostSummary {
    pub total_cost_usd: f64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cache_tokens: u64,
    pub total_turns: u64,
    pub total_duration_secs: u64,
    pub session_count: u64,
}

/// Breakdown by agent profile. `profile_id` is `None` for turns run
/// without a profile; `name` is `None` when there is no such profile (any
/// more).
#[derive(Clone, Debug, Serialize)]
pub struct ProfileBreakdown {
    pub profile_id: Option<String>,
    pub name: Option<String>,
    /// The name of the profile's role, which tells apart profiles with the
    /// same name; `None` with `name`.
    pub role: Option<String>,
    #[serde(flatten)]
    pub summary: CostSummary,
}

/// Breakdown by a grouping key (model, runtime, etc.).
#[derive(Clone, Debug, Serialize)]
pub struct CostBreakdown {
    pub key: String,
    #[serde(flatten)]
    pub summary: CostSummary,
}

impl Store {
    /// Record the cost of one agent session.
    pub fn record_cost(&self, cost: &RecordCost) -> Result<i64> {
        self.with(|c| {
            c.execute(
                "INSERT INTO session_costs
                 (ticket_id, repo, runtime, agent_profile, model,
                  input_tokens, output_tokens, cache_tokens, cost_usd,
                  turns, duration_secs, created_at,
                  session_id, session_cost_usd, session_api_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                         ?13, ?14, ?15)",
                params![
                    cost.ticket_id,
                    cost.repo,
                    cost.runtime,
                    cost.agent_profile,
                    cost.model,
                    cost.input_tokens.map(i64_of),
                    cost.output_tokens.map(i64_of),
                    cost.cache_tokens.map(i64_of),
                    cost.cost_usd,
                    cost.turns.map(i64::from),
                    i64_of(cost.duration_secs),
                    now(),
                    cost.session_id,
                    cost.session_cost_usd,
                    cost.session_api_ms.map(i64_of),
                ],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    /// The running totals last recorded for `session_id`, skipping rows
    /// without any (a failed turn, a driver that reports per call); `None`
    /// when the session has no such row.
    pub fn session_totals(&self, session_id: &str) -> Result<Option<SessionTotals>> {
        self.with(|c| {
            c.query_row(
                "SELECT session_cost_usd, session_api_ms FROM session_costs
                 WHERE session_id = ?1
                   AND (session_cost_usd IS NOT NULL OR session_api_ms IS NOT NULL)
                 ORDER BY id DESC LIMIT 1",
                [session_id],
                |r| {
                    Ok(SessionTotals {
                        cost_usd: r.get(0)?,
                        api_ms: r.get::<_, Option<i64>>(1)?.map(u64_of),
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
    }

    /// All session costs for a ticket.
    pub fn ticket_costs(&self, ticket_id: i64) -> Result<Vec<SessionCost>> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT id, ticket_id, repo, runtime, agent_profile, model,
                        input_tokens, output_tokens, cache_tokens, cost_usd,
                        turns, duration_secs, created_at
                 FROM session_costs WHERE ticket_id = ?1 ORDER BY id",
            )?;
            let rows = stmt.query_map([ticket_id], row_to_cost)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Total cost for a ticket across all its sessions.
    pub fn ticket_cost_summary(&self, ticket_id: i64) -> Result<CostSummary> {
        self.with(|c| {
            c.query_row(
                "SELECT coalesce(sum(cost_usd), 0),
                        coalesce(sum(input_tokens), 0),
                        coalesce(sum(output_tokens), 0),
                        coalesce(sum(cache_tokens), 0),
                        coalesce(sum(turns), 0),
                        coalesce(sum(duration_secs), 0),
                        count(*)
                 FROM session_costs WHERE ticket_id = ?1",
                [ticket_id],
                row_to_summary,
            )
            .map_err(Into::into)
        })
    }

    /// Costs grouped by model, for one project (`repo`) or all of them.
    pub fn costs_by_model(
        &self,
        repo: Option<&str>,
        since: Option<&str>,
    ) -> Result<Vec<CostBreakdown>> {
        self.grouped_costs("coalesce(model, 'unknown')", repo, since)
    }

    /// Costs grouped by runtime, for one project (`repo`) or all of them.
    pub fn costs_by_runtime(
        &self,
        repo: Option<&str>,
        since: Option<&str>,
    ) -> Result<Vec<CostBreakdown>> {
        self.grouped_costs("runtime", repo, since)
    }

    /// Costs grouped by project, for one project (`repo`) or all of them.
    pub fn costs_by_project(
        &self,
        repo: Option<&str>,
        since: Option<&str>,
    ) -> Result<Vec<CostBreakdown>> {
        self.grouped_costs("repo", repo, since)
    }

    /// Costs grouped by agent profile, for one project (`repo`) or all of
    /// them. Each row names the profile as it is called now; a deleted
    /// profile keeps its id with no name, and turns without a profile (a
    /// bare runtime) share one row with no id, so the rows add up to the
    /// total.
    pub fn costs_by_profile(
        &self,
        repo: Option<&str>,
        since: Option<&str>,
    ) -> Result<Vec<ProfileBreakdown>> {
        // `profiles` has a `created_at` too, so every column is qualified.
        let sql = format!(
            "SELECT g.pid, p.name, r.name, g.cost, g.input, g.output, g.cache, g.turns, g.secs, g.n
             FROM (SELECT CASE WHEN s.agent_profile LIKE 'profile:%'
                               THEN substr(s.agent_profile, 9)
                               ELSE s.agent_profile END AS pid,
                          {SUMS}
                   FROM session_costs s WHERE {FILTER}
                   GROUP BY pid) g
             LEFT JOIN profiles p ON p.id = g.pid
             LEFT JOIN roles r ON r.id = p.role_id
             ORDER BY g.cost DESC"
        );
        self.with(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params![repo, since], |r| {
                Ok(ProfileBreakdown {
                    profile_id: r.get(0)?,
                    name: r.get(1)?,
                    role: r.get(2)?,
                    summary: row_to_summary_offset(r, 3)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    fn grouped_costs(
        &self,
        group_expr: &str,
        repo: Option<&str>,
        since: Option<&str>,
    ) -> Result<Vec<CostBreakdown>> {
        let sql = format!(
            "SELECT {group_expr}, {SUMS}
             FROM session_costs s WHERE {FILTER}
             GROUP BY {group_expr}
             ORDER BY cost DESC"
        );
        self.with(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params![repo, since], |r| {
                Ok(CostBreakdown {
                    key: r.get(0)?,
                    summary: row_to_summary_offset(r, 1)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
}

/// The sums of a grouped cost query, over `session_costs s`.
const SUMS: &str = "coalesce(sum(s.cost_usd), 0) AS cost,
                    coalesce(sum(s.input_tokens), 0) AS input,
                    coalesce(sum(s.output_tokens), 0) AS output,
                    coalesce(sum(s.cache_tokens), 0) AS cache,
                    coalesce(sum(s.turns), 0) AS turns,
                    coalesce(sum(s.duration_secs), 0) AS secs,
                    count(*) AS n";

/// Keeps the rows of one project (`?1`, any case; all when NULL) recorded
/// since `?2` (all when NULL).
const FILTER: &str = "(?1 IS NULL OR s.repo = ?1 COLLATE NOCASE)
                      AND (?2 IS NULL OR s.created_at >= ?2)";

/// Clamp a u64 to i64 range for SQLite.
fn i64_of(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// Read a non-negative i64 as u64.
fn u64_of(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

fn u32_of(v: i32) -> u32 {
    u32::try_from(v).unwrap_or(0)
}

fn row_to_cost(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionCost> {
    Ok(SessionCost {
        id: r.get(0)?,
        ticket_id: r.get(1)?,
        repo: r.get(2)?,
        runtime: r.get(3)?,
        agent_profile: r.get(4)?,
        model: r.get(5)?,
        input_tokens: r.get::<_, Option<i64>>(6)?.map(u64_of),
        output_tokens: r.get::<_, Option<i64>>(7)?.map(u64_of),
        cache_tokens: r.get::<_, Option<i64>>(8)?.map(u64_of),
        cost_usd: r.get(9)?,
        turns: r.get::<_, Option<i32>>(10)?.map(u32_of),
        duration_secs: u64_of(r.get::<_, i64>(11)?),
        created_at: r.get(12)?,
    })
}

fn row_to_summary(r: &rusqlite::Row<'_>) -> rusqlite::Result<CostSummary> {
    row_to_summary_offset(r, 0)
}

fn row_to_summary_offset(r: &rusqlite::Row<'_>, off: usize) -> rusqlite::Result<CostSummary> {
    Ok(CostSummary {
        total_cost_usd: r.get(off)?,
        total_input_tokens: u64_of(r.get::<_, i64>(off + 1)?),
        total_output_tokens: u64_of(r.get::<_, i64>(off + 2)?),
        total_cache_tokens: u64_of(r.get::<_, i64>(off + 3)?),
        total_turns: u64_of(r.get::<_, i64>(off + 4)?),
        total_duration_secs: u64_of(r.get::<_, i64>(off + 5)?),
        session_count: u64_of(r.get::<_, i64>(off + 6)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Store;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("state/amaru.db")).unwrap();
        (dir, store)
    }

    fn cost(repo: &str, runtime: &str, usd: f64, secs: u64) -> RecordCost {
        RecordCost {
            repo: repo.into(),
            runtime: runtime.into(),
            cost_usd: Some(usd),
            duration_secs: secs,
            ..RecordCost::default()
        }
    }

    fn seed_ticket(store: &Store) -> i64 {
        let ticket = store
            .claim("me/demo", 1, "T", crate::ticket::Origin::Manual)
            .unwrap()
            .unwrap();
        store
            .record_cost(&RecordCost {
                ticket_id: Some(ticket.id),
                input_tokens: Some(1000),
                output_tokens: Some(500),
                cache_tokens: Some(200),
                turns: Some(3),
                ..cost("me/demo", "claude", 0.05, 120)
            })
            .unwrap();
        store
            .record_cost(&RecordCost {
                ticket_id: Some(ticket.id),
                input_tokens: Some(2000),
                output_tokens: Some(800),
                turns: Some(5),
                ..cost("me/demo", "claude", 0.15, 300)
            })
            .unwrap();
        ticket.id
    }

    #[test]
    fn records_sessions_for_a_ticket() {
        let (_dir, store) = store();
        let id = seed_ticket(&store);
        let costs = store.ticket_costs(id).unwrap();
        assert_eq!(costs.len(), 2);
        assert_eq!(costs[0].runtime, "claude");
        assert_eq!(costs[0].input_tokens, Some(1000));
    }

    #[test]
    fn sums_a_ticket() {
        let (_dir, store) = store();
        let id = seed_ticket(&store);
        let s = store.ticket_cost_summary(id).unwrap();
        assert!((s.total_cost_usd - 0.20).abs() < 0.001);
        assert_eq!(s.total_input_tokens, 3000);
        assert_eq!(s.total_output_tokens, 1300);
        assert_eq!(s.total_turns, 8);
        assert_eq!(s.session_count, 2);
    }

    fn seed_projects(store: &Store) {
        store
            .record_cost(&RecordCost {
                model: Some("sonnet".into()),
                ..cost("me/a", "claude", 0.10, 60)
            })
            .unwrap();
        store
            .record_cost(&RecordCost {
                model: Some("gpt-4".into()),
                ..cost("me/a", "codex", 0.20, 90)
            })
            .unwrap();
        store
            .record_cost(&cost("me/b", "claude", 0.05, 30))
            .unwrap();
    }

    #[test]
    fn groups_by_project() {
        let (_dir, store) = store();
        seed_projects(&store);
        let by_project = store.costs_by_project(None, None).unwrap();
        assert_eq!(by_project.len(), 2);
        assert_eq!(by_project[0].key, "me/a");
    }

    #[test]
    fn groups_by_model_and_runtime() {
        let (_dir, store) = store();
        seed_projects(&store);
        let a = Some("me/a");
        assert_eq!(store.costs_by_model(a, None).unwrap().len(), 2);
        assert_eq!(store.costs_by_runtime(a, None).unwrap().len(), 2);
        // Without a project, me/b's turn adds a model-less row.
        let models = store.costs_by_model(None, None).unwrap();
        assert_eq!(models.len(), 3);
        assert!(models.iter().any(|m| m.key == "unknown"));
    }

    #[test]
    fn standalone_cost_without_ticket() {
        let (_dir, store) = store();
        store
            .record_cost(&RecordCost {
                repo: "me/demo".into(),
                runtime: "claude".into(),
                duration_secs: 45,
                ..RecordCost::default()
            })
            .unwrap();
        let by_project = store.costs_by_project(None, None).unwrap();
        assert_eq!(by_project.len(), 1);
        assert_eq!(by_project[0].summary.session_count, 1);
    }

    fn spec(name: &str) -> crate::agents::ProfileSpec {
        crate::agents::ProfileSpec {
            name: name.into(),
            role: "senior-software-engineer".into(),
            runtime: "claude".into(),
            model: None,
            reasoning_effort: None,
            account: None,
            resources: vec![],
            mcp_servers: vec![],
        }
    }

    fn profile(store: &Store, name: &str) -> String {
        store.create_profile(&spec(name)).unwrap().id
    }

    /// `eng` twice and `rev` once on me/a, one bare runtime on me/a and
    /// `eng` once on me/b.
    fn seed_profiles(store: &Store) -> (String, String) {
        let eng = profile(store, "Engineer");
        let rev = profile(store, "Reviewer");
        let on = |repo: &str, p: Option<&str>, usd: f64| {
            store
                .record_cost(&RecordCost {
                    agent_profile: p.map(|id| format!("profile:{id}")),
                    turns: Some(2),
                    ..cost(repo, "claude", usd, 10)
                })
                .unwrap();
        };
        on("me/a", Some(&eng), 0.10);
        on("me/a", Some(&eng), 0.30);
        on("me/a", Some(&rev), 0.20);
        on("me/a", None, 0.05);
        on("me/b", Some(&eng), 1.00);
        (eng, rev)
    }

    fn by_id<'a>(rows: &'a [ProfileBreakdown], id: Option<&str>) -> &'a ProfileBreakdown {
        rows.iter().find(|r| r.profile_id.as_deref() == id).unwrap()
    }

    #[test]
    fn groups_by_profile_with_current_name() {
        let (_dir, store) = store();
        let (eng, rev) = seed_profiles(&store);
        let rows = store.costs_by_profile(Some("me/a"), None).unwrap();
        assert_eq!(rows.len(), 3);
        let e = by_id(&rows, Some(&eng));
        assert_eq!(e.name.as_deref(), Some("Engineer"));
        assert_eq!(e.role.as_deref(), Some("Senior Software Engineer"));
        assert_eq!(e.summary.session_count, 2);
        assert!((e.summary.total_cost_usd - 0.40).abs() < 1e-9);
        assert_eq!(by_id(&rows, Some(&rev)).name.as_deref(), Some("Reviewer"));
        let none = by_id(&rows, None);
        assert_eq!(none.name, None);
        assert_eq!(none.summary.session_count, 1);
        assert_eq!(rows[0].profile_id.as_deref(), Some(eng.as_str()));
    }

    #[test]
    fn groups_by_profile_id_not_name() {
        let (_dir, store) = store();
        let (eng, _) = seed_profiles(&store);
        // A rename shows the new name, still on one row.
        store.update_profile(&eng, &spec("Builder")).unwrap();
        let rows = store.costs_by_profile(None, None).unwrap();
        assert_eq!(rows.len(), 3);
        let e = by_id(&rows, Some(&eng));
        assert_eq!(e.name.as_deref(), Some("Builder"));
        assert_eq!(e.summary.session_count, 3);

        // Another profile with the same name stays apart.
        let twin = profile(&store, "Builder");
        store
            .record_cost(&RecordCost {
                agent_profile: Some(format!("profile:{twin}")),
                ..cost("me/a", "claude", 0.01, 1)
            })
            .unwrap();
        assert_eq!(store.costs_by_profile(None, None).unwrap().len(), 4);
    }

    #[test]
    fn keeps_a_deleted_profile_by_id() {
        let (_dir, store) = store();
        let (_, rev) = seed_profiles(&store);
        store.delete_profile(&rev).unwrap();
        let rows = store.costs_by_profile(None, None).unwrap();
        let r = by_id(&rows, Some(&rev));
        assert_eq!(r.name, None);
        assert_eq!(r.role, None);
        assert_eq!(r.summary.session_count, 1);

        // A new profile of the same name gets another id, and does not take
        // over the deleted one's costs.
        let again = profile(&store, "Reviewer");
        assert_ne!(again, rev);
        let rows = store.costs_by_profile(None, None).unwrap();
        assert_eq!(by_id(&rows, Some(&rev)).name, None);
        assert!(rows.iter().all(|r| r.profile_id.as_deref() != Some(&again)));
    }

    #[test]
    fn profile_rows_add_up_to_the_total() {
        let (_dir, store) = store();
        seed_profiles(&store);
        for repo in [None, Some("me/a"), Some("me/b")] {
            let profiles = store.costs_by_profile(repo, None).unwrap();
            let projects = store.costs_by_project(repo, None).unwrap();
            let cost = |s: &CostSummary| s.total_cost_usd;
            let p: f64 = profiles.iter().map(|r| cost(&r.summary)).sum();
            let t: f64 = projects.iter().map(|r| cost(&r.summary)).sum();
            assert!((p - t).abs() < 1e-9, "{repo:?}: {p} != {t}");
            let n = |rows: Vec<u64>| rows.into_iter().sum::<u64>();
            assert_eq!(
                n(profiles.iter().map(|r| r.summary.session_count).collect()),
                n(projects.iter().map(|r| r.summary.session_count).collect()),
            );
        }
    }

    #[test]
    fn filters_by_project_and_period() {
        let (_dir, store) = store();
        seed_profiles(&store);
        let a = Some("ME/A");
        let projects = store.costs_by_project(a, None).unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].key, "me/a");
        assert_eq!(projects[0].summary.session_count, 4);
        let sessions = |rows: Vec<CostBreakdown>| -> u64 {
            rows.iter().map(|r| r.summary.session_count).sum()
        };
        assert_eq!(sessions(store.costs_by_model(a, None).unwrap()), 4);
        assert_eq!(sessions(store.costs_by_runtime(a, None).unwrap()), 4);
        let profiles: u64 = store
            .costs_by_profile(a, None)
            .unwrap()
            .iter()
            .map(|r| r.summary.session_count)
            .sum();
        assert_eq!(profiles, 4);

        // A cutoff after the rows were recorded leaves nothing; one before
        // keeps them all.
        let later = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let earlier = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        let since = Some(later.as_str());
        assert!(store.costs_by_project(None, since).unwrap().is_empty());
        assert!(store.costs_by_model(None, since).unwrap().is_empty());
        assert!(store.costs_by_runtime(None, since).unwrap().is_empty());
        assert!(store.costs_by_profile(None, since).unwrap().is_empty());
        let since = Some(earlier.as_str());
        assert_eq!(sessions(store.costs_by_project(None, since).unwrap()), 5);
        assert_eq!(store.costs_by_profile(None, since).unwrap().len(), 3);
    }

    #[test]
    fn reads_the_latest_totals_of_a_session() {
        let (_dir, store) = store();
        assert_eq!(store.session_totals("s1").unwrap(), None);
        let turn = |session: &str, usd: Option<f64>, ms: Option<u64>| RecordCost {
            session_id: Some(session.into()),
            session_cost_usd: usd,
            session_api_ms: ms,
            ..cost("me/demo", "claude", 0.01, 1)
        };
        store
            .record_cost(&turn("s1", Some(0.1), Some(1000)))
            .unwrap();
        store
            .record_cost(&turn("s1", Some(0.3), Some(3000)))
            .unwrap();
        // A failed turn has no totals and does not hide the last ones.
        store.record_cost(&turn("s1", None, None)).unwrap();
        store
            .record_cost(&turn("s2", Some(9.0), Some(9000)))
            .unwrap();
        assert_eq!(
            store.session_totals("s1").unwrap(),
            Some(SessionTotals {
                cost_usd: Some(0.3),
                api_ms: Some(3000)
            })
        );
        assert_eq!(
            store.session_totals("s2").unwrap().unwrap().cost_usd,
            Some(9.0)
        );
        assert_eq!(store.session_totals("s3").unwrap(), None);
    }
}
