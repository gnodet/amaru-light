//! The daemon's current services, rebuilt when its settings change.
//!
//! A [`Services`] value is a snapshot: its settings never change. When a
//! runtime, project, policy or secret is changed on the web page, or the
//! daemon file is read again, [`Live::reload`] builds the next snapshot and
//! swaps it in. The scheduler and the web page take the current snapshot for
//! each round or request; a ticket's job keeps the one it started with, so a
//! turn never sees half of a change.

use crate::{
    access::{AccessReport, Reports, Started},
    changes::{Config, Notice},
    forge::TicketSource,
    lifecycle::Services,
    process,
    scheduler::log,
    settings::{ProjectSettings, Settings},
};
use anyhow::{Result, anyhow};
use std::sync::{Arc, Mutex, RwLock};

/// Builds the ticket trackers for a set of settings.
pub type MakeSource = Box<dyn Fn(&Settings) -> Arc<dyn TicketSource> + Send + Sync>;

/// The current services, and what it takes to rebuild them.
pub struct Live {
    current: RwLock<Arc<Services>>,
    /// The daemon file's bootstrap settings, before the stored ones.
    file: RwLock<Settings>,
    make_source: MakeSource,
    /// The last access check of each project. Kept here, not in the
    /// services, so it outlives a reload; lost on restart.
    access: Mutex<Reports>,
}

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Live").finish_non_exhaustive()
    }
}

impl Live {
    /// Live services whose file settings are `svc`'s, and whose tracker
    /// stays `svc`'s: for tests and tools that build their own services.
    pub fn new(svc: Services) -> Arc<Self> {
        let file = svc.settings.as_ref().clone();
        let source = Arc::clone(&svc.source);
        Self::with_sources(svc, file, Box::new(move |_| Arc::clone(&source)))
    }

    /// Live services that rebuild their trackers with `make_source`.
    pub fn with_sources(svc: Services, file: Settings, make_source: MakeSource) -> Arc<Self> {
        Arc::new(Self {
            current: RwLock::new(Arc::new(svc)),
            file: RwLock::new(file),
            make_source,
            access: Mutex::default(),
        })
    }

    /// The services as they are now.
    pub fn current(&self) -> Arc<Services> {
        match self.current.read() {
            Ok(svc) => Arc::clone(&svc),
            Err(poisoned) => Arc::clone(&poisoned.into_inner()),
        }
    }

    /// Rebuild the services from the daemon file's settings and what the
    /// database holds now, and share the secrets with child processes.
    /// Tickets claimed before tickets had a kind take their project's.
    pub fn reload(&self) -> Result<Arc<Services>> {
        let now = self.current();
        process::share_env(now.store.secret_values()?);
        let stored = now.store.stored()?;
        let settings = self
            .file
            .read()
            .map_err(|_| anyhow!("settings lock poisoned"))?
            .compose(&stored);
        for problem in &settings.sources.problems {
            log(&format!("settings: {problem}"));
        }
        // Only rows claimed before kinds have none to settle: a fork issue's
        // ticket (`Kind::Fork`) was always claimed with its kind.
        for project in &settings.projects {
            let kind = project.provider().kind();
            now.store.settle_kinds(&project.repo, &kind)?;
        }
        let classifier = kept_classifier(&now, &settings);
        let next = Arc::new(Services {
            source: (self.make_source)(&settings),
            classifier,
            settings: Arc::new(settings),
            ..Services::clone(&now)
        });
        *self
            .current
            .write()
            .map_err(|_| anyhow!("services lock poisoned"))? = Arc::clone(&next);
        // The store told of the row before the new settings were in place.
        next.store.changes().publish(Notice::Config {
            what: Config::Settings,
        });
        Ok(next)
    }

