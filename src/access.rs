//! Whether the daemon can reach what one project needs: its GitHub
//! repository, the repository it pushes to, the account `gh` acts as, and
//! its Jira project.
//!
//! The web page runs it after a project is saved and when a person clicks
//! "Test connection", never per turn: it costs one to three `gh` calls (one
//! more for a fork, one more when `bot_login` is set), plus one Jira call
//! for a Jira project. It goes through the services' forge and trackers, so
//! it signs in exactly as the daemon does when it claims a ticket.

use crate::{
    diagnostics::{Check, Status},
    lifecycle::Services,
    settings::ProjectSettings,
};
use serde::Serialize;

/// The last access check of a project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AccessReport {
    /// When it ran, as an RFC 3339 time.
    pub checked_at: String,
    pub checks: Vec<Check>,
}

/// Check one project's access now.
pub async fn check(svc: &Services, project: &ProjectSettings) -> AccessReport {
    let mut checks = github(svc, project).await;
    if let Some(check) = jira(svc, project).await {
        checks.push(check);
    }
    AccessReport {
        checked_at: crate::db::now(),
        checks,
    }
}

/// What a check depends on: the project's settings and the bot account.
/// A report describes these only; once they change it is stale.
pub fn fingerprint(svc: &Services, project: &ProjectSettings) -> String {
    let settings = serde_json::to_string(project).unwrap_or_default();
    let bot = svc.settings.daemon.bot_login.as_deref().unwrap_or_default();
    format!("{bot}\n{settings}")
}

/// A check that started: its number and what it checked.
#[derive(Clone, Debug)]
pub struct Started {
    seq: u64,
    of: String,
}

/// The last report of each project, by lowercase repository, with the
/// number of the check that made it and what it checked. A check keeps its
/// report only when it started after every check and change already
/// recorded, so a slow, older check never replaces a newer one, and a
/// report is shown only while its project's settings are the ones checked.
#[derive(Debug, Default)]
pub struct Reports {
    next: u64,
    /// Checks numbered at or below this one started before a change to
    /// every project (a secret).
    floor: u64,
    by_repo: std::collections::HashMap<String, Kept>,
}

#[derive(Debug)]
struct Kept {
    /// Checks numbered at or below this one are older than the report, or
    /// than the change that dropped it.
    seq: u64,
    of: String,
    report: Option<AccessReport>,
}

impl Reports {
    /// Number a check of the settings `of`, as it starts.
    pub const fn start(&mut self, of: String) -> Started {
        self.next += 1;
        Started { seq: self.next, of }
    }

    /// Keep `report` from the check `started`, unless a newer check or a
    /// change came since, or the settings `now` are no longer the ones
    /// checked (`None`: the project is gone). Says whether it was kept.
    pub fn finish(
        &mut self,
        repo: &str,
        started: Started,
        now: Option<&str>,
        report: AccessReport,
    ) -> bool {
        let repo = repo.to_lowercase();
        let newer = started.seq <= self.floor
            || self
                .by_repo
                .get(&repo)
                .is_some_and(|k| k.seq >= started.seq);
        if newer || now != Some(started.of.as_str()) {
            return false;
        }
        let kept = Kept {
            seq: started.seq,
            of: started.of,
            report: Some(report),
        };
        self.by_repo.insert(repo, kept);
        true
    }

    /// The report of `repo`, while its settings are still `now`.
    pub fn get(&self, repo: &str, now: &str) -> Option<AccessReport> {
        let kept = self.by_repo.get(&repo.to_lowercase())?;
        (kept.of == now).then(|| kept.report.clone()).flatten()
    }

    /// Drop the report of `repo`, and the result of every check of it that
    /// is still running: its settings changed, or it was removed.
    pub fn forget(&mut self, repo: &str) {
        self.next += 1;
        let kept = Kept {
            seq: self.next,
            of: String::new(),
            report: None,
        };
        self.by_repo.insert(repo.to_lowercase(), kept);
    }

    /// Drop every report, and the result of every running check: a secret,
    /// such as a token, changed.
    pub fn forget_all(&mut self) {
        self.next += 1;
        self.floor = self.next;
        self.by_repo.clear();
    }
}

fn error_text(e: &anyhow::Error) -> String {
    format!("{e:#}")
}

