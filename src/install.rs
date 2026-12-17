//! Installing agent CLIs from the web page.
//!
//! Amaru does not ship the agent CLIs: their licenses differ, and some, such
//! as IBM Bob, do not allow redistributing them. The operator installs each
//! one from the page instead, which runs the agent's `install` command line
//! (by default `npm install --global <package>`) as the user that runs the
//! daemon. npm installs into `~/.local` unless a prefix is already set, so
//! the CLI lands in the home directory, on the container's home volume.
//!
//! oh-my-pi is the exception: its npm bin runs through bun, so it installs
//! with `bun install --global` into `~/.bun` (`BUN_INSTALL`) instead.

use crate::{
    login::{self, Login, LoginView, Logins, Then},
    settings::{AgentSettings, DriverKind},
    setup,
};
use anyhow::{Result, bail};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};

/// Where npm installs when nothing else sets its prefix, under `HOME`.
pub const PREFIX: &str = ".local";
/// Where bun installs global packages when `BUN_INSTALL` is unset, under `HOME`.
pub const BUN_PREFIX: &str = ".bun";

/// The environment variable that moves where the driver's package manager
/// installs: `BUN_INSTALL` for oh-my-pi (bun), else npm's `NPM_CONFIG_PREFIX`.
const fn prefix_var(agent: &AgentSettings) -> &'static str {
    match agent.driver {
        DriverKind::Omp => "BUN_INSTALL",
        _ => "NPM_CONFIG_PREFIX",
    }
}

/// Start installing `name`, stopping an install already running for it.
/// Once the install has finished well, the agent's setup runs too (its
/// instructions file and `setup` steps), as at a daemon start, since a CLI
/// that was missing at the start could not be set up then. `base_dir` is
/// where the daemon file is.
pub fn start(
    installs: &Logins,
    base_dir: &Path,
    name: &str,
    agent: &AgentSettings,
) -> Result<LoginView> {
    let line = agent.install_command();
    let Some((program, args)) = line.split_first() else {
        bail!("installing from the page is turned off for agent {name}");
    };
    let mut cmd = login::program(program, args, &agent.env);
    cmd.stdin(Stdio::null());
    if let Some(prefix) = install_prefix(agent) {
        cmd.env(prefix_var(agent), prefix);
    }
    let then = set_up_after(base_dir, name, agent);
    Ok(installs.run_then(name, &mut cmd, Some(then))?.view())
}

fn set_up_after(base_dir: &Path, name: &str, agent: &AgentSettings) -> Then {
    let (base_dir, name, agent) = (base_dir.to_owned(), name.to_owned(), agent.clone());
    Box::new(move |login: Arc<Login>| {
        Box::pin(async move {
            if agent.instructions.is_none() && agent.setup.is_empty() {
                return String::new();
            }
            login.append(b"\nSetting the agent up\n");
            let failed = setup::prepare_agent(&base_dir, &name, &agent, &mut |line| {
                login.append(format!("{line}\n").as_bytes());
            })
            .await;
            match failed {
                0 => "set up".to_owned(),
                n => format!("but {n} setup step(s) failed"),
            }
        })
    })
}

/// The prefix the package manager installs into, under `HOME`: `~/.local`
/// for npm, `~/.bun` for bun. `None` when the agent's `env` or the daemon's
/// environment already sets a prefix, or there is no home directory.
fn install_prefix(agent: &AgentSettings) -> Option<PathBuf> {
    let (vars, under): (&[&str], &str) = match agent.driver {
        DriverKind::Omp => (&["BUN_INSTALL"], BUN_PREFIX),
        _ => (&["NPM_CONFIG_PREFIX", "npm_config_prefix"], PREFIX),
    };
    if vars.iter().any(|v| variable(agent, v).is_some()) {
        return None;
    }
    variable(agent, "HOME").map(|home| PathBuf::from(home).join(under))
}

/// A non-empty variable as the CLI sees it: the agent's `env` first.
fn variable(agent: &AgentSettings, name: &str) -> Option<OsString> {
    agent
        .env
        .get(name)
        .map(OsString::from)
        .or_else(|| std::env::var_os(name))
        .filter(|v| !v.is_empty())
}

