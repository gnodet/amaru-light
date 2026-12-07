//! The daemon's current services, rebuilt when its settings change.
//!
//! A [`Services`] value is a snapshot: its settings never change. When a
//! runtime, project, policy or secret is changed on the web page, or the
//! daemon file is read again, [`Live::reload`] builds the next snapshot and
//! swaps it in. The scheduler and the web page take the current snapshot for
//! each round or request; a ticket's job keeps the one it started with, so a
//! turn never sees half of a change.

use crate::{
    forge::TicketSource, lifecycle::Services, process, scheduler::log, settings::Settings,
};
use anyhow::{Result, anyhow};
use std::sync::{Arc, RwLock};

/// Builds the ticket trackers for a set of settings.
pub type MakeSource = Box<dyn Fn(&Settings) -> Arc<dyn TicketSource> + Send + Sync>;

/// The current services, and what it takes to rebuild them.
pub struct Live {
    current: RwLock<Arc<Services>>,
    /// The settings read from the daemon file, before the stored ones.
    file: RwLock<Settings>,
    make_source: MakeSource,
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
        let next = Arc::new(Services {
            source: (self.make_source)(&settings),
            settings: Arc::new(settings),
            ..Services::clone(&now)
        });
        *self
            .current
            .write()
            .map_err(|_| anyhow!("services lock poisoned"))? = Arc::clone(&next);
        Ok(next)
    }

    /// Take new daemon file settings, read again after a change, and
    /// rebuild. The state directory and the web address stay as they were
    /// until the next start.
    pub fn reload_file(&self, mut file: Settings) -> Result<Arc<Services>> {
        {
            let mut kept = self
                .file
                .write()
                .map_err(|_| anyhow!("settings lock poisoned"))?;
            let old = &kept.daemon;
            if old.state_dir != file.daemon.state_dir || old.web.listen != file.daemon.web.listen {
                log("settings: state_dir and web.listen change at the next start");
            }
            file.daemon.state_dir.clone_from(&old.state_dir);
            file.daemon.web.listen.clone_from(&old.web.listen);
            file.base_dir.clone_from(&kept.base_dir);
            *kept = file;
        }
        self.reload()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Fake;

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
        file.daemon.max_parallel = 1;
        let again = live.reload_file(file).unwrap();
        assert_eq!(again.settings.state_dir(), before.settings.state_dir());
        assert_eq!(again.settings.daemon.max_parallel, 1);
    }
}