async fn github(svc: &Services, project: &ProjectSettings) -> Vec<Check> {
    let forge = svc.forge.as_ref();
    let upstream = forge.repo_access(&project.repo).await;
    let mut checks = vec![repo_check(&project.repo, &upstream)];
    let push = match (&project.fork, upstream) {
        (None, Ok(Some(push))) => Some(push_check(&project.repo, Ok(Some(push)), false)),
        (None, _) => None,
        (Some(fork), _) => Some(push_check(fork, forge.repo_access(fork).await, true)),
    };
    checks.extend(push);
    if let Some(bot) = svc.settings.daemon.bot_login.as_deref() {
        checks.push(bot_check(bot, forge.login().await));
    }
    checks
}

/// Whether `gh` can read the project's repository.
fn repo_check(repo: &str, access: &anyhow::Result<Option<bool>>) -> Check {
    let label = "GitHub repository";
    match access {
        Ok(Some(_)) => Check::new("github:repo", label, Status::Ok, repo),
        Ok(None) => {
            let detail = format!("{repo} not found, or the GitHub token cannot see it");
            Check::new("github:repo", label, Status::Fail, &detail)
        }
        Err(e) => Check::new("github:repo", label, Status::Fail, &error_text(e)),
    }
}

/// Whether the bot can push to `to`: the fork, or the repository itself.
fn push_check(to: &str, access: anyhow::Result<Option<bool>>, fork: bool) -> Check {
    let (status, detail) = match access {
        Ok(Some(true)) => (Status::Ok, format!("can push to {to}")),
        Ok(Some(false)) if fork => (Status::Fail, format!("cannot push to the fork {to}")),
        Ok(Some(false)) => (
            Status::Fail,
            format!("cannot push to {to}: set a fork, or give the bot write access"),
        ),
        Ok(None) => (
            Status::Warn,
            format!("the fork {to} does not exist yet: it is created on the first ticket"),
        ),
        Err(e) => (Status::Fail, error_text(&e)),
    };
    Check::new("github:push", "Push access", status, &detail)
}

/// Whether `gh` acts as the configured bot account.
fn bot_check(bot: &str, login: anyhow::Result<String>) -> Check {
    let label = "Bot account";
    match login {
        Ok(login) if login.eq_ignore_ascii_case(bot) => {
            Check::new("github:bot", label, Status::Ok, &login)
        }
        Ok(login) => {
            let detail = format!("gh acts as {login}, but bot_login is {bot}");
            Check::new("github:bot", label, Status::Warn, &detail)
        }
        Err(e) => Check::new("github:bot", label, Status::Warn, &error_text(&e)),
    }
}

async fn jira(svc: &Services, project: &ProjectSettings) -> Option<Check> {
    let config = project.jira.as_ref()?;
    let label = format!("Jira {}", config.project);
    Some(match svc.source.check_access(&project.repo).await {
        Ok(Some(text)) => Check::new("jira", label, Status::Ok, &text),
        Ok(None) => Check::new(
            "jira",
            label,
            Status::Warn,
            "the Jira tracker is not loaded",
        ),
        Err(e) => {
            let detail = with_hint(&error_text(&e), sends_basic(config));
            Check::new("jira", label, Status::Fail, &detail)
        }
    })
}

/// A Jira error, with what to do when it refused a sign-in sent as Basic
/// auth (`basic`: a user and a token were set). Jira Server and Data Center,
/// such as the ASF's, take a personal access token only as a bearer token;
/// Jira Cloud takes an API token only as a Basic auth password, so the hint
/// is a condition, not an order. The hint goes on the first line, which is
/// what a [`Check`] shows; without it the error is left as it is.
pub fn with_hint(error: &str, basic: bool) -> String {
    if !(basic && refused(error)) {
        return error.to_owned();
    }
    let first = error.lines().next().unwrap_or_default().trim();
    format!(
        "{first} (if the token is a personal access token, remove jira.user: \
         Jira Server and Data Center take it as a bearer token)"
    )
}

/// Whether the client signs in to Jira with Basic auth: it does only with a
/// user and a token. Without a token it reads anonymously.
pub fn sends_basic(config: &crate::settings::JiraSettings) -> bool {
    config.user.is_some() && config.token().is_some()
}

