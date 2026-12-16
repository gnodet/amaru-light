//! What is fixed about each agent CLI: its package, how it signs in, where
//! it keeps its files. Each driver's file holds its own [`Cli`], and the
//! daemon asks [`DriverKind::cli`] instead of telling the drivers apart.

use super::{Driver, Refusal, bob, claude, codex, omp, opencode};
use crate::settings::DriverKind;
use serde::Serialize;
use serde_json::Value;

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
    /// Tells who is signed in. None when the CLI does not say.
    pub identity: Option<IdentitySource>,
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
    /// Whether the driver can run a read-only turn, and what the CLI says when
    /// it does not start one. `None`: it has no mode Amaru can rely on.
    pub read_only: Option<&'static [Refusal]>,
    /// The environment switches that route this CLI to a cloud back end whose
    /// credentials its own status command cannot vouch for (so readiness must
    /// check them itself). Empty when the CLI has none. Not a `bool`, so adding
    /// it keeps `Cli` within `max-struct-bools`.
    pub cloud: &'static [&'static str],
    /// A driver for one turn at a time.
    pub driver: fn() -> Box<dyn Driver>,
}

/// Whose sign-in a CLI has, for display only: nothing may decide on access by
/// it. These are the only facts of a sign-in that leave the daemon, and the
/// email is personal data: it stays out of the log, events and prompts, also
/// when an account is named after it (`login::without_emails`).
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Identity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
    /// The subscription, as the provider names it: `team`, `plus`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Signed in with an API key, which has no person behind it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub api_key: bool,
    /// The last four characters of that key, when it can be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_end: Option<String>,
}

impl Identity {
    /// Signed in with `key`. Nothing is shown of a short key, of which four
    /// characters would tell too much.
    pub fn key(key: Option<&str>) -> Self {
        let chars: Vec<char> = key.unwrap_or_default().trim().chars().collect();
        let end = chars.len().checked_sub(4).filter(|_| chars.len() >= 16);
        Self {
            api_key: true,
            key_end: end.map(|at| chars.iter().skip(at).collect()),
            ..Self::default()
        }
    }
}

/// Looks an environment variable up as the CLI sees it.
pub(super) type Lookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Where a CLI says who is signed in, and how to read it.
#[derive(Debug)]
pub enum IdentitySource {
    /// The JSON that a command prints. The lookup is for an API key that comes
    /// from the environment.
    Command {
        args: &'static [&'static str],
        read: fn(&Value, Lookup<'_>) -> Identity,
    },
    /// A JSON file in the directory of the CLI's [`Instructions`].
    File {
        name: &'static str,
        read: fn(&Value) -> Identity,
    },
}

/// The text at the JSON pointer `path`, unless it is missing or blank.
pub(super) fn text(value: &Value, path: &str) -> Option<String> {
    let text = value.pointer(path)?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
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
            Self::Omp => &omp::CLI,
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
            DriverKind::OpenCode => Some(DriverKind::Omp),
            DriverKind::Omp => None,
        }
    }

    /// The name is the runtime's `driver` in an export and on the page.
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
    fn a_refusal_says_what_happens_and_not_what_to_do() {
        for driver in DriverKind::ALL {
            for refusal in driver.cli().read_only.unwrap_or_default() {
                crate::testing::assert_indicative(refusal.advice);
            }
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
        let read_only = with(|c| c.read_only.is_some());
        assert_eq!(read_only, ["claude", "codex", "opencode"]);
        assert_eq!(with(|c| !c.cloud.is_empty()), ["claude"]);
    }
}
