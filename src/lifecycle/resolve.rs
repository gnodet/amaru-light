//! From an agent key to the CLI settings a turn runs with.
//!
//! A runtime's name gives the daemon file's settings as they are. A profile
//! gives its runtime's settings with the profile's model, and with the
//! account's directory in the variable the CLI reads its credentials from.

use super::Services;
use crate::{
    agents::{AgentKey, Profile, Role, account_dir, account_variable},
    settings::AgentSettings,
    ticket::SessionPin,
};
use anyhow::{Context, Result, bail};

/// What an agent key stands for.
#[derive(Clone, Debug)]
pub struct Resolved {
    pub settings: AgentSettings,
    /// The daemon file's name of the runtime.
    pub runtime: String,
    pub profile: Option<Profile>,
    pub role: Option<Role>,
}

impl Resolved {
    /// Where a session started with these settings lives.
    pub fn pin(&self) -> SessionPin {
        SessionPin {
            runtime: self.runtime.clone(),
            account: self.profile.as_ref().and_then(|p| p.account.clone()),
            model: self.settings.model.clone(),
            ..SessionPin::default()
        }
    }
}

impl Services {
    /// The settings and profile `key` stands for.
    pub fn resolve(&self, key: &str) -> Result<Resolved> {
        match AgentKey::parse(key) {
            AgentKey::Runtime(name) => Ok(Resolved {
                settings: self.settings.agent(name)?.clone(),
                runtime: name.to_owned(),
                profile: None,
                role: None,
            }),
            AgentKey::Profile(id) => self.resolve_profile(id),
        }
    }

    fn resolve_profile(&self, id: &str) -> Result<Resolved> {
        let profile = self
            .store
            .profile(id)?
            .with_context(|| format!("no agent profile {id}"))?;
        let role = self.store.role(&profile.role)?;
        let pin = SessionPin {
            runtime: profile.runtime.clone(),
            account: profile.account.clone(),
            model: profile.model.clone(),
            ..SessionPin::default()
        };
        let settings = self.pinned_settings(&pin)?;
        Ok(Resolved {
            settings,
            runtime: profile.runtime.clone(),
            profile: Some(profile),
            role,
        })
    }

    /// `key`, but with the runtime, account and model of `pin` when the
    /// session it names started under a profile: the session stays where
    /// it lives even after the profile changed.
    pub fn resolve_pinned(&self, key: &str, pin: Option<&SessionPin>) -> Result<Resolved> {
        let mut resolved = self.resolve(key)?;
        if let Some(pin) = pin.filter(|_| resolved.profile.is_some()) {
            resolved.settings = self.pinned_settings(pin)?;
            resolved.runtime.clone_from(&pin.runtime);
        }
        Ok(resolved)
    }

    fn pinned_settings(&self, pin: &SessionPin) -> Result<AgentSettings> {
        let mut settings = self.settings.agent(&pin.runtime)?.clone();
        if pin.model.is_some() {
            settings.model.clone_from(&pin.model);
        }
        if let Some(id) = &pin.account {
            self.use_account(&mut settings, id)?;
        }
        Ok(settings)
    }

    /// Point the CLI at an account's own directory.
    pub fn use_account(&self, settings: &mut AgentSettings, id: &str) -> Result<()> {
        let account = self
            .store
            .account(id)?
            .with_context(|| format!("no account {id}"))?;
        if account.driver != settings.driver {
            bail!(
                "account {} signs in to {:?}, not to this runtime",
                account.name,
                account.driver
            );
        }
        let dir = account_dir(&self.settings.daemon.state_dir, id)?;
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("cannot create {}", dir.display()))?;
        settings.env.insert(
            account_variable(settings.driver).to_owned(),
            dir.display().to_string(),
        );
        Ok(())
    }

    /// Whether `key` names a runtime of the daemon file, or a profile whose
    /// runtime the daemon file still defines.
    pub fn knows_agent(&self, key: &str) -> bool {
        let runtimes = &self.settings.daemon.agents;
        match AgentKey::parse(key) {
            AgentKey::Runtime(name) => runtimes.contains_key(name),
            AgentKey::Profile(id) => self
                .store
                .profile(id)
                .ok()
                .flatten()
                .is_some_and(|p| runtimes.contains_key(&p.runtime)),
        }
    }
}