/// Whether a Jira error says the server refused the credentials.
fn refused(error: &str) -> bool {
    error.contains("AUTHENTICATION_DENIED")
        || ["401", "403"].iter().any(|code| {
            error.match_indices(code).any(|(at, _)| {
                let before = error[..at].chars().next_back();
                let after = error[at + code.len()..].chars().next();
                !before.is_some_and(|c| c.is_ascii_alphanumeric())
                    && !after.is_some_and(|c| c.is_ascii_alphanumeric())
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        forge::{Issue, Selector, TicketSource, Trackers},
        testing::Fake,
    };
    use anyhow::Result;
    use async_trait::async_trait;
    use std::sync::Arc;

    /// A tracker whose sign-in answers with `answer`.
    struct Tracker(Result<Option<String>, String>);

    #[async_trait]
    impl TicketSource for Tracker {
        async fn eligible(&self, _: &str, _: &Selector) -> Result<Vec<Issue>> {
            Ok(Vec::new())
        }
        async fn milestone(&self, _: &str, _: &str) -> Result<Vec<Issue>> {
            Ok(Vec::new())
        }
        async fn issue(&self, _: &str, _: u64) -> Result<Issue> {
            anyhow::bail!("not needed")
        }
        async fn comment(&self, _: &str, _: u64, _: &str) -> Result<()> {
            Ok(())
        }
        async fn add_label(&self, _: &str, _: u64, _: &str) -> Result<()> {
            Ok(())
        }
        async fn remove_label(&self, _: &str, _: u64, _: &str) -> Result<()> {
            Ok(())
        }
        async fn check_access(&self, _: &str) -> Result<Option<String>> {
            self.0.clone().map_err(|e| anyhow::anyhow!(e))
        }
    }

    fn project(yaml: &str) -> ProjectSettings {
        serde_yaml::from_str(yaml).unwrap()
    }

    fn status(report: &AccessReport, id: &str) -> Option<Status> {
        report.checks.iter().find(|c| c.id == id).map(|c| c.status)
    }

    fn detail<'a>(report: &'a AccessReport, id: &str) -> &'a str {
        let check = report.checks.iter().find(|c| c.id == id).unwrap();
        &check.detail
    }

    #[tokio::test]
    async fn a_readable_repository_with_push_is_all_ok() {
        let fake = Fake::new("").await;
        let report = check(&fake.svc, &project("repo: org/app\nagent: claude\n")).await;
        assert_eq!(status(&report, "github:repo"), Some(Status::Ok));
        assert_eq!(status(&report, "github:push"), Some(Status::Ok));
        assert_eq!(status(&report, "github:bot"), None);
        assert_eq!(status(&report, "jira"), None, "no Jira check without Jira");
        assert_eq!(fake.forge.state().login_calls, 0, "no bot_login, no call");
    }

    #[tokio::test]
    async fn an_unreadable_repository_fails() {
        let fake = Fake::new("").await;
        fake.forge.state().unreadable_repos = vec!["org/app".into()];
        let report = check(&fake.svc, &project("repo: org/app\nagent: claude\n")).await;
        assert_eq!(status(&report, "github:repo"), Some(Status::Fail));
        assert!(detail(&report, "github:repo").contains("not found"));
        assert_eq!(status(&report, "github:push"), None);
    }

    #[tokio::test]
    async fn a_forge_error_fails_with_the_error() {
        let fake = Fake::new("").await;
        fake.forge.state().can_push_error = Some("HTTP 502: bad gateway".into());
        let report = check(&fake.svc, &project("repo: org/app\nagent: claude\n")).await;
        assert_eq!(status(&report, "github:repo"), Some(Status::Fail));
        assert!(detail(&report, "github:repo").contains("HTTP 502"));
    }

    #[tokio::test]
    async fn push_goes_to_the_fork_when_there_is_one() {
        let fake = Fake::new("").await;
        let with_fork = project("repo: org/app\nfork: bot/app\nagent: claude\n");
        // The bot may push to upstream but not to its fork.
        fake.forge.state().pushable_repos = vec!["org/app".into()];
        let report = check(&fake.svc, &with_fork).await;
        assert_eq!(status(&report, "github:push"), Some(Status::Fail));
        assert!(detail(&report, "github:push").contains("bot/app"));
        // A missing fork is made on the first ticket.
        fake.forge.state().unreadable_repos = vec!["bot/app".into()];
        let report = check(&fake.svc, &with_fork).await;
        assert_eq!(status(&report, "github:push"), Some(Status::Warn));
        // Without a fork, push goes to the repository itself.
        fake.forge.state().pushable_repos = vec!["else/app".into()];
        let report = check(&fake.svc, &project("repo: org/app\nagent: claude\n")).await;
        assert_eq!(status(&report, "github:push"), Some(Status::Fail));
    }

    #[tokio::test]
    async fn a_bot_login_mismatch_warns() {
        let fake = Fake::new("").await;
        let mut svc = Services::clone(&fake.svc);
        let mut settings = svc.settings.as_ref().clone();
        settings.daemon.bot_login = Some("amaru-bot".into());
        svc.settings = Arc::new(settings);
        let plain = project("repo: org/app\nagent: claude\n");
        fake.forge.state().login = Some("someone".into());
        let report = check(&svc, &plain).await;
        assert_eq!(status(&report, "github:bot"), Some(Status::Warn));
        assert!(detail(&report, "github:bot").contains("gh acts as someone"));
        fake.forge.state().login = Some("Amaru-Bot".into());
        let report = check(&svc, &plain).await;
        assert_eq!(status(&report, "github:bot"), Some(Status::Ok));
    }

    fn with_tracker(fake: &Fake, answer: Result<Option<String>, String>) -> Services {
        let mut svc = Services::clone(&fake.svc);
        let default = Arc::clone(&svc.source);
        svc.source = Arc::new(Trackers::new(default).with("org/app", Arc::new(Tracker(answer))));
        svc
    }

    const JIRA: &str =
        "repo: org/app\nagent: claude\njira:\n  url: https://jira.example.org\n  project: APP\n";

    #[tokio::test]
    async fn a_jira_project_reports_its_sign_in() {
        let fake = Fake::new("").await;
        let svc = with_tracker(&fake, Ok(Some("signed in as bot, comments on".into())));
        let report = check(&svc, &project(JIRA)).await;
        assert_eq!(status(&report, "jira"), Some(Status::Ok));
        assert_eq!(detail(&report, "jira"), "signed in as bot, comments on");
    }

    #[tokio::test]
    async fn a_refused_basic_sign_in_hints_at_the_bearer_token() {
        let fake = Fake::new("").await;
        let error = "https://jira.example.org/rest/api/2/myself: curl: (22) The requested URL returned error: 403 AUTHENTICATION_DENIED";
        let svc = with_tracker(&fake, Err(error.into()));
        let hinted = |yaml: String| {
            let svc = &svc;
            async move {
                let report = check(svc, &project(&yaml)).await;
                assert_eq!(status(&report, "jira"), Some(Status::Fail));
                assert!(detail(&report, "jira").contains("403"));
                detail(&report, "jira").contains("remove jira.user")
            }
        };
        // A user and a token (`PATH` is always set): Basic auth was sent.
        assert!(hinted(format!("{JIRA}  user: bot\n  token_env: PATH\n")).await);
        // A user without a token signs in anonymously: no Basic auth.
        let no_token = format!("{JIRA}  user: bot\n  token_env: AMARU_TEST_NO_SUCH_TOKEN\n");
        assert!(!hinted(no_token).await);
        // A bearer token refused has no such hint.
        assert!(!hinted(format!("{JIRA}  token_env: PATH\n")).await);
    }

    fn report(at: &str) -> AccessReport {
        AccessReport {
            checked_at: at.into(),
            checks: Vec::new(),
        }
    }

    #[test]
    fn a_report_is_kept_only_from_the_newest_check_of_the_settings_now() {
        let mut reports = Reports::default();
        let old = reports.start("v1".into());
        let new = reports.start("v1".into());
        assert!(reports.finish("org/App", new, Some("v1"), report("new")));
        assert!(!reports.finish("org/app", old, Some("v1"), report("old")));
        assert_eq!(reports.get("org/app", "v1").unwrap().checked_at, "new");
        // Settings that changed since hide the report.
        assert!(reports.get("org/app", "v2").is_none());
        // A check of settings that changed while it ran is not kept.
        let stale = reports.start("v1".into());
        assert!(!reports.finish("org/app", stale, Some("v2"), report("stale")));
        let gone = reports.start("v1".into());
        assert!(!reports.finish("org/app", gone, None, report("gone")));
        // A change drops the report and every check still running.
        let running = reports.start("v1".into());
        reports.forget("org/app");
        assert!(reports.get("org/app", "v1").is_none());
        assert!(!reports.finish("org/app", running, Some("v1"), report("x")));
        let other = reports.start("w".into());
        reports.forget_all();
        assert!(!reports.finish("org/other", other, Some("w"), report("x")));
        let after = reports.start("w".into());
        assert!(reports.finish("org/other", after, Some("w"), report("y")));
    }

    #[test]
    fn only_refused_credentials_get_the_hint() {
        assert!(with_hint("returned error: 401", true).contains("jira.user"));
        assert!(with_hint("HTTP 403 Forbidden", true).contains("jira.user"));
        assert!(!with_hint("returned error: 404", true).contains("jira.user"));
        assert!(!with_hint("issue APP-4031 not found", true).contains("jira.user"));
        assert!(!with_hint("returned error: 403", false).contains("jira.user"));
        // Without the hint the error is left whole; a check shows its first
        // line, as before.
        assert_eq!(with_hint("error: 500\nbody", true), "error: 500\nbody");
    }
}
