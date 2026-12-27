//! From an agent key to the CLI settings a turn runs with.
//!
//! A runtime's name gives its settings as they are. A profile
//! gives its runtime's settings with the profile's model, and with the
//! account's directory in the variable the CLI reads its credentials from.

use super::Services;
use crate::{
    agents::{AgentKey, DEFAULT_ACCOUNT_PREFIX, Profile, Role, account_dir},
    settings::{AgentSettings, ProjectSettings},
    ticket::{SessionPin, Ticket},
};
use amaru_support::without_emails;
use anyhow::{Context, Result, bail};

/// What an agent key stands for.
#[derive(Clone, Debug)]
pub struct Resolved {
    pub settings: AgentSettings,
    /// The runtime's name.
    pub runtime: String,
    pub profile: Option<Profile>,
    pub role: Option<Role>,
    /// The account it signs in with: a stored account's id, or the
    /// runtime's default sign-in, `default:<runtime>`.
    pub account: String,
}

/// The account id of a runtime's own sign-in.
pub fn default_account(runtime: &str) -> String {
    format!("{DEFAULT_ACCOUNT_PREFIX}{runtime}")
}

/// The login the CLI uses for `account`, which a usage limit and the kept
/// status belong to: the stored account, or the place that runtimes without
/// one keep their sign-in in, which `claude` and `claude-opus` can share.
pub fn login_of(account: &str, settings: &AgentSettings) -> String {
    if account.starts_with(DEFAULT_ACCOUNT_PREFIX)
        && let Some(shared) = crate::login::shared_login(settings)
    {
        return shared;
    }
    account.to_owned()
}

