//! A periodic task scheduler: standard cron expressions drive shell commands
//! and agent sessions. The engine runs as a tokio task alongside the daemon
//! scheduler, checking every minute which jobs are due.

use crate::{
    agent::{Agent, AgentEvent, Turn, Workplace},
    db::CronJob,
    forge::Target,
    lifecycle::{Resolved, Services},
    live::Live,
    mcp::McpSet,
    scheduler::log,
    worktree::UPSTREAM_REMOTE,
};
use anyhow::Result;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;

/// How often the engine checks which jobs are due.
const TICK: Duration = Duration::from_secs(60);

/// Default log retention: logs older than this many days are pruned.
const DEFAULT_RETENTION_DAYS: u64 = 7;

/// Run the cron engine: every minute, check which enabled jobs are due and
/// run them. Prune old logs on each tick. Stops when `stop` is set.
pub async fn run(live: Arc<Live>, mut stop: watch::Receiver<bool>) {
    loop {
        let svc = live.current();
        if let Err(e) = tick(&svc).await {
            log(&format!("cron: tick failed: {e:#}"));
        }
        tokio::select! {
            () = tokio::time::sleep(TICK) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
    }
}

/// One tick: check due jobs, run them, prune old logs.
async fn tick(svc: &Services) -> Result<()> {
    let now = chrono::Utc::now();
    let jobs = svc.store.enabled_cron_jobs()?;
    for job in &jobs {
        if is_due(&job.schedule, &now)
            && let Err(e) = run_job(svc, job).await
        {
            log(&format!("cron: job '{}' failed: {e:#}", job.name));
        }
    }
    let cutoff = now - chrono::Duration::days(i64::try_from(DEFAULT_RETENTION_DAYS)?);
    let pruned = svc.store.cron_prune_logs(&cutoff.to_rfc3339())?;
    if pruned > 0 {
        log(&format!("cron: pruned {pruned} old log entries"));
    }
    let cutoff = now - chrono::Duration::days(crate::notify::RETENTION_DAYS);
    svc.store.prune_notifications(&cutoff.to_rfc3339())?;
    Ok(())
}

/// Run a single cron job now, from a manual trigger or the cron tick.
pub async fn run_job_now(svc: &Services, job: &CronJob) -> Result<()> {
    run_job(svc, job).await
}

/// What a job runs. The API accepts these types and no other
/// (`src/web/cron.rs`), and `run_job` runs each of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobType {
    Shell,
    Session,
}

impl JobType {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "shell" => Some(Self::Shell),
            "session" => Some(Self::Session),
            _ => None,
        }
    }
}

type Output = (i32, String, String);

fn fail(msg: impl Into<String>) -> Output {
    (1, String::new(), msg.into())
}

fn job_config_str<'a>(job: &'a CronJob, key: &str) -> &'a str {
    job.config[key].as_str().unwrap_or_default()
}

fn job_timeout(job: &CronJob) -> Duration {
    Duration::from_secs(job.config["timeout"].as_u64().unwrap_or(30 * 60))
}

/// Resolve the target for a configured project.
fn resolve_target(svc: &Services, repo: &str) -> Result<Target, Output> {
    let project = svc
        .settings
        .project(repo)
        .ok_or_else(|| fail(format!("{repo} is not a configured project")))?;
    Ok(Target {
        upstream: project.repo.clone(),
        fork: project.fork.clone(),
    })
}

/// Resolve the working directory for a cron job. When the job names a
/// repo, sync its mirror and use it (or a persistent worktree when
/// `worktree: true`); otherwise fall back to a generic directory.
async fn working_dir(svc: &Services, job: &CronJob) -> Result<PathBuf, Output> {
    let repo = job_config_str(job, "repo");
    if repo.is_empty() {
        let dir = svc.settings.state_dir().join("cron-sessions");
        std::fs::create_dir_all(&dir)
            .map_err(|e| fail(format!("cannot create session dir: {e:#}")))?;
        return Ok(dir);
    }
    let target = resolve_target(svc, repo)?;
    let mirror = svc
        .workspace
        .sync(&target)
        .await
        .map_err(|e| fail(format!("cannot sync {repo}: {e:#}")))?;
    if !job.config["worktree"].as_bool().unwrap_or(false) {
        return Ok(mirror);
    }
    let branch = format!("cron/{}", job.name.replace(' ', "-"));
    svc.workspace
        .create(&target, &branch, &format!("{UPSTREAM_REMOTE}/HEAD"))
        .await
        .map_err(|e| fail(format!("cannot create worktree for {repo}: {e:#}")))
}