/// What the operator accepts by installing the CLI, shown next to the
/// Install button when the terms are not plainly open source.
pub const fn notice(agent: &AgentSettings) -> Option<&'static str> {
    match agent.driver {
        DriverKind::Bob => Some(
            "IBM Bob Shell is IBM's program, licensed under IBM's International License \
             Agreement for Non-Warranted Programs. Installing it downloads it for you and \
             accepts that license; do not publish an image that contains it.",
        ),
        DriverKind::Claude => Some(
            "Claude Code is Anthropic's software; its use is subject to Anthropic's terms \
             (https://code.claude.com/docs/en/legal-and-compliance).",
        ),
        // Codex, OpenCode and oh-my-pi (MIT) are plainly open source.
        DriverKind::Codex | DriverKind::OpenCode | DriverKind::Omp => None,
    }
}

/// Whether the agent's `command` can be found: as a path, or on the `PATH`
/// the CLI sees.
pub fn installed(agent: &AgentSettings) -> bool {
    path(agent).is_some()
}

/// Where the agent's `command` is: itself when it is a path, else the first
/// match on the `PATH` the CLI sees.
pub fn path(agent: &AgentSettings) -> Option<PathBuf> {
    let command = Path::new(&agent.command);
    if command.components().count() > 1 {
        return executable(command).then(|| command.to_path_buf());
    }
    let search = variable(agent, "PATH")?;
    std::env::split_paths(&search)
        .map(|dir| dir.join(command))
        .find(|p| executable(p))
}