impl Resolved {
    /// The login the CLI uses ([`login_of`]).
    pub fn login(&self) -> String {
        login_of(&self.account, &self.settings)
    }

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
                account: default_account(name),
            }),
            AgentKey::Profile(id) => self.resolve_profile(id),
        }
    }

    /// `key` as `host` runs it: the daemon file's paths and variables name
    /// the daemon's own machine, so a host that keeps the CLI elsewhere, or
    /// reaches a different endpoint, overrides them in
    /// `hosts.hosts.<name>.agents.<runtime>`. `None` is the daemon's own
    /// machine, which takes the settings as they are.
    pub fn resolve_at(&self, key: &str, host: Option<&str>) -> Result<Resolved> {
        let mut resolved = self.resolve(key)?;
        if let Some(host) = host {
            resolved.settings =
                self.settings
                    .daemon
                    .hosts
                    .on_host(host, &resolved.runtime, &resolved.settings);
        }
        Ok(resolved)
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
        let mut settings = self.pinned_settings(&pin)?;
        // The reasoning effort follows the profile, not the session pin: a
        // different effort on resume does not break a Claude session, so a
        // later edit to the profile takes effect on the next turn.
        settings.reasoning_effort = profile.reasoning_effort;
        Ok(Resolved {
            settings,
            runtime: profile.runtime.clone(),
            account: pin
                .account
                .clone()
                .unwrap_or_else(|| default_account(&profile.runtime)),
            profile: Some(profile),
            role,
        })
    }

    /// `key`, but with the runtime, account and model of `pin` when the
    /// session it names started under a profile: the session stays where
    /// it lives even after the profile changed. On a host, the host's own
    /// overrides are applied last (see [`Self::resolve_at`]).
    pub fn resolve_pinned(
        &self,
        key: &str,
        pin: Option<&SessionPin>,
        host: Option<&str>,
    ) -> Result<Resolved> {
        let mut resolved = self.resolve(key)?;
        if let Some(pin) = pin.filter(|_| resolved.profile.is_some()) {
            resolved.settings = self.pinned_settings(pin)?;
            resolved.runtime.clone_from(&pin.runtime);
            resolved.account = pin
                .account
                .clone()
                .unwrap_or_else(|| default_account(&pin.runtime));
            // The pin does not carry the reasoning effort; it follows the
            // profile as it is now (see `resolve_profile`).
            resolved.settings.reasoning_effort =
                resolved.profile.as_ref().and_then(|p| p.reasoning_effort);
        }
        if let Some(host) = host {
            resolved.settings =
                self.settings
                    .daemon
                    .hosts
                    .on_host(host, &resolved.runtime, &resolved.settings);
        }
        Ok(resolved)
    }

    /// What the session of `ticket` runs with, when it is one of `agent` and uses
    /// another login than the agent has now.
    pub fn other_login(&self, agent: &str, ticket: &Ticket) -> Result<Option<Resolved>> {
        let own = ticket.session_id.is_some() && ticket.session_agent.as_deref() == Some(agent);
        let Some(pin) = ticket.session_pin.as_deref().filter(|_| own) else {
            return Ok(None);
        };
        // A host only changes how the runtime runs, never its login.
        let session = self.resolve_pinned(agent, Some(pin), None)?;
        let now = self.resolve(agent)?.login();
        Ok(Some(session).filter(|s| s.login() != now))
    }

    /// `detail` of a login that is signed out, with the account of `session`: the
    /// agent itself can be signed in ([`Self::other_login`]).
    pub fn session_detail(&self, session: &Resolved, detail: &str) -> Result<String> {
        let account = without_emails(&self.account_name(&session.account)?);
        Ok(format!(
            "the ticket's session uses the account {account}: {detail}"
        ))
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
                without_emails(&account.name),
                account.driver
            );
        }
        let dir = account_dir(&self.settings.state_dir(), id)?;
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("cannot create {}", dir.display()))?;
        let cli = settings.driver.cli();
        settings
            .env
            .insert(cli.account_variable.to_owned(), dir.display().to_string());
        // The variables the CLI follows before the account's (OpenCode reads
        // XDG_DATA_HOME before HOME). An empty value is one it takes as not set,
        // and it wins over the runtime's own value and the daemon's.
        for name in cli.account_without {
            settings.env.insert((*name).to_owned(), String::new());
        }
        Ok(())
    }

    /// Why `account` may not run on `project`, or `None` when it may: an
    /// account limited to projects runs only on those; one open to any
    /// project runs anywhere but on a project that takes only its own.
    pub fn account_refusal(
        &self,
        project: &ProjectSettings,
        account: &str,
    ) -> Result<Option<String>> {
        let allowed = self.store.account_projects(account)?;
        let ok = if allowed.is_empty() {
            !project.own_accounts_only
        } else {
            allowed
                .iter()
                .any(|r| r.eq_ignore_ascii_case(&project.repo))
        };
        if ok {
            return Ok(None);
        }
        // The reason goes to an event, the log and the issue.
        let name = without_emails(&self.account_name(account)?);
        Ok(Some(if allowed.is_empty() {
            format!(
                "{} takes only accounts limited to it, and {name} is open to any project",
                project.repo
            )
        } else {
            format!(
                "{name} is only for {}, not {}",
                allowed.join(", "),
                project.repo
            )
        }))
    }

    /// Refuse `key` on `project` when its account may not run there.
    pub fn check_agent_account(&self, project: &ProjectSettings, key: &str) -> Result<()> {
        let account = self.resolve(key)?.account;
        match self.account_refusal(project, &account)? {
            Some(why) => bail!("agent {key} cannot run on {}: {why}", project.repo),
            None => Ok(()),
        }
    }

    /// What the page calls an account. The name can be an email address: take
    /// it out with [`without_emails`] for anything but the page.
    pub(super) fn account_name(&self, id: &str) -> Result<String> {
        if let Some(runtime) = id.strip_prefix(DEFAULT_ACCOUNT_PREFIX) {
            return Ok(format!("{runtime} (default sign-in)"));
        }
        Ok(self
            .store
            .account(id)?
            .map_or_else(|| id.to_owned(), |a| a.name))
    }

    /// Whether `key` names a runtime, or a profile whose runtime the settings
    /// check did not leave out.
    pub fn knows_agent(&self, key: &str) -> Result<bool> {
        let runtimes = &self.settings.daemon.agents;
        Ok(match AgentKey::parse(key) {
            AgentKey::Runtime(name) => runtimes.contains_key(name),
            AgentKey::Profile(id) => self
                .store
                .profile(id)?
                .is_some_and(|p| runtimes.contains_key(&p.runtime)),
        })
    }
}
