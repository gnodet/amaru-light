//! Wiring the daemon's parts together from the settings.

use crate::{
    db::Store,
    forge::{Clients, TicketSource, Trackers, github::GitHub},
    lifecycle::Services,
    live::{Live, MakeSource},
    prompts::Prompts,
    settings::Settings,
    worktree::Workspace,
};
use amaru_support::http::Curl;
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

/// Read the daemon file, when there is one, open the database it names, and
/// move what the file still declares into it.
fn open(config: Option<&Path>) -> Result<(Settings, Store)> {
    let mut file = Settings::bootstrap(config, &default_home(), &env)?;
    let store = Store::open(&file.state_dir().join("amaru.db"))?;
    crate::configure::adopt(&store, &mut file)?;
    Ok((file, store))
}

/// Build live services with the settings kept in the database.
pub fn live(config: Option<&Path>) -> Result<Arc<Live>> {
    let (file, store) = open(config)?;
    let web = file.daemon.github_url();
    let github = github(&file, &web);
    let make_source = make_source(&github);
    let svc = Services {
        store: Arc::new(store),
        workspace: Workspace::new(&file.state_dir()).with_url_base(&format!("{web}/")),
        prompts: Prompts::new(Some(file.base_dir.join("prompts")).filter(|d| d.is_dir())),
        source: make_source(&file),
        pulls: Arc::clone(&github) as Arc<dyn TicketSource>,
        forge: github,
        reviewer: reviewer(&file, &web),
        settings: Arc::new(file.clone()),
        classifier: None,
        plugin_host: crate::plugins::host::program(),
        sign_ins: Arc::default(),
        rights: Arc::default(),
        retries: Arc::default(),
        errors: Arc::default(),
        limit_stops: Arc::default(),
        cleaning: Arc::default(),
        wake: Arc::default(),
        wake_ids: Arc::default(),
        slots: Arc::default(),
        hub: file.daemon.hosts.enabled.then(crate::host::Hub::new),
    };
    let live = Live::with_sources(svc, file, make_source);
    skip_first_setup(live.reload()?.as_ref())?;
    Ok(live)
}

/// GitHub as the daemon file names it, with its pages at `web`.
fn github(file: &Settings, web: &str) -> Arc<GitHub> {
    crate::process::share_github_host(&file.daemon.github_host);
    Arc::new(GitHub::new(file.daemon.gh.clone()).with_web(web.to_owned()))
}

/// The second account that posts the reviews, when the daemon file names its
/// token. Its `gh` reads the token at each call.
fn reviewer(file: &Settings, web: &str) -> Option<Arc<crate::lifecycle::Reviewer>> {
    let name = file.daemon.review_token_env.clone()?;
    let github = GitHub::signed_in_from(file.daemon.gh.clone(), name).with_web(web.to_owned());
    Some(Arc::new(crate::lifecycle::Reviewer::new(Arc::new(github))))
}

/// Builds the ticket trackers again each time the settings change.
fn make_source(github: &Arc<GitHub>) -> MakeSource {
    let clients = Clients {
        github: Arc::clone(github),
        http: Arc::new(Curl),
    };
    Box::new(move |settings| Arc::new(trackers(settings, &clients)))
}

/// A daemon that already has projects needs no first setup.
fn skip_first_setup(svc: &Services) -> Result<()> {
    if !svc.settings.projects.is_empty() {
        svc.store.complete_setup("existing")?;
    }
    Ok(())
}

/// The ticket trackers of the projects: each project's own, else GitHub.
fn trackers(settings: &Settings, clients: &Clients) -> Trackers {
    let github = Arc::clone(&clients.github) as Arc<dyn TicketSource>;
    settings
        .projects
        .iter()
        .fold(Trackers::new(github), |trackers, project| {
            project.provider().connect(trackers, &project.repo, clients)
        })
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
    use crate::configure::Document;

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

    /// The examples must apply on an empty database, on their own.
    #[test]
    fn builds_services_from_the_examples() {
        let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("amaru.yaml");
        std::fs::copy(examples.join("amaru.yaml"), &copy).unwrap();
        let documents = ["daemon.yaml", "project.yaml"]
            .map(|file| Document::read(&examples.join(file)).unwrap());
        crate::configure::apply(&services(&copy).unwrap(), &documents, false).unwrap();
        let svc = services(&copy).unwrap();
        assert_eq!(svc.settings.projects[0].checks[0].run, "make check");
        assert_eq!(svc.settings.daemon.max_parallel, 2);
        assert!(svc.settings.sources.problems.is_empty());
        assert!(dir.path().join("data/amaru.db").exists());
    }

    #[test]
    fn the_coding_bots_own_settings_apply() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("coding-bot");
        assert!(
            Settings::load(&folder.join("amaru.yaml"))
                .unwrap()
                .declared
                .is_empty()
        );
        let dir = tempfile::tempdir().unwrap();
        let daemon = dir.path().join("amaru.yaml");
        std::fs::write(&daemon, "state_dir: data\n").unwrap();
        let documents = ["amaru-config.yaml", "project.yaml"]
            .map(|file| Document::read(&folder.join(file)).unwrap());
        crate::configure::apply(&services(&daemon).unwrap(), &documents, false).unwrap();
        let settings = services(&daemon).unwrap().settings.clone();
        assert_eq!(settings.projects[0].agent, "profile:codex");
        assert_eq!(settings.daemon.bot_login.as_deref(), Some("orp-bot"));
    }
}
