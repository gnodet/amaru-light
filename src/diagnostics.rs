//! Whether the daemon has what it needs to work: the tools, GitHub access,
//! a signed-in runtime, a project and the prompt guard.
//!
//! `amaru doctor` prints these checks; the web page's setup shows them.

use crate::{
    forge::{Clients, Forge, TicketSource, Trackers, github::GitHub},
    login, process,
    settings::Settings,
};
use amaru_support::http::Curl;
use serde::Serialize;
use std::{sync::Arc, time::Duration};

/// How a check came out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    /// Works, but needs a look.
    Warn,
    /// The daemon cannot work until it is fixed.
    Fail,
    /// Turned off.
    Off,
}

/// One check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Check {
    /// `git`, `github`, `bot`, `runtime:<name>`, `runtimes`, `projects`,
    /// `jira:<key>`, `fork_issues:<repo>`, `guard` or `settings`.
    pub id: String,
    pub label: String,
    pub status: Status,
    pub detail: String,
}

impl Check {
    pub(crate) fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        status: Status,
        detail: &str,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            status,
            detail: detail.lines().next().unwrap_or_default().trim().to_owned(),
        }
    }
}

/// Whether nothing failed.
pub fn ready(checks: &[Check]) -> bool {
    checks.iter().all(|c| c.status != Status::Fail)
}

/// Run a tool; its first line of output, or why it failed.
async fn probe(program: &str, args: &[&str]) -> Result<String, String> {
    let cwd = std::env::temp_dir();
    process::capture(program, args, &cwd, Duration::from_secs(30))
        .await
        .map(|out| out.lines().next().unwrap_or("ok").to_owned())
        .map_err(|e| format!("{e:#}"))
}

fn outcome(id: &str, label: &str, result: Result<String, String>) -> Check {
    match result {
        Ok(text) => Check::new(id, label, Status::Ok, &text),
        Err(text) => Check::new(id, label, Status::Fail, &text),
    }
}

/// Every check, in the order a person sets things up.
pub async fn run(settings: &Settings, forge: &dyn Forge) -> Vec<Check> {
    let mut checks = vec![outcome("git", "Git", probe("git", &["--version"]).await)];
    checks.extend(github(settings).await);
    checks.extend(runtimes(settings).await);
    checks.push(projects(settings));
    checks.extend(trackers(settings).await);
    checks.extend(fork_issues(settings, forge).await);
    checks.push(guard(settings).await);
    for problem in &settings.sources.problems {
        checks.push(Check::new(
            "settings",
            "Stored settings",
            Status::Warn,
            problem,
        ));
    }
    checks
}

/// GitHub access through `gh`, and the account it acts as.
async fn github(settings: &Settings) -> Vec<Check> {
    let gh = &settings.daemon.gh;
    let auth = probe(gh, &["auth", "status"]).await;
    let ok = auth.is_ok();
    let mut checks = vec![outcome("github", "GitHub access", auth)];
    if !ok {
        return checks;
    }
    let login = probe(gh, &["api", "user", "--jq", ".login"]).await;
    let configured = settings.daemon.bot_login.as_deref();
    checks.push(match (login, configured) {
        (Ok(login), Some(bot)) if !login.eq_ignore_ascii_case(bot) => {
            let detail = format!("gh acts as {login}, but bot_login is {bot}");
            Check::new("bot", "Bot account", Status::Warn, &detail)
        }
        (Ok(login), _) => Check::new("bot", "Bot account", Status::Ok, &login),
        (Err(e), _) => Check::new("bot", "Bot account", Status::Warn, &e),
    });
    checks
}

async fn runtimes(settings: &Settings) -> Vec<Check> {
    let agents = &settings.daemon.agents;
    if agents.is_empty() {
        let detail = "no runtime yet: add an agent CLI";
        return vec![Check::new("runtimes", "Runtimes", Status::Fail, detail)];
    }
    let mut checks = Vec::new();
    for (name, agent) in agents {
        let label = format!("Runtime {name}");
        let id = format!("runtime:{name}");
        if let Err(e) = probe(&agent.command, &["--version"]).await {
            checks.push(Check::new(id, label, Status::Fail, &e));
            continue;
        }
        let found = login::readiness(agent).await;
        let status = if found.ready {
            Status::Ok
        } else {
            Status::Fail
        };
        checks.push(Check::new(id, label, status, &found.detail));
    }
    checks
}

fn projects(settings: &Settings) -> Check {
    match settings.projects.len() {
        0 => Check::new("projects", "Projects", Status::Fail, "no project yet"),
        n => {
            let detail = format!("{n} project(s)");
            Check::new("projects", "Projects", Status::Ok, &detail)
        }
    }
}

