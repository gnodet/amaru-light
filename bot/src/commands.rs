//! The commands that run and inspect bots.

use crate::config::{
    self, Config, DEFAULT_BIND, DEFAULT_FIRST_PORT, DEFAULT_WANAKU_PORT_OFFSET, Paths,
};
use crate::ports::{self, CONTAINER_PORT, Ports, WANAKU_PORT};
use crate::runtime::{BOT_LABEL, PORT_LABEL, PREFIX, Runtime};
use anyhow::{Context, Result, bail};
use std::io::{IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

/// A bot's name and the name of its container and volume.
pub struct Bot {
    pub name: String,
    pub container: String,
}

impl Bot {
    /// Lowercase letters and digits, in words joined by single dashes.
    pub fn new(name: &str) -> Result<Self> {
        if !valid_name(name) {
            bail!("'{name}' is not a bot name (lowercase letters, digits and dashes)");
        }
        Ok(Self {
            name: name.to_string(),
            container: format!("{PREFIX}{name}"),
        })
    }
}

/// Variables amaru-bot sets itself, from `gh_token` and `web_token`.
const OWN_VARIABLES: [&str; 2] = ["GH_TOKEN", "AMARU_WEB_TOKEN"];

/// A variable an `env.<NAME>` key may set: a variable name, and not one
/// amaru-bot sets itself.
fn check_env_name(name: &str) -> Result<()> {
    let valid = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid {
        bail!("env.{name}: '{name}' is not a variable name (letters, digits and _)");
    }
    if OWN_VARIABLES.contains(&name) {
        let key = if name == "GH_TOKEN" {
            "gh_token"
        } else {
            "web_token"
        };
        bail!("env.{name}: set {key} instead");
    }
    Ok(())
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('-').all(|w| {
            !w.is_empty()
                && w.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// Options of `run` and `restart`.
#[derive(Clone, Default, clap::Args)]
pub struct RunOptions {
    /// Use this host port (and keep it for the bot).
    #[arg(long)]
    pub port: Option<u16>,
    /// Use this image instead of the configured one.
    #[arg(long)]
    pub image: Option<String>,
    /// Pull the image before the bot starts.
    #[arg(long)]
    pub pull: bool,
}

/// The config file, the state and, once asked for, the runtime.
pub struct Session {
    pub paths: Paths,
    pub config: Config,
    runtime: Option<Runtime>,
}

impl Session {
    pub fn load() -> Result<Self> {
        let paths = Paths::from_env()?;
        let config = Config::load(&paths.config)?;
        Ok(Self {
            paths,
            config,
            runtime: None,
        })
    }

    /// The runtime, found the first time it is needed.
    fn runtime(&mut self) -> Result<Runtime> {
        if self.runtime.is_none() {
            self.runtime = Some(Runtime::resolve(self.config.get(None, "runtime"))?);
        }
        self.runtime.clone().context("no runtime")
    }

    fn bind(&self) -> String {
        self.config
            .get(None, "bind")
            .unwrap_or(DEFAULT_BIND)
            .to_string()
    }

    fn ports(&self) -> Ports {
        Ports::new(&self.paths.state)
    }

    /// The image: `--image`, else `image` of the config file with `{bot}`
    /// replaced by the bot's name.
    fn image(&self, bot: &Bot, image: Option<&str>) -> Result<String> {
        let template = image
            .or_else(|| self.config.get(Some(&bot.name), "image"))
            .with_context(|| {
                format!(
                    "no image for {}: set image in {} (such as quay.io/<you>/amaru-light-{{bot}}:latest)",
                    bot.name,
                    self.paths.config.display()
                )
            })?;
        Ok(template.replace("{bot}", &bot.name))
    }

    fn first_port(&self, bot: &Bot) -> Result<u16> {
        match self.config.get(Some(&bot.name), "first_port") {
            None => Ok(DEFAULT_FIRST_PORT),
            Some(p) => p
                .parse()
                .ok()
                .filter(|&p| p > 0)
                .with_context(|| format!("first_port: '{p}' is not a port")),
        }
    }

    /// How far above the bot's web port its Wanaku Admin UI is published.
    fn wanaku_port_offset(&self, bot: &Bot) -> Result<u16> {
        match self.config.get(Some(&bot.name), "wanaku_port_offset") {
            None => Ok(DEFAULT_WANAKU_PORT_OFFSET),
            Some(o) => o
                .parse()
                .ok()
                .filter(|&o| o > 0)
                .with_context(|| format!("wanaku_port_offset: '{o}' is not a positive number")),
        }
    }

    fn gh_token(&self, bot: &Bot) -> Result<String> {
        config::check_mode(&self.paths.config);
        config::secret(
            &self.config,
            Some(&bot.name),
            "AMARU_BOT_GH_TOKEN",
            "gh_token",
        )?
        .with_context(|| {
            format!(
                "no GitHub token for {}: set gh_token in {} (or run: amaru-bot init)",
                bot.name,
                self.paths.config.display()
            )
        })
    }

    fn web_token(&self, bot: &Bot) -> Result<Option<String>> {
        config::secret(
            &self.config,
            Some(&bot.name),
            "AMARU_BOT_WEB_TOKEN",
            "web_token",
        )
    }

    /// The variables the config file sets in the bot's container, such as
    /// the key of a model endpoint: `env.<NAME>.value`, `.command` (from a
    /// password manager) or `.source` (from a file).
    fn container_env(&self, bot: &Bot) -> Result<Vec<(String, String)>> {
        let dir = self.paths.config.parent().unwrap_or(Path::new("."));
        let names = self.config.env_names(Some(&bot.name));
        if !names.is_empty() {
            config::check_mode(&self.paths.config);
        }
        names
            .into_iter()
            .map(|name| {
                // A misspelt source, such as `env.KEY.vlaue`, keeps its dot.
                if let Some((var, source)) = name.rsplit_once('.') {
                    bail!(
                        "env.{var}.{source}: '{source}' is not a source; use .value, .command or .source"
                    );
                }
                check_env_name(&name)?;
                let value = config::variable(&self.config, Some(&bot.name), &name, dir)?;
                Ok((name, value))
            })
            .collect()
    }

    fn url(&mut self, bot: &Bot) -> Result<String> {
        let bind = self.bind();
        let port = self
            .runtime()?
            .label(&bot.container, PORT_LABEL)
            .unwrap_or_default();
        Ok(format!("http://{bind}:{port}"))
    }
}

// --- run ---------------------------------------------------------------------

pub fn run(ctx: &mut Session, bot: &Bot, options: &RunOptions) -> Result<()> {
    if !clear_container(ctx, bot)? {
        return Ok(());
    }
    let image = ctx.image(bot, options.image.as_deref())?;
    let (port, wanaku_port) = claim_ports(ctx, bot, options.port)?;
    let launch = Launch {
        token: ctx.gh_token(bot)?,
        web_token: ctx.web_token(bot)?,
        env: ctx.container_env(bot)?,
        port,
        wanaku_port,
        bind: ctx.bind(),
    };
    let runtime = ctx.runtime()?;
    if options.pull {
        runtime.quiet(["pull", &image], &format!("could not pull {image}"))?;
    }
    let volume = volume(&runtime, bot, &image);
    launch.start(&runtime, bot, &image, &volume)?;
    println!(
        "Started {} on http://{}:{} ({image})",
        bot.name, launch.bind, launch.port
    );
    println!("Wanaku Admin UI: {}", launch.wanaku_url());
    let wait = config::env("AMARU_BOT_TOKEN_WAIT")
        .and_then(|w| w.parse().ok())
        .unwrap_or(15);
    show_web_token(ctx, bot, wait)
}

/// Picks the bot's host port and records it, under the lock, with the port
/// of its Wanaku Admin UI: the web port plus `wanaku_port_offset`, which
/// must be free too.
fn claim_ports(ctx: &Session, bot: &Bot, wanted: Option<u16>) -> Result<(u16, u16)> {
    let offset = ctx.wanaku_port_offset(bot)?;
    let ports = ctx.ports();
    let _lock = ports.lock()?;
    let bind = ctx.bind();
    let port = ports.pick(&bot.name, wanted, ctx.first_port(bot)?, &bind)?;
    let wanaku = port
        .checked_add(offset)
        .with_context(|| format!("port {port} plus wanaku_port_offset {offset} is past 65535"))?;
    if let Some(owner) = ports.owner_of(wanaku) {
        bail!(
            "port {wanaku} (Wanaku of {}) is {owner}'s; change wanaku_port_offset",
            bot.name
        );
    }
    if ports::busy(&bind, wanaku) {
        bail!(
            "port {wanaku} (Wanaku of {}) is in use on this host; change wanaku_port_offset",
            bot.name
        );
    }
    ports.record(&bot.name, port)?;
    Ok((port, wanaku))
}

/// Makes way for the bot's container: false when it already runs.
fn clear_container(ctx: &mut Session, bot: &Bot) -> Result<bool> {
    let runtime = ctx.runtime()?;
    match runtime.state(&bot.container).as_deref() {
        None => Ok(true),
        Some("running") => {
            println!("{} is already running on {}", bot.name, ctx.url(bot)?);
            Ok(false)
        }
        Some(state) => {
            if runtime.label(&bot.container, BOT_LABEL).is_none() {
                bail!(
                    "a container named {} exists ({state}) and was not started by amaru-bot; remove it first",
                    bot.container
                );
            }
            runtime.quiet(["rm", &bot.container], "could not remove the old container")?;
            Ok(true)
        }
    }
}

/// The volume on the image's home: /home/amaru, or /home/mini-amaru in
/// images built before the base image renamed its user. A missing image is
/// pulled first, as `run` would, so that its home is known.
fn volume(runtime: &Runtime, bot: &Bot, image: &str) -> String {
    let home = runtime.image_home(image).or_else(|| {
        runtime.quiet(["pull", image], "").ok()?;
        runtime.image_home(image)
    });
    let home = home.unwrap_or_else(|| "/home/amaru".to_string());
    let suffix = if runtime.is_podman() { ":U" } else { "" };
    format!("{}:{home}{suffix}", bot.container)
}

/// How a bot's container is started: its tokens and its host addresses.
struct Launch {
    token: String,
    web_token: Option<String>,
    /// More variables from the config file (`env.<NAME>`).
    env: Vec<(String, String)>,
    port: u16,
    /// Wanaku's Admin UI, next to the web page.
    wanaku_port: u16,
    bind: String,
}

impl Launch {
    fn wanaku_url(&self) -> String {
        format!("http://{}:{}/admin/", self.bind, self.wanaku_port)
    }

    /// Publishes Wanaku's Admin UI where the web page is, and tells the
    /// daemon its port, for the link on the web page.
    fn wanaku_args(&self) -> [String; 4] {
        [
            "-p".into(),
            format!("{}:{}:{WANAKU_PORT}", self.bind, self.wanaku_port),
            "-e".into(),
            format!("AMARU_WANAKU_UI_PORT={}", self.wanaku_port),
        ]
    }

    /// Starts the container. The tokens and the config file's variables are
    /// set in the runtime's environment and copied with `-e NAME`, so they
    /// are never in a command line.
    /// `--init` runs a small init as process 1 that reaps what the agents
    /// leave behind. Wanaku saves its state when it stops, which takes up
    /// to 10 seconds: `--stop-timeout 30` gives it the time.
    fn start(&self, runtime: &Runtime, bot: &Bot, image: &str, volume: &str) -> Result<()> {
        let port = self.port;
        let mut command = runtime.command();
        command
            .args(["run", "--rm", "-d", "--init", "--stop-timeout", "30"])
            .args(["--name", &bot.container])
            .args(["--label", &format!("{BOT_LABEL}={}", bot.name)])
            .args(["--label", &format!("{PORT_LABEL}={port}")])
            .args(["-p", &format!("{}:{port}:{CONTAINER_PORT}", self.bind)])
            .args(self.wanaku_args())
            .args(["-e", "GH_TOKEN", "-e", "AMARU_WEB_TOKEN"])
            .env("GH_TOKEN", &self.token)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        match &self.web_token {
            Some(t) => command.env("AMARU_WEB_TOKEN", t),
            None => command.env_remove("AMARU_WEB_TOKEN"),
        };
        for (name, value) in &self.env {
            command.args(["-e", name]).env(name, value);
        }
        command.args(["-v", volume, image]);
        let status = command
            .status()
            .context("cannot run the container runtime")?;
        if !status.success() {
            bail!("could not start {} from {image}", bot.name);
        }
        Ok(())
    }
}

// --- web token ---------------------------------------------------------------

/// Reads the token the bot made in its state directory (`state_dir` of its
/// daemon file, or /data without one; relative to the daemon file).
const READ_WEB_TOKEN: &str = r#"
f=/config/amaru.yaml
d=$(sed -n "s/^state_dir:[[:space:]]*\([^[:space:]#]*\).*/\1/p" "$f" 2>/dev/null | head -n 1)
case "$d" in
    "") d=/data ;;
    /*) ;;
    *) d=/config/$d ;;
esac
cat "$d/web-token" 2>/dev/null"#;

/// The configured web token, else the one the running bot made.
fn bot_web_token(ctx: &mut Session, bot: &Bot) -> Result<Option<String>> {
    if let Some(token) = ctx.web_token(bot)? {
        return Ok(Some(token));
    }
    let made = ctx
        .runtime()?
        .output(["exec", &bot.container, "sh", "-c", READ_WEB_TOKEN]);
    Ok(made.filter(|t| !t.is_empty()))
}

/// Prints the web token, waiting up to `wait` seconds for the bot to make it.
#[expect(
    clippy::disallowed_methods,
    reason = "a short CLI wait, with no async runtime"
)]
fn show_web_token(ctx: &mut Session, bot: &Bot, wait: u64) -> Result<()> {
    for i in 0..=wait {
        if let Some(token) = bot_web_token(ctx, bot)? {
            println!("Web token: {token}");
            return Ok(());
        }
        if i < wait {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    println!(
        "Web token: not there yet; run: amaru-bot token {} (images before amaru-light#76 need none)",
        bot.name
    );
    Ok(())
}

pub fn token(ctx: &mut Session, bot: &Bot) -> Result<()> {
    if let Some(token) = ctx.web_token(bot)? {
        println!("{token}");
        return Ok(());
    }
    require_running(ctx, bot)?;
    let token = bot_web_token(ctx, bot)?.with_context(|| {
        format!(
            "{} has no web token yet (images before amaru-light#76 need none)",
            bot.name
        )
    })?;
    println!("{token}");
    Ok(())
}

// --- stop, restart, forget ---------------------------------------------------

pub fn stop(ctx: &mut Session, bots: &[String], all: bool) -> Result<()> {
    let names = if all {
        let running = ctx.runtime()?.bots(false);
        if running.is_empty() {
            println!("No bot is running");
        }
        running
    } else {
        bots.to_vec()
    };
    for name in names {
        let bot = Bot::new(&name)?;
        let runtime = ctx.runtime()?;
        if runtime.state(&bot.container).as_deref() != Some("running") {
            println!("{} is not running", bot.name);
            continue;
        }
        runtime.quiet(
            ["stop", &bot.container],
            &format!("could not stop {}", bot.name),
        )?;
        println!("Stopped {}", bot.name);
    }
    Ok(())
}

#[expect(
    clippy::disallowed_methods,
    reason = "a short CLI wait, with no async runtime"
)]
pub fn restart(ctx: &mut Session, bot: &Bot, options: &RunOptions) -> Result<()> {
    let runtime = ctx.runtime()?;
    if runtime.state(&bot.container).as_deref() == Some("running") {
        runtime.quiet(
            ["stop", &bot.container],
            &format!("could not stop {}", bot.name),
        )?;
    }
    // With --rm the runtime removes the container once it stops.
    for _ in 0..30 {
        if runtime.state(&bot.container).is_none() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    run(ctx, bot, options)
}

pub fn forget(ctx: &mut Session, bot: &Bot) -> Result<()> {
    if ctx.runtime()?.state(&bot.container).as_deref() == Some("running") {
        bail!("{} is running; stop it first", bot.name);
    }
    let ports = ctx.ports();
    let _lock = ports.lock()?;
    ports.forget(&bot.name)?;
    println!(
        "Released the port of {} (its volume {} is kept)",
        bot.name, bot.container
    );
    Ok(())
}

// --- logs, amaru -------------------------------------------------------------

fn require_running(ctx: &mut Session, bot: &Bot) -> Result<()> {
    if ctx.runtime()?.state(&bot.container).as_deref() != Some("running") {
        bail!("{} is not running", bot.name);
    }
    Ok(())
}

pub fn logs(ctx: &mut Session, bot: &Bot, args: &[String]) -> Result<()> {
    let runtime = ctx.runtime()?;
    if runtime.state(&bot.container).is_none() {
        bail!("{} is not running", bot.name);
    }
    let err = runtime
        .command()
        .arg("logs")
        .args(args)
        .arg(&bot.container)
        .exec();
    Err(err).context("cannot run the container runtime")
}

pub fn amaru(ctx: &mut Session, bot: &Bot, args: &[String]) -> Result<()> {
    require_running(ctx, bot)?;
    let mut command = ctx.runtime()?.command();
    command.arg("exec");
    if stdin_is_terminal() && std::io::stdout().is_terminal() {
        command.arg("-it");
    }
    let err = command
        .args([&bot.container, "/app/bin/amaru", "-c", "/config/amaru.yaml"])
        .args(args)
        .exec();
    Err(err).context("cannot run the container runtime")
}

// --- status, list, config ----------------------------------------------------

pub fn status(ctx: &mut Session, bot: Option<&Bot>) -> Result<()> {
    if let Some(bot) = bot {
        return status_of(ctx, bot);
    }
    let running = ctx.runtime()?.bots(false);
    if running.is_empty() {
        println!("No bot is running");
        return Ok(());
    }
    println!("{:<32} {:<28} IMAGE", "BOT", "URL");
    for name in running {
        let bot = Bot::new(&name)?;
        let url = ctx.url(&bot)?;
        let image = ctx.runtime()?.inspect(&bot.container, "{{.Config.Image}}");
        println!("{name:<32} {url:<28} {}", image.unwrap_or_default());
    }
    Ok(())
}

fn status_of(ctx: &mut Session, bot: &Bot) -> Result<()> {
    let state = ctx.runtime()?.state(&bot.container);
    println!("bot:       {}", bot.name);
    println!(
        "container: {} ({})",
        bot.container,
        state.as_deref().unwrap_or("none")
    );
    if state.as_deref() == Some("running") {
        println!("url:       {}", ctx.url(bot)?);
        let format = "image:     {{.Config.Image}}\nstarted:   {{.State.StartedAt}}";
        if let Some(details) = ctx.runtime()?.inspect(&bot.container, format) {
            println!("{details}");
        }
        match bot_web_token(ctx, bot)? {
            Some(token) => println!("token:     {token}"),
            None => println!("token:     not there yet"),
        }
    } else {
        print_stopped(ctx, bot);
    }
    println!("volume:    {}", bot.container);
    if let Some(env) = env_names(&ctx.config, Some(&bot.name)) {
        println!("env:       {env}");
    }
    Ok(())
}

/// What `status` shows of a bot that is not running: its port and image.
fn print_stopped(ctx: &Session, bot: &Bot) {
    let port = ctx.ports().port_of(&bot.name);
    println!(
        "port:      {}",
        port.map_or("none".to_string(), |p| p.to_string())
    );
    let image = ctx
        .image(bot, None)
        .unwrap_or_else(|_| "not set".to_string());
    println!("image:     {image}");
}

pub fn list(ctx: &mut Session) -> Result<()> {
    let ports = ctx.ports();
    let mut bots: Vec<String> = ports.entries().into_iter().map(|(b, _)| b).collect();
    bots.extend(ctx.runtime()?.bots(true));
    bots.sort();
    bots.dedup();
    if bots.is_empty() {
        println!("No bot is known yet; start one with: amaru-bot run <bot>");
        return Ok(());
    }
    println!("{:<32} {:<6} STATE", "BOT", "PORT");
    for name in bots {
        let Ok(bot) = Bot::new(&name) else { continue };
        let state = ctx.runtime()?.state(&bot.container);
        let port = ports
            .port_of(&name)
            .map_or("-".to_string(), |p| p.to_string());
        println!(
            "{name:<32} {port:<6} {}",
            state.as_deref().unwrap_or("stopped")
        );
    }
    Ok(())
}

pub fn show_config(ctx: &Session) -> Result<()> {
    let c = &ctx.config;
    let missing = if ctx.paths.config.is_file() {
        ""
    } else {
        " (missing)"
    };
    println!("config:     {}{missing}", ctx.paths.config.display());
    println!("ports:      {}", ctx.ports().path().display());
    println!("runtime:    {}", runtime_source(c));
    println!("image:      {}", c.get(None, "image").unwrap_or("not set"));
    println!("bind:       {}", ctx.bind());
    let or = |key: &str, default: u16| c.get(None, key).map_or(default.to_string(), str::to_string);
    println!("first_port: {}", or("first_port", DEFAULT_FIRST_PORT));
    let offset = or("wanaku_port_offset", DEFAULT_WANAKU_PORT_OFFSET);
    println!("wanaku_port_offset: {offset}");
    println!(
        "gh_token:   {}",
        secret_source(c, "AMARU_BOT_GH_TOKEN", "gh_token", "not set")
    );
    let made = "made by each bot (see: amaru-bot token <bot>)";
    println!(
        "web_token:  {}",
        secret_source(c, "AMARU_BOT_WEB_TOKEN", "web_token", made)
    );
    let env = env_names(c, None).unwrap_or_else(|| "none".to_string());
    println!("env:        {env}");
    config::check_mode(&ctx.paths.config);
    Ok(())
}

/// The configured runtime, or the one found.
fn runtime_source(config: &Config) -> String {
    config.get(None, "runtime").map_or_else(
        || match Runtime::resolve(None) {
            Ok(r) => format!("{} (found)", r.program()),
            Err(_) => "none found (podman or docker)".to_string(),
        },
        str::to_string,
    )
}

/// The names of the variables the config file sets, never their values.
fn env_names(config: &Config, bot: Option<&str>) -> Option<String> {
    let names: Vec<String> = config.env_names(bot).into_iter().collect();
    (!names.is_empty()).then(|| names.join(" "))
}

/// Where a secret comes from, never the secret itself.
fn secret_source(config: &Config, env_var: &str, key: &str, unset: &str) -> String {
    if config::env(env_var).is_some() {
        format!("set ({env_var})")
    } else if config.get(None, key).is_some() {
        "set".to_string()
    } else if config.get(None, &format!("{key}_command")).is_some() {
        format!("from {key}_command")
    } else {
        unset.to_string()
    }
}

// --- init --------------------------------------------------------------------

pub fn init(ctx: &Session) -> Result<()> {
    let path = &ctx.paths.config;
    if path.exists() {
        bail!("{} already exists; edit it instead", path.display());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let token = if stdin_is_terminal() {
        ask_token()?
    } else {
        String::new()
    };
    let mut file = create_private(path)?;
    file.write_all(initial_config(&token).as_bytes())
        .with_context(|| format!("cannot write {}", path.display()))?;
    println!("Wrote {}", path.display());
    Ok(())
}

fn create_private(path: &std::path::Path) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("cannot create {}", path.display()))
}

/// Reads the bot's token from the terminal without echoing it.
#[expect(
    clippy::disallowed_methods,
    reason = "init asks for the token on a terminal"
)]
fn ask_token() -> Result<String> {
    eprint!("GitHub token of the bot account (not shown; empty to set it later): ");
    let echo = |on: bool| {
        let _ = std::process::Command::new("stty")
            .arg(if on { "echo" } else { "-echo" })
            .stdin(Stdio::inherit())
            .status();
    };
    echo(false);
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    echo(true);
    eprintln!();
    read.context("cannot read the token")?;
    Ok(line.trim().to_string())
}

fn initial_config(token: &str) -> String {
    let token_line = if token.is_empty() {
        "# gh_token = <the bot's GitHub token>".to_string()
    } else {
        format!("gh_token = {token}")
    };
    format!(
        "# amaru-bot settings. See: amaru-bot --help\n\
         {token_line}\n\
         # gh_token_command = pass show my-bot\n\
         # The image of each bot; {{bot}} is the bot's name. Local builds:\n\
         image = localhost/amaru-light-{{bot}}:dev\n\
         # Or the images your CI pushes:\n\
         # image = quay.io/<you>/amaru-light-{{bot}}:latest\n\
         # runtime = podman      # or docker; without it, podman when installed, else docker\n\
         bind = {DEFAULT_BIND}\n\
         first_port = {DEFAULT_FIRST_PORT}\n"
    )
}

/// Whether a person is typing: amaru-bot is a command, not a server.
#[expect(
    clippy::disallowed_methods,
    reason = "a command may ask a person at a terminal"
)]
fn stdin_is_terminal() -> bool {
    std::io::stdin().is_terminal()
}