/// Run a single cron job: log, execute, finish.
async fn run_job(svc: &Services, job: &CronJob) -> Result<()> {
    log(&format!("cron: running '{}'", job.name));
    let log_id = svc.store.cron_log_start(job.id)?;
    let dir = match working_dir(svc, job).await {
        Ok(d) => d,
        Err(out) => {
            let (exit_code, stdout, stderr) = out;
            svc.store
                .cron_log_finish(log_id, exit_code, &stdout, &stderr)?;
            return Ok(());
        }
    };
    let (exit_code, stdout, stderr) = match JobType::parse(&job.job_type) {
        Some(JobType::Shell) => run_shell(job, &dir).await,
        Some(JobType::Session) => run_session(svc, job, &dir).await,
        // One saved before the API refused its type.
        None => fail(format!("unknown job type: {}", job.job_type)),
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    svc.store
        .cron_log_finish(log_id, exit_code, &stdout, &stderr)?;
    if exit_code != 0 {
        log(&format!("cron: '{}' exited {exit_code}", job.name));
    }
    Ok(())
}

/// Run a shell command and capture its output.
async fn run_shell(job: &CronJob, cwd: &Path) -> Output {
    let command = job_config_str(job, "command");
    if command.is_empty() {
        return fail("no command configured");
    }
    match tokio::time::timeout(
        job_timeout(job),
        tokio::process::Command::new("sh")
            .args(["-c", command])
            .current_dir(cwd)
            .output(),
    )
    .await
    {
        Ok(Ok(output)) => {
            let code = output.status.code().unwrap_or(-1);
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            (code, stdout, stderr)
        }
        Ok(Err(e)) => fail(format!("{e:#}")),
        Err(_) => fail("timed out"),
    }
}

/// The agent a job on `repo` runs, and its MCP servers: its profile's, or
/// Wanaku's gateway (`None` for a runtime without Wanaku: the CLI keeps its
/// own configuration).
type CronAgent = (Agent, Option<McpSet>, Box<Resolved>);

/// Refuse a job on an account without usage left: it runs on its next time.
fn within_limit(svc: &Services, resolved: &Resolved) -> Result<(), Output> {
    match svc.limit_on(resolved) {
        Ok(None) => Ok(()),
        Ok(Some(limit)) => {
            let until = svc.settings.daemon.local_time(limit.until);
            let name = limit.logged_name();
            let said = limit.said();
            Err(fail(format!(
                "{name} hit its usage limit, which holds until {until}: {said}"
            )))
        }
        Err(e) => Err(fail(format!("{e:#}"))),
    }
}

/// Resolve the agent for a project.
fn resolve_agent(svc: &Services, repo: &str) -> Result<CronAgent, Output> {
    let project = svc
        .settings
        .project(repo)
        .ok_or_else(|| fail(format!("{repo} is not a configured project")))?;
    let name = svc
        .default_agent(project)
        .unwrap_or_else(|_| project.agent.clone());
    // A profile as much as a runtime: its model and its account's sign-in.
    let resolved = svc
        .resolve(&name)
        .map_err(|e| fail(format!("agent '{name}': {e:#}")))?;
    match svc.account_refusal(project, &resolved.account) {
        Ok(None) => {}
        Ok(Some(why)) => return Err(fail(format!("agent '{name}' cannot run on {repo}: {why}"))),
        Err(e) => return Err(fail(format!("{e:#}"))),
    }
    within_limit(svc, &resolved)?;
    let agent = Agent::new(resolved.settings.clone());
    // The servers a ticket's turn would get.
    let choice = svc
        .mcp_choice(&resolved, &agent, repo, &[])
        .map_err(|e| fail(format!("{e:#}")))?;
    let launches = choice.map(|c| {
        for (server, why) in &c.left_out {
            log(&format!(
                "cron: {repo}: MCP server {server} left out: {why}"
            ));
        }
        c.set
    });
    Ok((agent, launches, Box::new(resolved)))
}

/// Run an agent turn and return the captured output.
async fn exec_agent(
    svc: &Services,
    job: &CronJob,
    (agent, mcp, resolved): CronAgent,
    prompt: &str,
    cwd: &Path,
) -> Output {
    let turn = Turn {
        prompt,
        mcp: mcp.as_ref(),
        ..Turn::default()
    };
    let place = Workplace::new(cwd, job_timeout(job));
    let mut text = String::new();
    let result = agent
        .run(&turn, place, &mut |event| {
            if let AgentEvent::Text(t) = event {
                text.push_str(t);
                text.push('\n');
            }
        })
        .await;
    if let Ok(ended) = &result
        && let Some(hit) = ended.limited()
        && let Err(e) = svc.record_limit(&resolved, hit)
    {
        // The next turn on the account finds the limit again.
        log(&format!("cron: cannot record the usage limit: {e:#}"));
    }
    finish_agent(result, text)
}

fn finish_agent(result: Result<crate::agent::TurnResult>, mut text: String) -> Output {
    match result {
        Ok(r) => {
            if !r.text.is_empty() && text.is_empty() {
                text = r.text;
            }
            let code = match r.exit {
                Some(crate::process::Exit::Code(c)) => c,
                _ if r.is_error => 1,
                _ => 0,
            };
            (code, text, r.stderr)
        }
        Err(e) => (1, text, format!("{e:#}")),
    }
}

/// Run an agent session with a prompt against a project.
async fn run_session(svc: &Services, job: &CronJob, cwd: &Path) -> Output {
    let prompt = job_config_str(job, "prompt");
    if prompt.is_empty() {
        return fail("no prompt configured");
    }
    let repo = job_config_str(job, "repo");
    if repo.is_empty() {
        return fail("no repo configured");
    }
    let agent = match resolve_agent(svc, repo) {
        Ok(a) => a,
        Err(out) => return out,
    };
    exec_agent(svc, job, agent, prompt, cwd).await
}

/// Whether `schedule` is due at `now`, to the minute.
fn is_due(schedule: &str, now: &chrono::DateTime<chrono::Utc>) -> bool {
    use chrono::Datelike;
    use chrono::Timelike;
    let fields: Vec<&str> = schedule.split_whitespace().collect();
    if fields.len() != 5 {
        return false;
    }
    let values = [
        now.minute(),
        now.hour(),
        now.day(),
        now.month(),
        now.weekday().num_days_from_sunday(),
    ];
    fields
        .iter()
        .zip(values.iter())
        .all(|(field, value)| matches_field(field, *value))
}

/// The first minute after `from` when `schedule` is due, looking a year and
/// a day ahead; `None` for an expression that is not due in that time.
pub fn next_run(
    schedule: &str,
    from: &chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::{Datelike, Duration, Timelike};
    let fields: Vec<&str> = schedule.split_whitespace().collect();
    let [minute, hour, day, month, weekday] = fields.as_slice() else {
        return None;
    };
    let start = from.with_second(0)?.with_nanosecond(0)? + Duration::minutes(1);
    let mut date = start.date_naive();
    for _ in 0..367 {
        let day_due = matches_field(day, date.day())
            && matches_field(month, date.month())
            && matches_field(weekday, date.weekday().num_days_from_sunday());
        if day_due {
            for h in (0..24).filter(|h| matches_field(hour, *h)) {
                for m in (0..60).filter(|m| matches_field(minute, *m)) {
                    let at = date.and_hms_opt(h, m, 0)?.and_utc();
                    if at >= start {
                        return Some(at);
                    }
                }
            }
        }
        date = date.succ_opt()?;
    }
    None
}

/// Whether one cron field matches a value.
fn matches_field(field: &str, value: u32) -> bool {
    if field == "*" {
        return true;
    }
    if let Some(step) = field.strip_prefix("*/") {
        return step
            .parse::<u32>()
            .is_ok_and(|s| s > 0 && value.is_multiple_of(s));
    }
    for part in field.split(',') {
        if let Some((lo, hi)) = part.split_once('-') {
            if let (Ok(lo), Ok(hi)) = (lo.parse::<u32>(), hi.parse::<u32>())
                && value >= lo
                && value <= hi
            {
                return true;
            }
        } else if part.parse::<u32>().is_ok_and(|v| v == value) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn utc(
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
    ) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc
            .with_ymd_and_hms(year, month, day, hour, minute, 0)
            .unwrap()
    }

    #[tokio::test]
    async fn an_agent_job_runs_the_projects_profile_on_its_account_only() {
        use crate::agents::{AccountSpec, ProfileSpec, SignInMethod};
        let fake = crate::testing::Fake::new("").await;
        let svc = &fake.svc;
        let account = AccountSpec {
            name: "Work".into(),
            driver: crate::settings::DriverKind::Claude,
            method: SignInMethod::Browser,
        };
        svc.store.create_account(&account).unwrap();
        let profile = svc
            .store
            .create_profile(&ProfileSpec {
                name: "Engineer".into(),
                role: "senior-software-engineer".into(),
                runtime: "claude".into(),
                account: Some("work".into()),
                ..ProfileSpec::default()
            })
            .unwrap();
        crate::actions::choose_default_agent(svc, "me/app", Some(&profile.key)).unwrap();
        // A profile resolves as much as a runtime does.
        assert!(resolve_agent(svc, "me/app").is_ok());
        // Its account, limited to another project, does not run here.
        fake.store_project("me/other");
        svc.store
            .set_account_projects("work", &["me/other".into()])
            .unwrap();
        let (code, _, why) = resolve_agent(svc, "me/app").unwrap_err();
        assert_eq!(code, 1);
        assert!(why.contains("only for me/other"), "{why}");
    }

    #[tokio::test]
    async fn an_agent_job_does_not_run_on_an_account_out_of_usage() {
        let fake = crate::testing::Fake::new("").await;
        let svc = &fake.svc;
        let (_, _, resolved) = resolve_agent(svc, "me/app").unwrap();
        let hit = crate::agent::Limit {
            message: "You've hit your limit".into(),
            resets_at: None,
        };
        svc.record_limit(&resolved, &hit).unwrap();
        let (code, _, why) = resolve_agent(svc, "me/app").unwrap_err();
        assert_eq!(code, 1);
        assert!(why.contains("hit its usage limit"), "{why}");
        assert!(why.ends_with(": You've hit your limit"), "{why}");
    }

    #[tokio::test]
    async fn a_usage_limit_is_told_in_the_chosen_time_zone() {
        let fake = crate::testing::Fake::new("").await;
        let zone = serde_json::json!({ "timezone": "Asia/Kolkata" });
        let zone = zone.as_object().unwrap().clone();
        crate::configure::save_policy(&fake.svc, zone).unwrap();
        let live = crate::live::Live::new(Services::clone(&fake.svc));
        let svc = live.reload().unwrap();
        let (_, _, resolved) = resolve_agent(&svc, "me/app").unwrap();
        let resets = chrono::Utc::now() + chrono::Duration::hours(2);
        let hit = crate::agent::Limit {
            message: "You've hit your 5-hour limit · resets 5pm (UTC)".into(),
            resets_at: Some(resets),
        };
        svc.record_limit(&resolved, &hit).unwrap();
        let (_, _, why) = resolve_agent(&svc, "me/app").unwrap_err();
        let local = resets.with_timezone(&chrono_tz::Asia::Kolkata);
        let local = local.format("%Y-%m-%d %H:%M (Asia/Kolkata)").to_string();
        // Which limit it was stays; its reset, in the CLI's zone, goes.
        let told = format!("holds until {local}: You've hit your 5-hour limit");
        assert!(why.ends_with(&told), "{why}");
        assert!(!why.contains("UTC"), "{why}");
    }

    #[tokio::test]
    async fn an_agent_job_gets_its_profiles_mcp_servers() {
        use crate::agents::ProfileSpec;
        let fake = crate::testing::Fake::new("").await;
        let svc = &fake.svc;
        let role = "senior-software-engineer".to_owned();
        let fetch = crate::mcp::McpServerSpec {
            name: "Fetch".into(),
            command: "npx".into(),
            ..crate::mcp::McpServerSpec::default()
        };
        svc.store
            .create_mcp_server(&fetch, None, std::slice::from_ref(&role))
            .unwrap();
        // A runtime keeps the CLI's own servers.
        fake.choose_runtime();
        let (_, mcp, _) = resolve_agent(svc, "me/app").unwrap();
        assert!(mcp.is_none());
        let profile = svc
            .store
            .create_profile(&ProfileSpec {
                name: "Engineer".into(),
                role,
                runtime: "claude".into(),
                ..ProfileSpec::default()
            })
            .unwrap();
        crate::actions::choose_default_agent(svc, "me/app", Some(&profile.key)).unwrap();
        let (_, mcp, _) = resolve_agent(svc, "me/app").unwrap();
        let keys: Vec<String> = mcp.unwrap().launches.into_iter().map(|l| l.key).collect();
        assert_eq!(keys, ["fetch"]);
    }

    #[test]
    fn finds_the_next_run() {
        let next = |s: &str, at| next_run(s, &at).map(|d| d.to_rfc3339());
        let at = utc(2026, 1, 1, 3, 0);
        assert_eq!(
            next("0 3 * * *", at),
            Some("2026-01-02T03:00:00+00:00".into())
        );
        assert_eq!(
            next("*/15 * * * *", at),
            Some("2026-01-01T03:15:00+00:00".into())
        );
        // 2026-01-01 is a Thursday: the next Monday is the 5th.
        assert_eq!(
            next("0 9 * * 1", at),
            Some("2026-01-05T09:00:00+00:00".into())
        );
        assert_eq!(next("0 0 30 2 *", at), None);
        assert_eq!(next("not a schedule", at), None);
    }

    #[test]
    fn every_minute() {
        assert!(is_due("* * * * *", &utc(2026, 1, 1, 0, 0)));
        assert!(is_due("* * * * *", &utc(2026, 6, 15, 12, 30)));
    }

    #[test]
    fn exact_minute_and_hour() {
        assert!(is_due("0 3 * * *", &utc(2026, 1, 1, 3, 0)));
        assert!(!is_due("0 3 * * *", &utc(2026, 1, 1, 4, 0)));
        assert!(!is_due("0 3 * * *", &utc(2026, 1, 1, 3, 1)));
    }

    #[test]
    fn step_expression() {
        assert!(is_due("0 */6 * * *", &utc(2026, 1, 1, 0, 0)));
        assert!(is_due("0 */6 * * *", &utc(2026, 1, 1, 6, 0)));
        assert!(is_due("0 */6 * * *", &utc(2026, 1, 1, 12, 0)));
        assert!(!is_due("0 */6 * * *", &utc(2026, 1, 1, 7, 0)));
    }

    #[test]
    fn day_of_week() {
        assert!(is_due("0 9 * * 1", &utc(2026, 1, 5, 9, 0)));
        assert!(!is_due("0 9 * * 1", &utc(2026, 1, 6, 9, 0)));
    }

    #[test]
    fn comma_separated() {
        assert!(is_due("0,30 * * * *", &utc(2026, 1, 1, 0, 0)));
        assert!(is_due("0,30 * * * *", &utc(2026, 1, 1, 0, 30)));
        assert!(!is_due("0,30 * * * *", &utc(2026, 1, 1, 0, 15)));
    }

    #[test]
    fn range() {
        assert!(is_due("* 9-17 * * *", &utc(2026, 1, 1, 9, 0)));
        assert!(is_due("* 9-17 * * *", &utc(2026, 1, 1, 17, 0)));
        assert!(!is_due("* 9-17 * * *", &utc(2026, 1, 1, 18, 0)));
    }

    #[test]
    fn invalid_schedule() {
        assert!(!is_due("not cron", &utc(2026, 1, 1, 0, 0)));
        assert!(!is_due("", &utc(2026, 1, 1, 0, 0)));
    }

    #[test]
    fn field_matching() {
        assert!(matches_field("*", 42));
        assert!(matches_field("42", 42));
        assert!(!matches_field("43", 42));
        assert!(matches_field("*/5", 15));
        assert!(!matches_field("*/5", 13));
        assert!(matches_field("1,5,10", 5));
        assert!(!matches_field("1,5,10", 3));
        assert!(matches_field("1-5", 3));
        assert!(!matches_field("1-5", 6));
    }
}