/// Reach every server, apart from GitHub, that the projects' trackers sign
/// in to.
async fn trackers(settings: &Settings) -> Vec<Check> {
    let clients = Clients {
        github: Arc::new(GitHub::new(settings.daemon.gh.clone())),
        http: Arc::new(Curl),
    };
    let mut checks = Vec::new();
    for project in &settings.projects {
        let provider = project.provider();
        let Some(account) = provider.account() else {
            continue;
        };
        let id = format!("{}:{}", account.id, account.project);
        let github = Arc::clone(&clients.github) as Arc<dyn TicketSource>;
        // The project's own tracker, whatever else reads the same repository.
        let source = provider.connect(Trackers::new(github), &project.repo, &clients);
        let result = match source.check_access(&project.repo).await {
            Ok(found) => Ok(found.unwrap_or_default()),
            Err(e) => Err(format!("{e:#}")),
        };
        checks.push(outcome(&id, &account.label(), result));
    }
    checks
}

/// Whether the fork of each project that takes its issues
/// (`intake.fork_issues`) has issues turned on: GitHub turns them off on a
/// new fork, and then the fork has none to take.
async fn fork_issues(settings: &Settings, forge: &dyn Forge) -> Vec<Check> {
    let mut checks = Vec::new();
    for project in settings.projects.iter().filter(|p| p.intake.fork_issues) {
        let Some(fork) = project.fork.as_deref() else {
            continue;
        };
        let id = format!("fork_issues:{fork}");
        let label = format!("Issues of {fork}");
        checks.push(match forge.issues_enabled(fork).await {
            Ok(true) => Check::new(id, label, Status::Ok, "on"),
            Ok(false) => {
                let detail = format!(
                    "issues are off on {fork}: turn them on in its settings, or fork_issues finds nothing"
                );
                Check::new(id, label, Status::Warn, &detail)
            }
            Err(e) => Check::new(id, label, Status::Warn, &format!("{e:#}")),
        });
    }
    checks
}

async fn guard(settings: &Settings) -> Check {
    let guard = &settings.daemon.guard;
    if !guard.enabled {
        let detail = "off: any issue text reaches the agent";
        return Check::new("guard", "Prompt guard", Status::Off, detail);
    }
    outcome(
        "guard",
        "Prompt guard",
        probe(&guard.command, &["--version"]).await,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_empty_daemon_is_not_ready() {
        let home = tempfile::tempdir().unwrap();
        let mut settings = Settings::empty(home.path());
        settings.daemon.guard.enabled = false;
        settings.daemon.gh = "/nonexistent/gh".into();
        let forge = crate::testing::FakeForge::default();
        let checks = run(&settings, &forge).await;
        let status = |id: &str| checks.iter().find(|c| c.id == id).map(|c| c.status);
        assert_eq!(status("github"), Some(Status::Fail));
        assert_eq!(status("bot"), None);
        assert_eq!(status("runtimes"), Some(Status::Fail));
        assert_eq!(status("projects"), Some(Status::Fail));
        assert_eq!(status("guard"), Some(Status::Off));
        assert!(!ready(&checks));
    }

    /// Each project's own server is reached, also when two projects share a
    /// repository, and a project on GitHub adds no check.
    #[tokio::test]
    async fn reaches_the_jira_server_of_every_project() {
        let home = tempfile::tempdir().unwrap();
        let mut settings = Settings::empty(home.path());
        let jira = |key: &str| {
            format!(
                "repo: me/app\nagent: a\njira: {{url: 'http://127.0.0.1:1/{key}', project: {key}, token_env: AMARU_TEST_NO_SUCH_TOKEN}}\n"
            )
        };
        let projects = [jira("ONE"), "repo: me/lib\nagent: a\n".into(), jira("TWO")];
        settings.projects = projects
            .iter()
            .map(|yaml| serde_yaml::from_str(yaml).unwrap())
            .collect();
        let checks = trackers(&settings).await;
        let ids: Vec<&str> = checks.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["jira:ONE", "jira:TWO"]);
        assert_eq!(checks[0].label, "Jira ONE");
        for (check, key) in checks.iter().zip(["ONE", "TWO"]) {
            assert_eq!(check.status, Status::Fail);
            let server = format!("http://127.0.0.1:1/{key}/rest");
            assert!(check.detail.contains(&server), "{}", check.detail);
        }
    }

    #[tokio::test]
    async fn says_when_a_fork_with_issues_to_take_has_them_off() {
        let home = tempfile::tempdir().unwrap();
        let mut settings = Settings::empty(home.path());
        let project = "repo: me/app\nagent: claude\nfork: bot/app\nintake: {fork_issues: true}\n";
        settings
            .projects
            .push(serde_yaml::from_str(project).unwrap());
        let forge = crate::testing::FakeForge::default();
        forge.state().issues_disabled.push("bot/app".into());
        let checks = fork_issues(&settings, &forge).await;
        let check = &checks[0];
        assert_eq!(check.id, "fork_issues:bot/app");
        assert_eq!(check.status, Status::Warn);
        assert_eq!(
            check.detail,
            "issues are off on bot/app: turn them on in its settings, or fork_issues finds nothing"
        );
        forge.state().issues_disabled.clear();
        let checks = fork_issues(&settings, &forge).await;
        assert_eq!(checks[0].status, Status::Ok);
    }
}
