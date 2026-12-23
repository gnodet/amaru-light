//! The config file: `key = value` lines, read and never sourced, with
//! per-bot overrides (`<bot>.<key>`), and the tokens it names.

use anyhow::{Context, Result, bail};
use std::collections::{BTreeSet, HashMap};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const DEFAULT_FIRST_PORT: u16 = 8766;
/// How far above a bot's web port its Wanaku Admin UI is published.
pub const DEFAULT_WANAKU_PORT_OFFSET: u16 = 100;
pub const DEFAULT_BIND: &str = "127.0.0.1";
/// The prefix of a key that sets a variable in the bot's container.
pub const ENV_PREFIX: &str = "env.";
/// Where a variable's value comes from: `env.<NAME>.value` is the value,
/// `.command` the first line a command prints, `.source` a file's content.
const ENV_SOURCES: [&str; 3] = ["value", "command", "source"];

/// Where amaru-bot keeps its files.
pub struct Paths {
    pub config: PathBuf,
    pub state: PathBuf,
}

impl Paths {
    /// `$AMARU_BOT_CONFIG`, else `$XDG_CONFIG_HOME/amaru-bot/config`; and
    /// `$AMARU_BOT_STATE`, else `$XDG_STATE_HOME/amaru-bot`.
    pub fn from_env() -> Result<Self> {
        let home = || -> Result<PathBuf> {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .context("HOME is not set")
        };
        let xdg = |var: &str, fallback: &str| -> Result<PathBuf> {
            match std::env::var_os(var).filter(|v| !v.is_empty()) {
                Some(dir) => Ok(PathBuf::from(dir)),
                None => Ok(home()?.join(fallback)),
            }
        };
        let config = match env("AMARU_BOT_CONFIG") {
            Some(path) => PathBuf::from(path),
            None => xdg("XDG_CONFIG_HOME", ".config")?.join("amaru-bot/config"),
        };
        let state = match env("AMARU_BOT_STATE") {
            Some(path) => PathBuf::from(path),
            None => xdg("XDG_STATE_HOME", ".local/state")?.join("amaru-bot"),
        };
        Ok(Self { config, state })
    }
}

/// A non-empty environment variable.
pub fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// The settings of the config file. A missing file has no settings.
#[derive(Default)]
pub struct Config {
    values: HashMap<String, String>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(Self::parse(&text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    /// The last `key = value` line of each key wins; an empty value unsets
    /// the key. Quotes around a value are removed.
    pub fn parse(text: &str) -> Self {
        let mut values = HashMap::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = unquote(value.trim());
            if value.is_empty() {
                values.remove(key.trim());
            } else {
                values.insert(key.trim().to_string(), value.to_string());
            }
        }
        Self { values }
    }

    /// The variables the bot gets from `env.<NAME>.<source>` keys: its own
    /// (`<bot>.env.<NAME>.<source>`) and the global ones. A key with no
    /// known source still names its variable, so that [`variable`] can say
    /// what is wrong with it.
    pub fn env_names(&self, bot: Option<&str>) -> BTreeSet<String> {
        let own = bot.map(|b| format!("{b}.{ENV_PREFIX}"));
        self.values
            .keys()
            .filter_map(|key| {
                own.as_deref()
                    .and_then(|p| key.strip_prefix(p))
                    .or_else(|| key.strip_prefix(ENV_PREFIX))
            })
            .map(|rest| {
                ENV_SOURCES
                    .iter()
                    .find_map(|s| rest.strip_suffix(&format!(".{s}")))
                    .unwrap_or(rest)
                    .to_string()
            })
            .collect()
    }

    /// The value of exactly `key`.
    fn raw(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    /// The bot's own value (`<bot>.<key>`), else the global one.
    pub fn get(&self, bot: Option<&str>, key: &str) -> Option<&str> {
        bot.and_then(|b| self.values.get(&format!("{b}.{key}")))
            .or_else(|| self.values.get(key))
            .map(String::as_str)
    }
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if value.len() >= 2 && value.starts_with(quote) && value.ends_with(quote) {
            return &value[1..value.len() - 1];
        }
    }
    value
}

/// Warns when others can read the config file, which may hold a token.
pub fn check_mode(path: &Path) {
    if let Ok(meta) = std::fs::metadata(path)
        && meta.permissions().mode() & 0o077 != 0
    {
        eprintln!(
            "amaru-bot: warning: {0} can be read by others; run: chmod 600 '{0}'",
            path.display()
        );
    }
}

/// A secret: from the environment variable `env_var`, else the key `key`,
/// else the output of the command in `<key>_command`. Never printed.
pub fn secret(
    config: &Config,
    bot: Option<&str>,
    env_var: &str,
    key: &str,
) -> Result<Option<String>> {
    if let Some(value) = env(env_var) {
        return Ok(Some(value));
    }
    if let Some(value) = config.get(bot, key) {
        return Ok(Some(value.to_string()));
    }
    let command_key = format!("{key}_command");
    match config.get(bot, &command_key) {
        Some(command) => run_secret_command(&command_key, command),
        None => Ok(None),
    }
}

/// The value of the variable `name` for `bot`, from its one source: the
/// bot's own `<bot>.env.<NAME>.<source>` wins over the global one. A
/// relative `.source` path is relative to the config file's folder, and
/// `~/` is the home folder. Never printed.
pub fn variable(config: &Config, bot: Option<&str>, name: &str, dir: &Path) -> Result<String> {
    let levels = bot
        .map(|b| format!("{b}.{ENV_PREFIX}{name}"))
        .into_iter()
        .chain([format!("{ENV_PREFIX}{name}")]);
    for base in levels {
        let set: Vec<(&str, &str)> = ENV_SOURCES
            .iter()
            .filter_map(|s| Some((*s, config.raw(&format!("{base}.{s}"))?)))
            .collect();
        let value = match set.as_slice() {
            [] => continue,
            [("value", value)] => Some((*value).to_string()),
            [("command", command)] => run_secret_command(&format!("{base}.command"), command)?,
            [(_, path)] => read_source(&base, path, dir)?,
            _ => bail!("{base}: set only one of .value, .command and .source"),
        };
        return value.with_context(|| format!("{base} is empty"));
    }
    bail!("{ENV_PREFIX}{name}: set {ENV_PREFIX}{name}.value, .command or .source")
}

/// The content of a `.source` file, without the whitespace around it.
fn read_source(base: &str, path: &str, dir: &Path) -> Result<Option<String>> {
    let path = match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(PathBuf::from)
            .context("HOME is not set")?
            .join(rest),
        None => dir.join(path),
    };
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("{base}.source: cannot read {}", path.display()))?;
    Ok(Some(text.trim().to_string()).filter(|t| !t.is_empty()))
}

