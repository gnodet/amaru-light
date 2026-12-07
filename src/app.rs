//! Wiring the daemon's parts together from the settings.

use crate::{
    db::Store,
    forge::{
        TicketSource, Trackers,
        github::GitHub,
        jira::{Curl, Jira},
    },
    lifecycle::Services,
    live::{Live, MakeSource},
    prompts::Prompts,
    settings::Settings,
    worktree::Workspace,
};
use anyhow::Result;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// Build the services for a daemon file.
pub fn services(config: &Path) -> Result<Arc<Services>> {
    Ok(live(Some(config))?.current())
}

/// Where the daemon keeps its state without a daemon file:
/// `$XDG_DATA_HOME/amaru`, else `~/.local/share/amaru`.
pub fn default_home() -> PathBuf {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("amaru")
}

/// A variable of the daemon's environment, when set and not empty.
pub fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// Read the daemon file, when there is one, and build live services that
/// also take the settings stored from the web page.
pub fn live(config: Option<&Path>) -> Result<Arc<Live>> {
    let file = Settings::bootstrap(config, &default_home(), &env)?;
    let state = file.state_dir();
    let github = Arc::new(GitHub::new(file.daemon.gh.clone()));
    let http = Arc::new(Curl::default());
    let tracker_github = Arc::clone(&github);
    let make_source: MakeSource =
        Box::new(move |settings| trackers(settings, &tracker_github, &http));
    let svc = Services {
        store: Arc::new(Store::open(&state.join("amaru.db"))?),
        workspace: Workspace::new(&state),
        prompts: Prompts::new(Some(file.base_dir.join("prompts")).filter(|d| d.is_dir())),
        source: make_source(&file),
        forge: github,
        settings: Arc::new(file.clone()),
        sign_ins: Arc::default(),
    };
    let live = Live::with_sources(svc, file, make_source);
    let svc = live.reload()?;
    // A daemon that already has projects needs no first setup.
    if !svc.settings.projects.is_empty() {
        svc.store.complete_setup("existing")?;
    }
    Ok(live)
}

/// The ticket trackers of the projects: Jira where a project has it, the
/// tests' source repository where tickets come from another one, else
/// GitHub.
fn trackers(settings: &Settings, github: &Arc<GitHub>, http: &Arc<Curl>) -> Arc<dyn TicketSource> {
    let mut trackers = Trackers::new(Arc::clone(github) as Arc<dyn TicketSource>);
    for project in &settings.projects {
        if let Some(jira) = &project.jira {
            let source = Arc::new(Jira::new(jira.clone(), http.clone()));
            trackers = trackers.with(&project.repo, source);
        }
        if let Some(from) = &project.tickets_from {
            let source = Arc::new((**github).clone().with_pull_requests());
            trackers = trackers.redirect(&project.repo, from, source);
        }
    }
    Arc::new(trackers)
}

/// Split `owner/name#42`, or the issue's GitHub URL, into the repository
/// and the issue number.
pub fn parse_issue(text: &str) -> Option<(String, u64)> {
    let text = text.trim();
    let (repo, number) = match text.strip_prefix("https://github.com/") {
        Some(path) => path.trim_end_matches('/').split_once("/issues/")?,
        None => text.split_once('#')?,
    };
    let number = number.parse().ok()?;
    let mut parts = repo.split('/');
    let well_formed = parts.next().is_some_and(|p| !p.is_empty())
        && parts.next().is_some_and(|p| !p.is_empty())
        && parts.next().is_none();
    well_formed.then(|| (repo.to_owned(), number))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_issue_references() {
        assert_eq!(parse_issue("me/app#42"), Some(("me/app".into(), 42)));
        assert_eq!(parse_issue("app#42"), None);
        assert_eq!(parse_issue("me/app#x"), None);
        assert_eq!(
            parse_issue(" https://github.com/me/app/issues/7/ "),
            Some(("me/app".into(), 7))
        );
        assert_eq!(parse_issue("https://github.com/me/app/pull/7"), None);
        assert_eq!(parse_issue("https://github.com/me/app/x/issues/7"), None);
    }

    #[test]
    fn builds_services_from_the_examples() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/daemon.yaml");
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("daemon.yaml");
        std::fs::copy(&path, &copy).unwrap();
        std::fs::copy(
            path.with_file_name("project.yaml"),
            dir.path().join("project.yaml"),
        )
        .unwrap();
        let svc = services(&copy).unwrap();
        assert_eq!(svc.settings.projects.len(), 1);
        assert!(dir.path().join("data/amaru.db").exists());
    }
}
