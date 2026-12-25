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
    /// How to read who it is signed in as, for the page. `None` when the CLI
    /// does not tell: the page then shows only whether it is signed in.
    pub identity: Option<IdentitySource>,
    /// A driver for one turn at a time.
    pub driver: fn() -> Box<dyn Driver>,
}

/// Where a CLI tells who it is signed in as. The fields are JSON pointers.
/// What is read is shown on the page only, and decides nothing.
#[derive(Debug)]
pub enum IdentitySource {
    /// A command that prints JSON, run like the status command.
    StatusJson {
        args: &'static [&'static str],
        email: &'static str,
        organization: &'static str,
        plan: &'static str,
    },
    /// A JSON file in the CLI's directory (the account's, or the default one
    /// under the home directory, as in [`Instructions`]): a JSON Web Token at
    /// `token`, whose claims hold `email` and `plan`, or else an API key at
    /// `key`, of which only the last characters are kept.
    AuthFile {
        file: &'static str,
        token: &'static str,
        email: &'static str,
        plan: &'static str,
        key: &'static str,
    },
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
        let from_status = |c: &Cli| matches!(c.identity, Some(IdentitySource::StatusJson { .. }));
        assert_eq!(with(from_status), ["claude"]);
        let from_file = |c: &Cli| matches!(c.identity, Some(IdentitySource::AuthFile { .. }));
        assert_eq!(with(from_file), ["codex"]);
    }
}
