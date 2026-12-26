//! What is fixed about each agent CLI: its package, how it signs in, where
//! it keeps its files. Each driver's file holds its own [`Cli`], and the
//! daemon asks [`DriverKind::cli`] instead of telling the drivers apart.

use super::{Driver, bob, claude, codex, opencode};
use crate::settings::DriverKind;

/// The facts of one agent CLI. The argument lists are defaults, which the
/// runtime's settings can replace; an empty one means that the daemon has no
/// command to run for it.
#[derive(Debug)]
pub struct Cli {
    /// The usual executable, which is also the driver's name in settings.
    pub name: &'static str,
    /// Who makes it, for the page.
    pub vendor: &'static str,
    /// The npm package of the official CLI.
    pub package: &'static str,
    /// What the operator accepts by installing it, shown next to the Install
    /// button when the terms are not plainly open source.
    pub notice: Option<&'static str>,
    /// Signs in.
    pub login: &'static [&'static str],
    /// Signs in with an API key read from stdin.
    pub key_login: &'static [&'static str],
    /// Reports whether it is signed in.
    pub status: &'static [&'static str],
    /// What the status output holds, in lower case, when nobody is signed in
    /// although the command ends well. None when its exit code tells.
    pub signed_out: Option<&'static str>,
    /// Signs out.
    pub logout: &'static [&'static str],
    /// The variable that points it at an account's directory.
    pub account_variable: &'static str,
    pub instructions: Instructions,
    /// Whether the driver turns a profile's `reasoning_effort` into a flag.
    /// Without one, an effort that is set has no effect.
    pub reasoning_effort: bool,
    /// Whether the driver takes a runtime's `endpoint`.
    pub endpoint: bool,
    /// The environment switches that route this CLI to a cloud back end whose
    /// credentials its own status command cannot vouch for (so readiness must
    /// check them itself). Empty when the CLI has none. Not a `bool`, so adding
    /// it keeps `Cli` within `max-struct-bools`.
    pub cloud: &'static [&'static str],
    /// A driver for one turn at a time.
    pub driver: fn() -> Box<dyn Driver>,
}

/// Where a CLI reads its user-wide instructions.
#[derive(Debug)]
pub struct Instructions {
    /// The variable that moves the directory, when there is one.
    pub variable: Option<&'static str>,
    /// The directory, under the home directory.
    pub dir: &'static str,
    pub file: &'static str,
}

impl DriverKind {
    /// The CLI this driver runs. Ask it instead of matching on the driver.
    pub const fn cli(self) -> &'static Cli {
        match self {
            Self::Claude => &claude::CLI,
            Self::Codex => &codex::CLI,
            Self::Bob => &bob::CLI,
            Self::OpenCode => &opencode::CLI,
        }
    }
}

/// Which sign-in `settings` run with: the CLI, the directory its account
/// variable points at (`default` for the CLI's own), and what in the
/// runtime's `env` takes it to another back end: a cloud switch, an API key
/// or token (by name only), an endpoint. Two runtimes of one CLI with the
/// same sign-in share it, and so share its usage limit; a runtime on an API
/// key or a cloud does not share the subscription's.
pub fn login_key(settings: &crate::settings::AgentSettings) -> String {
    let cli = settings.driver.cli();
    let set = |name: &str| {
        settings
            .env
            .get(name)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
    };
    let dir = set(cli.account_variable).unwrap_or("default");
    let mut key = format!("{}:{dir}", cli.name);
    for (name, value) in &settings.env {
        if set(name).is_none() {
            continue;
        }
        if cli.cloud.contains(&name.as_str())
            || name.ends_with("_API_KEY")
            || name.ends_with("_AUTH_TOKEN")
        {
            key.push_str(&format!("+{name}"));
        } else if name.ends_with("_BASE_URL") {
            key.push_str(&format!("+{name}={}", value.trim()));
        }
    }
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The driver after `kind` in `DriverKind::ALL`. `DriverKind::cli` makes the
    /// compiler ask for a new driver's facts, but not for its place in `ALL`,
    /// which is a plain list. This match has no wildcard, so a new driver does
    /// not compile here either: put it at the end of this chain, and the test
    /// below fails until `ALL` holds it too.
    const fn next(kind: DriverKind) -> Option<DriverKind> {
        match kind {
            DriverKind::Claude => Some(DriverKind::Codex),
            DriverKind::Codex => Some(DriverKind::Bob),
            DriverKind::Bob => Some(DriverKind::OpenCode),
            DriverKind::OpenCode => None,
        }
    }

    /// The name goes in the page's snippet of the daemon file, as the driver.
    #[test]
    fn every_driver_is_listed_by_its_name_in_settings() {
        let all: Vec<DriverKind> =
            std::iter::successors(Some(DriverKind::Claude), |k| next(*k)).collect();
        assert_eq!(all, DriverKind::ALL);
        for kind in DriverKind::ALL {
            assert_eq!(serde_json::to_value(kind).unwrap(), kind.cli().name);
        }
    }

    #[test]
    fn says_which_drivers_take_an_effort_or_an_endpoint() {
        let with = |has: fn(&Cli) -> bool| -> Vec<&str> {
            let clis = DriverKind::ALL.iter().map(|d| d.cli());
            clis.filter(|c| has(c)).map(|c| c.name).collect()
        };
        assert_eq!(with(|c| c.reasoning_effort), ["claude", "codex"]);
        assert_eq!(with(|c| c.endpoint), ["opencode"]);
        assert_eq!(with(|c| !c.cloud.is_empty()), ["claude"]);
    }

    #[test]
    fn runtimes_with_one_sign_in_share_a_login() {
        let runtime =
            |yaml: &str| -> crate::settings::AgentSettings { serde_yaml::from_str(yaml).unwrap() };
        let claude = runtime("driver: claude\ncommand: claude\n");
        let opus = runtime("driver: claude\ncommand: claude\nmodel: opus\n");
        let other =
            runtime("driver: claude\ncommand: claude\nenv: {CLAUDE_CONFIG_DIR: /accounts/work}\n");
        let codex = runtime("driver: codex\ncommand: codex\n");
        assert_eq!(login_key(&claude), "claude:default");
        assert_eq!(login_key(&claude), login_key(&opus));
        assert_eq!(login_key(&other), "claude:/accounts/work");
        assert_eq!(login_key(&codex), "codex:default");
    }

    #[test]
    fn a_runtime_on_another_back_end_has_a_login_of_its_own() {
        let key = |env: &str| -> String {
            let yaml = format!("driver: claude\ncommand: claude\nenv: {{{env}}}\n");
            login_key(&serde_yaml::from_str(&yaml).unwrap())
        };
        assert_eq!(key("FAKE_AGENT: other"), "claude:default");
        assert_eq!(
            key("CLAUDE_CODE_USE_VERTEX: \"1\""),
            "claude:default+CLAUDE_CODE_USE_VERTEX"
        );
        // The key's value never goes into the store.
        assert_eq!(
            key("ANTHROPIC_API_KEY: sk-secret"),
            "claude:default+ANTHROPIC_API_KEY"
        );
        assert_eq!(
            key("ANTHROPIC_BASE_URL: http://lab:8080"),
            "claude:default+ANTHROPIC_BASE_URL=http://lab:8080"
        );
        assert_eq!(key("ANTHROPIC_API_KEY: \"\""), "claude:default");
    }
}
