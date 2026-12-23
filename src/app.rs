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
    let web = file.daemon.github_url();
    crate::process::share_github_host(&file.daemon.github_host);
    let github = Arc::new(GitHub::new(file.daemon.gh.clone()).with_web(web.clone()));
    let http = Arc::new(Curl::default());
    let tracker_github = Arc::clone(&github);
    let make_source: MakeSource =
        Box::new(move |settings| trackers(settings, &tracker_github, &http));
    let svc = Services {
        store: Arc::new(Store::open(&state.join("amaru.db"))?),
        workspace: Workspace::new(&state).with_url_base(&format!("{web}/")),
        prompts: Prompts::new(Some(file.base_dir.join("prompts")).filter(|d| d.is_dir())),
        source: make_source(&file),
        forge: github,
        settings: Arc::new(file.clone()),
        classifier: None,
        sign_ins: Arc::default(),
        retries: Arc::default(),
        cleaning: Arc::default(),
        wake: Arc::default(),
        wake_ids: Arc::default(),
        hub: file.daemon.hosts.enabled.then(crate::host::Hub::new),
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

/// What kind of reference the user typed, when the URL makes it clear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefHint {
    Issue,
    PullRequest,
    /// `owner/name#42` — could be either.
    Ambiguous,
}

/// A parsed reference to an issue or pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedRef {
    pub repo: String,
    pub number: u64,
    pub hint: RefHint,
}

/// What follows `web/` in `text`, when it is a URL of that GitHub instance;
/// the host is matched without regard to case.
fn url_path<'a>(text: &'a str, web: &str) -> Option<&'a str> {
    let prefix = format!("{web}/");
    text.get(..prefix.len())
        .filter(|start| start.eq_ignore_ascii_case(&prefix))
        .and_then(|_| text.get(prefix.len()..))
}

/// Split `owner/name#42`, or an issue or pull request URL of the GitHub
/// instance at `web` (`https://github.com`), into the repository, number and
/// a hint about which kind it is.
pub fn parse_reference(text: &str, web: &str) -> Option<ParsedRef> {
    let text = text.trim();
    let (repo, number, hint) = match url_path(text, web) {
        Some(path) => {
            let path = path.trim_end_matches('/');
            if let Some((repo, n)) = path.split_once("/issues/") {
                (repo, n, RefHint::Issue)
            } else if let Some((repo, n)) = path.split_once("/pull/") {
                (repo, n, RefHint::PullRequest)
            } else {
                return None;
            }
        }
        None => {
            let (repo, n) = text.split_once('#')?;
            (repo, n, RefHint::Ambiguous)
        }
    };
    let number = number.parse().ok()?;
    let mut parts = repo.split('/');
    let well_formed = parts.next().is_some_and(|p| !p.is_empty())
        && parts.next().is_some_and(|p| !p.is_empty())
        && parts.next().is_none();
    well_formed.then(|| ParsedRef {
        repo: repo.to_owned(),
        number,
        hint,
    })
}

/// Split `owner/name#42`, or the issue's URL on the GitHub instance at
/// `web`, into the repository and the issue number.
pub fn parse_issue(text: &str, web: &str) -> Option<(String, u64)> {
    let r = parse_reference(text, web)?;
    (r.hint != RefHint::PullRequest).then_some((r.repo, r.number))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GH: &str = "https://github.com";

    #[test]
    fn parses_references() {
        let r = parse_reference("me/app#42", GH).unwrap();
        assert_eq!(r.repo, "me/app");
        assert_eq!(r.number, 42);
        assert_eq!(r.hint, RefHint::Ambiguous);

        let r = parse_reference(" https://github.com/me/app/issues/7/ ", GH).unwrap();
        assert_eq!(r.hint, RefHint::Issue);
        assert_eq!(r.number, 7);

        let r = parse_reference("https://github.com/me/app/pull/7", GH).unwrap();
        assert_eq!(r.hint, RefHint::PullRequest);
        assert_eq!(r.number, 7);

        assert!(parse_reference("app#42", GH).is_none());
        assert!(parse_reference("me/app#x", GH).is_none());
        assert!(parse_reference("https://github.com/me/app/x/issues/7", GH).is_none());
    }

    #[test]
    fn parses_urls_of_the_configured_github_instance() {
        let ghes = "https://github.example.com";
        let r = parse_reference("https://GitHub.Example.com/Me/App/pull/7", ghes).unwrap();
        assert_eq!(r.repo, "Me/App");
        assert_eq!(r.hint, RefHint::PullRequest);
        // A github.com URL does not name a repository of another instance.
        assert!(parse_reference("https://github.com/me/app/issues/7", ghes).is_none());
        assert!(parse_reference("https://github.example.com/me/app/issues/7", GH).is_none());
        // Short references work on every instance.
        assert_eq!(parse_reference("me/app#7", ghes).unwrap().number, 7);
    }

    #[test]
    fn parses_issue_references() {
        assert_eq!(parse_issue("me/app#42", GH), Some(("me/app".into(), 42)));
        assert_eq!(parse_issue("app#42", GH), None);
        assert_eq!(parse_issue("me/app#x", GH), None);
        assert_eq!(
            parse_issue(" https://github.com/me/app/issues/7/ ", GH),
            Some(("me/app".into(), 7))
        );
        assert_eq!(parse_issue("https://github.com/me/app/pull/7", GH), None);
        assert_eq!(
            parse_issue("https://github.com/me/app/x/issues/7", GH),
            None
        );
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