/// How long `--version` may take.
const VERSION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The first line `command --version` prints, when the CLI is installed.
pub async fn version(agent: &AgentSettings) -> Option<String> {
    let program = path(agent)?;
    let mut cmd = login::program(
        &program.display().to_string(),
        &["--version".to_owned()],
        &agent.env,
    );
    cmd.stdin(Stdio::null());
    let out = tokio::time::timeout(VERSION_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(line.chars().take(120).collect())
}

/// Start uninstalling `name`, stopping an install already running for it.
/// It shares the install's log, so the page shows one at a time.
pub fn uninstall(installs: &Logins, name: &str, agent: &AgentSettings) -> Result<LoginView> {
    let line = agent.uninstall_command();
    let Some((program, args)) = line.split_first() else {
        bail!("uninstalling from the page is turned off for agent {name}");
    };
    let mut cmd = login::program(program, args, &agent.env);
    cmd.stdin(Stdio::null());
    if let Some(prefix) = install_prefix(agent) {
        cmd.env(prefix_var(agent), prefix);
    }
    Ok(installs.run(name, &mut cmd)?.view())
}

/// What went wrong with an install, and what to do about it.
#[derive(Clone, Debug, serde::Serialize, PartialEq, Eq)]
pub struct Diagnosis {
    /// `permission`, `network`, `npm_missing`, `bun_missing`, `not_on_path`
    /// or `failed`.
    pub kind: &'static str,
    pub summary: String,
    pub hint: String,
}

/// Read a finished install's log. `None` while it runs or when it went well
/// and the command can be found.
pub fn diagnose(agent: &AgentSettings, view: &LoginView) -> Option<Diagnosis> {
    let exit = view.exit.as_deref()?;
    let found = installed(agent);
    if exit.starts_with("finished") {
        return (!found).then(|| not_on_path(agent));
    }
    Some(classify(agent, &view.output.to_lowercase(), exit))
}

fn classify(agent: &AgentSettings, log: &str, exit: &str) -> Diagnosis {
    let has = |words: &[&str]| words.iter().any(|w| log.contains(w));
    if has(&["eacces", "eperm", "permission denied"]) {
        return denied(agent);
    }
    if has(&[
        "enotfound",
        "etimedout",
        "econnreset",
        "eai_again",
        "network",
    ]) {
        return Diagnosis {
            kind: "network",
            summary: "npm could not reach the package registry.".to_owned(),
            hint: "Check the network and any proxy settings (HTTPS_PROXY, npm's registry), then install again.".to_owned(),
        };
    }
    Diagnosis {
        kind: "failed",
        summary: format!("The install {exit}."),
        hint: "Read the log above for the first error; run the install command in a terminal as the daemon's user to see more.".to_owned(),
    }
}

/// The installer could not write: an installation problem, never a sign-in one.
fn denied(agent: &AgentSettings) -> Diagnosis {
    let prefix = install_prefix(agent).map_or_else(
        || "the prefix that is set".to_owned(),
        |p| p.display().to_string(),
    );
    Diagnosis {
        kind: "permission",
        summary: "the installer could not write where it installs: this is an installation problem, not a sign-in problem.".to_owned(),
        hint: format!(
            "Let the user that runs the daemon write to {prefix}, or set {} in the runtime's env to a directory it owns, then install again.",
            prefix_var(agent)
        ),
    }
}

fn not_on_path(agent: &AgentSettings) -> Diagnosis {
    Diagnosis {
        kind: "not_on_path",
        summary: format!(
            "The install finished, but {} is not on the PATH the daemon gives the CLI.",
            agent.command
        ),
        hint: format!(
            "Add the installer's bin directory ({}/bin) to PATH, or set the runtime's command to the full path.",
            install_prefix(agent).map_or_else(
                || "the install prefix".to_owned(),
                |p| p.display().to_string()
            )
        ),
    }
}

/// When the install command could not even start, such as npm or bun missing.
pub fn diagnose_start(agent: &AgentSettings, error: &anyhow::Error) -> Diagnosis {
    let program = agent.install_command().first().cloned().unwrap_or_default();
    let (kind, tool) = match agent.driver {
        DriverKind::Omp => ("bun_missing", "bun (https://bun.sh)"),
        _ => ("npm_missing", "npm (Node.js)"),
    };
    Diagnosis {
        kind,
        summary: format!("{program} could not run: {error:#}."),
        hint: format!(
            "Install {tool} for the daemon's user, or set the runtime's install command in the daemon file."
        ),
    }
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, time::Duration};

    fn agent(dir: &Path, install: Option<Vec<String>>) -> AgentSettings {
        AgentSettings {
            driver: DriverKind::Bob,
            command: "fake-bob".into(),
            args: vec![],
            model: None,
            reasoning_effort: None,
            env: BTreeMap::from([
                ("HOME".to_owned(), dir.display().to_string()),
                (
                    "PATH".to_owned(),
                    format!("{}:/usr/bin:/bin", dir.join(".local/bin").display()),
                ),
            ]),
            login: None,
            login_with_key: None,
            login_status: None,
            setup: Vec::new(),
            instructions: None,
            install,
            uninstall: None,
            logout: None,
            endpoint: None,
        }
    }

    #[test]
    fn each_driver_installs_its_npm_package() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = agent(dir.path(), None);
        assert_eq!(
            a.install_command().last().map(String::as_str),
            Some("@ibm/bob")
        );
        a.driver = DriverKind::Codex;
        assert_eq!(a.install_command()[..3], ["npm", "install", "--global"]);
        assert_eq!(
            a.install_command().last().map(String::as_str),
            Some("@openai/codex")
        );
        a.driver = DriverKind::Claude;
        assert_eq!(
            a.install_command().last().map(String::as_str),
            Some("@anthropic-ai/claude-code")
        );
        a.driver = DriverKind::OpenCode;
        assert_eq!(
            a.install_command().last().map(String::as_str),
            Some("@opencode/cli")
        );
        assert_eq!(notice(&a), None);
    }

    /// oh-my-pi installs with bun, not npm, into `~/.bun` (`BUN_INSTALL`).
    #[test]
    fn omp_installs_with_bun() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = agent(dir.path(), None);
        a.driver = DriverKind::Omp;
        assert_eq!(a.install_command()[..3], ["bun", "install", "--global"]);
        assert_eq!(
            a.install_command().last().map(String::as_str),
            Some("@oh-my-pi/pi-coding-agent")
        );
        assert_eq!(a.uninstall_command()[..3], ["bun", "remove", "--global"]);
        assert_eq!(notice(&a), None);
        assert_eq!(install_prefix(&a), Some(dir.path().join(".bun")));
        a.env.insert("BUN_INSTALL".into(), "/opt/bun".into());
        assert_eq!(install_prefix(&a), None);
        let missing = diagnose_start(&a, &anyhow::anyhow!("No such file"));
        assert_eq!(missing.kind, "bun_missing");
        assert!(missing.hint.contains("bun"));
        assert!(denied(&a).hint.contains("BUN_INSTALL"));
    }

    #[tokio::test]
    async fn installs_into_the_home_prefix_and_then_finds_the_command() {
        let dir = tempfile::tempdir().unwrap();
        // A stand-in for npm: put an executable in "$NPM_CONFIG_PREFIX/bin".
        let script = r#"mkdir -p "$NPM_CONFIG_PREFIX/bin" && printf '#!/bin/sh\n' > "$NPM_CONFIG_PREFIX/bin/fake-bob" && chmod +x "$NPM_CONFIG_PREFIX/bin/fake-bob" && echo installed"#;
        let mut a = agent(
            dir.path(),
            Some(vec!["sh".into(), "-c".into(), script.into()]),
        );
        // The setup step runs the freshly installed command.
        a.setup = vec![vec![]];
        assert!(!installed(&a));
        let installs = Logins::default();
        start(&installs, dir.path(), "bob", &a).unwrap();
        let mut view = installs.get("bob").unwrap();
        for _ in 0..100 {
            if !view.running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            view = installs.get("bob").unwrap();
        }
        assert_eq!(view.exit.as_deref(), Some("finished, set up"));
        assert!(view.output.contains("setup bob: ok"));
        assert!(view.output.contains("installed"));
        assert!(installed(&a));
    }

    #[test]
    fn an_empty_install_turns_the_button_off_and_a_set_prefix_wins() {
        let dir = tempfile::tempdir().unwrap();
        let off = agent(dir.path(), Some(vec![]));
        assert!(start(&Logins::default(), dir.path(), "bob", &off).is_err());
        let mut a = agent(dir.path(), None);
        assert_eq!(install_prefix(&a), Some(dir.path().join(".local")));
        a.env.insert("NPM_CONFIG_PREFIX".into(), "/opt/npm".into());
        assert_eq!(install_prefix(&a), None);
    }

    fn view(output: &str, exit: &str) -> LoginView {
        LoginView {
            running: false,
            output: output.into(),
            exit: Some(exit.into()),
            started_at: String::new(),
        }
    }

    #[test]
    fn tells_install_problems_apart_from_sign_in_problems() {
        let dir = tempfile::tempdir().unwrap();
        let a = agent(dir.path(), None);
        let denied = view(
            "npm ERR! code EACCES\nnpm ERR! permission denied, mkdir '/usr/lib/node_modules'",
            "failed with exit code 243",
        );
        let d = diagnose(&a, &denied).unwrap();
        assert_eq!(d.kind, "permission");
        assert!(d.summary.contains("not a sign-in problem"));
        assert!(d.hint.contains(".local"));
        let offline = view("npm ERR! code ENOTFOUND", "failed with exit code 1");
        assert_eq!(diagnose(&a, &offline).unwrap().kind, "network");
        let other = view("boom", "failed with exit code 2");
        assert_eq!(diagnose(&a, &other).unwrap().kind, "failed");
        // Finished, but the command is not on the PATH.
        assert_eq!(
            diagnose(&a, &view("", "finished")).unwrap().kind,
            "not_on_path"
        );
        let running = LoginView {
            running: true,
            exit: None,
            ..view("", "")
        };
        assert!(diagnose(&a, &running).is_none());
        let missing = diagnose_start(&a, &anyhow::anyhow!("No such file"));
        assert_eq!(missing.kind, "npm_missing");
    }

    /// The version, retried: a script just written can be "busy" while
    /// another test forks.
    async fn settled_version(a: &AgentSettings) -> Option<String> {
        for _ in 0..20 {
            if let Some(v) = version(a).await {
                return Some(v);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        None
    }

    #[tokio::test]
    async fn finds_the_path_and_version_and_uninstalls() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let cli = bin.join("fake-bob");
        std::fs::write(&cli, "#!/bin/sh\necho 'fake-bob 1.2.3'\n").unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&cli, mode).unwrap();
        let mut a = agent(dir.path(), None);
        assert_eq!(path(&a), Some(cli.clone()));
        assert_eq!(settled_version(&a).await.as_deref(), Some("fake-bob 1.2.3"));
        assert_eq!(a.uninstall_command()[..3], ["npm", "uninstall", "--global"]);
        let removal = format!("rm {}", cli.display());
        a.uninstall = Some(vec!["sh".into(), "-c".into(), removal]);
        let installs = Logins::default();
        uninstall(&installs, "bob", &a).unwrap();
        for _ in 0..100 {
            if !installs.get("bob").unwrap().running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!installed(&a));
        assert_eq!(version(&a).await, None);
        a.uninstall = Some(vec![]);
        assert!(uninstall(&installs, "bob", &a).is_err());
    }
}