/// The first line a secret's command prints, without whitespace.
#[expect(
    clippy::disallowed_methods,
    reason = "amaru-bot is a synchronous CLI with no async runtime"
)]
fn run_secret_command(command_key: &str, command: &str) -> Result<Option<String>> {
    let output = Command::new("sh")
        .args(["-c", command])
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .with_context(|| format!("cannot run {command_key}"))?;
    if !output.status.success() {
        bail!("{command_key} failed");
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let first: String = text
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    Ok(Some(first).filter(|t| !t.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_like_the_shell_script() {
        let config = Config::parse(
            "# comment\n gh_token = \"abc\" \nimage='x/{bot}'\nbind = 1.2.3.4\nbind =\n\
             wanaku.image = local/{bot}:dev\nnot a setting\nfirst_port=1\nfirst_port = 2\n",
        );
        assert_eq!(config.get(None, "gh_token"), Some("abc"));
        assert_eq!(config.get(None, "image"), Some("x/{bot}"));
        assert_eq!(config.get(Some("wanaku"), "image"), Some("local/{bot}:dev"));
        assert_eq!(config.get(Some("camel"), "image"), Some("x/{bot}"));
        assert_eq!(config.get(None, "bind"), None);
        assert_eq!(config.get(None, "first_port"), Some("2"));
    }

    #[test]
    fn a_variable_comes_from_its_one_source_and_the_bots_own_wins() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("key.txt"), "\n  from-file \n").unwrap();
        let config = Config::parse(
            "env.KEY.value = all\nsaci.env.KEY.command = echo own\nsaci.env.URL.source = key.txt\n\
             camel.env.OTHER.value = x\nenv.TOKEN.command = echo t\n\
             env.BOTH.value = a\nenv.BOTH.command = echo b\nenv.OLD = x\nenv.EMPTY.command = true\n",
        );
        let get = |bot, name| variable(&config, bot, name, dir.path());
        assert_eq!(get(Some("saci"), "KEY").unwrap(), "own");
        assert_eq!(get(Some("wanaku"), "KEY").unwrap(), "all");
        assert_eq!(get(Some("saci"), "URL").unwrap(), "from-file");
        assert_eq!(get(None, "TOKEN").unwrap(), "t");
        let error = |name| format!("{:#}", get(None, name).unwrap_err());
        assert!(
            error("BOTH").contains("set only one of"),
            "{}",
            error("BOTH")
        );
        assert!(error("OLD").contains("env.OLD.value, .command or .source"));
        assert!(error("EMPTY").contains("env.EMPTY is empty"));
        assert!(error("URL").contains("env.URL.value"));
        let names: Vec<_> = config.env_names(Some("saci")).into_iter().collect();
        assert_eq!(names, ["BOTH", "EMPTY", "KEY", "OLD", "TOKEN", "URL"]);
        let names: Vec<_> = config.env_names(None).into_iter().collect();
        assert_eq!(names, ["BOTH", "EMPTY", "KEY", "OLD", "TOKEN"]);
    }
}
