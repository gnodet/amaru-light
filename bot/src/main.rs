#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
//! amaru-bot: runs Amaru Light coding bots in Podman or Docker containers,
//! one container, volume and host port per bot, and scaffolds new bots.

mod commands;
mod config;
mod ports;
mod runtime;
mod scaffold;

use anyhow::Result;
use clap::{Parser, Subcommand};
use commands::{Bot, RunOptions, Session};
use std::process::ExitCode;

const CONFIG_HELP: &str = "\
A bot named <bot> runs as the container amaru-light-<bot>, with the volume
amaru-light-<bot> on the image's home directory, from the image `image` in
the config file with {bot} replaced. Each bot keeps the host port it got the
first time, so its address does not change; ports are recorded in
$XDG_STATE_HOME/amaru-bot/ports ($AMARU_BOT_STATE overrides the folder).

The config file is $AMARU_BOT_CONFIG, else $XDG_CONFIG_HOME/amaru-bot/config
(~/.config/amaru-bot/config). It holds `key = value` lines:

  gh_token = <the bot's GitHub token>
  gh_token_command = pass show my-bot    # instead of gh_token
  image = quay.io/<you>/amaru-light-{bot}:latest
  runtime = podman                       # or docker; default: podman when
                                         # installed, else docker
  bind = 127.0.0.1                       # host address of the web ports
  first_port = 8766                      # the first port to hand out
  wanaku_port_offset = 100               # Wanaku's Admin UI: web port + this
  web_token = <the web page's token>     # optional
  web_token_command = pass show my-bot-web  # instead of web_token
  env.LLM_API_KEY.value = <a value>      # a variable in the container
  env.LLM_API_KEY.command = pass show llm   # or: from a command
  env.LLM_API_KEY.source = ~/.llm-key    # or: from a file

Any key can be set for one bot by prefixing it with the bot's name, such as
`midnight-saci.image = localhost/amaru-light-midnight-saci:dev`.
AMARU_BOT_GH_TOKEN overrides the token. GH_TOKEN in your shell is never used:
it is likely your own token, not the bot's.

With web_token set, the bot gets it as AMARU_WEB_TOKEN; without it, the bot
makes one at its first start and keeps it in its volume. `run`, `status <bot>`
and `token <bot>` print either. AMARU_BOT_WEB_TOKEN overrides web_token;
AMARU_WEB_TOKEN in your shell is never used.

Each env.<NAME>.<source> key sets the variable NAME in the bot's container:
.value is the value, .command the first line the command prints, .source the
content of a file (relative to the config file's folder). Set one source per
variable. Use it for example for the key of a self-hosted model endpoint
that a runtime's `endpoint.key_env` names. The Amaru daemon gives these variables to every agent it starts, and
one set here wins over a secret of the same name stored on its web page.
GH_TOKEN and AMARU_WEB_TOKEN come from gh_token and web_token instead.

The tokens and variables reach the container through the runtime's
environment (`-e GH_TOKEN` with no value), never through its command line.";

#[derive(Parser)]
#[command(name = "amaru-bot", version, about, after_long_help = CONFIG_HELP)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write a config file and ask for the bot account's token.
    Init,
    /// Write the folder of a new bot: Containerfile, amaru.yaml, project.yaml.
    New(scaffold::NewBot),
    /// Start a bot (it gets its own host port).
    Run {
        bot: String,
        #[command(flatten)]
        options: RunOptions,
    },
    /// Stop bots (the volume and the port are kept).
    Stop {
        #[arg(required_unless_present = "all")]
        bots: Vec<String>,
        /// Stop every running bot.
        #[arg(long, conflicts_with = "bots")]
        all: bool,
    },
    /// Stop a bot, then run it again.
    Restart {
        bot: String,
        #[command(flatten)]
        options: RunOptions,
    },
    /// Show the bot's logs (other options go to the runtime's `logs`).
    Logs {
        bot: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// The running bots, or one bot in detail.
    Status { bot: Option<String> },
    /// Every known bot, its port and its state.
    #[command(visible_alias = "ls")]
    List,
    /// Run `amaru -c /config/amaru.yaml <args>` in the bot (doctor, claim, ...).
    Amaru {
        bot: String,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Release the bot's host port.
    Forget { bot: String },
    /// Print the token the bot's web page asks for.
    Token { bot: String },
    /// Show the settings (never the GitHub token).
    Config,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match dispatch(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("amaru-bot: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(command: Command) -> Result<()> {
    if let Command::New(new) = &command {
        return new_bot(new);
    }
    let mut ctx = Session::load()?;
    match command {
        Command::Init => commands::init(&ctx),
        Command::Run { bot, options } => commands::run(&mut ctx, &Bot::new(&bot)?, &options),
        Command::Stop { bots, all } => commands::stop(&mut ctx, &bots, all),
        Command::Restart { bot, options } => {
            commands::restart(&mut ctx, &Bot::new(&bot)?, &options)
        }
        Command::Logs { bot, args } => commands::logs(&mut ctx, &Bot::new(&bot)?, &args),
        Command::Status { bot } => {
            let bot = bot.as_deref().map(Bot::new).transpose()?;
            commands::status(&mut ctx, bot.as_ref())
        }
        Command::List => commands::list(&mut ctx),
        Command::Amaru { bot, args } => commands::amaru(&mut ctx, &Bot::new(&bot)?, &args),
        Command::Forget { bot } => commands::forget(&mut ctx, &Bot::new(&bot)?),
        Command::Token { bot } => commands::token(&mut ctx, &Bot::new(&bot)?),
        Command::Config => commands::show_config(&ctx),
        Command::New(_) => Ok(()),
    }
}

fn new_bot(new: &scaffold::NewBot) -> Result<()> {
    let folder = scaffold::create(new)?;
    println!("Wrote {} ({} bot)", folder.display(), new.kind.name());
    println!("Next: set your bot account and repository in amaru.yaml and project.yaml,");
    println!(
        "then build and start it; see {}/README.md.",
        folder.display()
    );
    Ok(())
}