    /// Take new daemon file settings, read again after a change, and
    /// rebuild; what the file still declares moves into the database. The
    /// state directory, the web address, the GitHub host and whether hosts
    /// are enabled stay as they were until the next start.
    pub fn reload_file(&self, mut file: Settings) -> Result<Arc<Services>> {
        crate::configure::adopt(&self.current().store, &mut file)?;
        {
            let mut kept = self
                .file
                .write()
                .map_err(|_| anyhow!("settings lock poisoned"))?;
            let old = &kept.daemon;
            if old.state_dir != file.daemon.state_dir
                || old.web.listen != file.daemon.web.listen
                || old.github_host != file.daemon.github_host
            {
                log("settings: state_dir, web.listen and github_host change at the next start");
            }
            // The hub is made once, at the start: hosts cannot be turned on
            // or off by a reload.
            if old.hosts.enabled != file.daemon.hosts.enabled {
                log("settings: hosts.enabled changes at the next start");
                // A stored `max_parallel: 0` then has no host to run its
                // tickets: `Settings::compose` falls back to the default.
                file.daemon.hosts.enabled = old.hosts.enabled;
            }
            file.daemon.state_dir.clone_from(&old.state_dir);
            file.daemon.web.listen.clone_from(&old.web.listen);
            // The clone URLs and `gh`'s host are set once, at the start.
            file.daemon.github_host.clone_from(&old.github_host);
            file.base_dir.clone_from(&kept.base_dir);
            *kept = file;
        }
        self.reload()
    }

    /// Install the in-process prompt guard loaded at startup, so the current
    /// snapshot and later ones carry it: a [`reload`](Self::reload) keeps it
    /// while the guard settings it was loaded from hold, and drops it, for
    /// the command, once they change.
    pub fn set_classifier(&self, classifier: Arc<crate::guard::Loaded>) -> Result<()> {
        let now = self.current();
        let next = Arc::new(Services {
            classifier: Some(classifier),
            ..Services::clone(&now)
        });
        *self
            .current
            .write()
            .map_err(|_| anyhow!("services lock poisoned"))? = next;
        Ok(())
    }

    /// The fingerprint of `repo`'s settings as they are now, or `None` when
    /// it is not a project.
    fn access_key(&self, repo: &str) -> Option<String> {
        let svc = self.current();
        let project = svc.settings.project(repo)?;
        Some(crate::access::fingerprint(&svc, project))
    }

    /// Number a check of `project` as `svc` has it, as it starts.
    pub fn start_access(&self, svc: &Services, project: &ProjectSettings) -> Started {
        let of = crate::access::fingerprint(svc, project);
        crate::scheduler::lock(&self.access).start(of)
    }

    /// Keep the report of a check, unless a newer check or a change came
    /// since it started. Says whether it was kept.
    pub fn finish_access(&self, repo: &str, started: Started, report: AccessReport) -> bool {
        let now = self.access_key(repo);
        let kept =
            crate::scheduler::lock(&self.access).finish(repo, started, now.as_deref(), report);
        if kept {
            self.current().store.changes().publish(Notice::Config {
                what: Config::Projects,
            });
        }
        kept
    }

    /// The last access check of `repo`, while it describes its settings.
    pub fn access(&self, svc: &Services, project: &ProjectSettings) -> Option<AccessReport> {
        let now = crate::access::fingerprint(svc, project);
        crate::scheduler::lock(&self.access).get(&project.repo, &now)
    }

    /// Check the access of every project that has no report of its settings as
    /// they are now, or an old one, or where a call the account may make failed.
    pub async fn check_due_access(&self) {
        let svc = self.current();
        let doubted = svc.rights.take_doubted();
        for project in &svc.settings.projects {
            // Taken again for each project: a check made with older services,
            // and so an older secret, must not start after a change.
            let svc = self.current();
            let Some(project) = svc.settings.project(&project.repo) else {
                continue;
            };
            let of = crate::access::fingerprint(&svc, project);
            let now = std::time::Instant::now();
            if !crate::access::uses_any(project, &doubted)
                && !crate::scheduler::lock(&self.access).due(&project.repo, &of, now)
            {
                continue;
            }
            let started = self.start_access(&svc, project);
            let report = crate::access::check(&svc, project).await;
            self.finish_access(&project.repo, started, report);
        }
    }

    /// Drop the access report of `repo`, saved or removed just now.
    pub fn forget_access(&self, repo: &str) {
        crate::scheduler::lock(&self.access).forget(repo);
    }

    /// Drop every access report: a secret changed.
    pub fn forget_all_access(&self) {
        self.current().rights.clear();
        crate::scheduler::lock(&self.access).forget_all();
    }

    /// The settings read from the daemon file alone.
    pub fn file_settings(&self) -> Result<Settings> {
        Ok(self
            .file
            .read()
            .map_err(|_| anyhow!("settings lock poisoned"))?
            .clone())
    }
}

/// The in-process guard of `now`, while it still is the guard `settings`
/// ask for. Once it is not, checks run the guard command, which reads the
/// settings as they are now, until the next start loads the model again.
fn kept_classifier(now: &Services, settings: &Settings) -> Option<Arc<crate::guard::Loaded>> {
    let loaded = now.classifier.as_ref()?;
    if loaded.serves(settings) {
        return Some(Arc::clone(loaded));
    }
    log(&format!(
        "settings: the prompt guard's command or config changed; checks run `{}` \
         until the next start loads the model again",
        settings.daemon.guard.command
    ));
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Fake;
    use std::time::Duration;

    /// The hub is made at the start, so a reload that turns hosts on keeps
    /// them off: a stored `max_parallel: 0` would then leave nothing to run
    /// a ticket, and the default holds instead.
    #[tokio::test]
    async fn a_reload_keeps_hosts_as_they_were_at_the_start() {
        let fake = Fake::new("").await;
        let live = Live::new(Services::clone(&fake.svc));
        let none = crate::settings::Policy {
            max_parallel: Some(0),
            ..Default::default()
        };
        fake.svc.store.save_policy(&none).unwrap();
        let mut file = live.file_settings().unwrap();
        file.daemon.hosts.enabled = true;
        let after = live.reload_file(file).unwrap();
        assert!(!after.settings.daemon.hosts.enabled);
        assert!(after.hub.is_none());
        assert!(after.settings.daemon.max_parallel > 0);
    }

    #[tokio::test]
    async fn a_reload_takes_stored_settings_and_keeps_the_state_dir() {
        let fake = Fake::new("").await;
        let live = Live::new(Services::clone(&fake.svc));
        let before = live.current();
        let project = serde_json::json!({
            "repo": "me/web", "agent": "claude", "intake": {"labels": ["a"]}
        });
        let project = serde_json::from_value(project).unwrap();
        before.store.save_project(&project).unwrap();
        let after = live.reload().unwrap();
        assert!(after.settings.project("me/web").is_some());
        // A snapshot taken before keeps its settings.
        assert!(before.settings.project("me/web").is_none());
        let mut file = live.file_settings().unwrap();
        file.daemon.state_dir = "elsewhere".into();
        file.daemon.gh = "/opt/gh".into();
        // The database wins over what the file declares.
        file.declared.policy.poll_interval = Some(crate::settings::Span(Duration::from_secs(60)));
        file.declared.policy.max_parallel = Some(1);
        let again = live.reload_file(file).unwrap();
        assert_eq!(again.settings.state_dir(), before.settings.state_dir());
        assert_eq!(again.settings.daemon.gh, "/opt/gh");
        assert_eq!(again.settings.daemon.max_parallel, 1);
        assert_eq!(
            again.settings.daemon.poll_interval,
            before.settings.daemon.poll_interval
        );
        let problems = &again.settings.sources.problems;
        assert!(problems.iter().any(|p| p.starts_with("poll_interval: ")));
    }

    /// The model loaded at startup stays while the guard settings hold, and
    /// is dropped, so the command runs, once they change.
    #[tokio::test]
    async fn a_reload_keeps_the_in_process_guard_only_while_it_is_asked_for() {
        let fake = Fake::new("").await;
        let live = Live::new(Services::clone(&fake.svc));
        let dir = tempfile::tempdir().unwrap();
        let path = amaru_guard::stand_in::install(dir.path(), 2048).unwrap();
        let mut file = live.file_settings().unwrap();
        file.daemon.guard.config = Some(path.clone());
        live.reload_file(file.clone()).unwrap();
        let loaded = crate::guard::Loaded::load(Some(&path)).unwrap();
        live.set_classifier(Arc::new(loaded)).unwrap();
        assert!(live.current().classifier.is_some());
        assert!(live.reload().unwrap().classifier.is_some());
        file.daemon.guard.command = "/opt/my-guard".into();
        let custom = live.reload_file(file).unwrap();
        assert!(custom.classifier.is_none());
    }
}
