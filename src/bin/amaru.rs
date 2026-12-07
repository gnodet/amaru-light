#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
//! `amaru`: the daemon and its command line.

use amaru_light::{
    actions::{self, Claimed},
    app::services,
    cleanup,
    forge::jira::{Curl, Jira},
    guard::Guard,
    lifecycle::Services,
    process,
    scheduler::{Intake, Scheduler},
    setup,
    ticket::State,
};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::{path::PathBuf, process::ExitCode, sync::Arc, time::Duration};
use tokio::sync::watch;

#[derive(Parser)]
#[command(
    name = "amaru",
    version,
    about = "Personal AI software delivery daemon"
)]
struct Cli {
    /// The daemon settings file.
    #[arg(short, long, global = true, default_value = "amaru.yaml")]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the daemon and its web page: claim matching issues and keep every
    /// ticket moving.
    Serve,
    /// Queue one issue, `owner/name#42` or its URL; with --now, work on it
    /// right away.
    Claim {
        issue: String,
        #[arg(long)]
        now: bool,
        /// Analyze the issue and comment on it instead of implementing it.
        #[arg(long)]
        analyze: bool,
        /// The agent to work on it, by its name in the daemon file, instead
        /// of the project's default.
        #[arg(long)]
        agent: Option<String>,
    },
    /// Work through the open issues of a milestone, then stop.
    Drain {
        repo: String,
        #[arg(long)]
        milestone: String,
    },
    /// List recent tickets, or show one ticket's events.
    Status {
        #[arg(long)]
        ticket: Option<i64>,
    },
    /// Let a blocked ticket continue where it stopped.
    Unblock { ticket: i64 },
    /// Give a ticket's agent directions, in its own session: a blocked
    /// ticket continues with them, and a running agent is stopped and
    /// resumed with them.
    Guide {
        ticket: i64,
        /// The directions, as words on the command line.
        #[arg(required_unless_present = "file", conflicts_with = "file")]
        message: Vec<String>,
        /// Read the directions from a file instead.
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Skip a ticket's checks once: the next time they would run, the
    /// ticket goes on as if they passed. Running checks stop, and a ticket
    /// blocked on failing checks continues.
    SkipChecks { ticket: i64 },
    /// Publish a blocked ticket whose work is committed: run the checks
    /// (unless skipped), then push the branch and open or update the pull
    /// request, without another agent turn.
    Publish { ticket: i64 },
    /// Switch a ticket to another agent, by its name in the daemon file. It
    /// takes over at the next agent turn, in a new session that starts from
    /// the commits made so far.
    Agent { ticket: i64, agent: String },
    /// Choose the agent new tickets of a project get, instead of the one in
    /// the project file; without an agent, go back to that one.
    DefaultAgent { repo: String, agent: Option<String> },
    /// Stop working on a ticket.
    Cancel { ticket: i64 },
    /// Delete the worktrees, build output and all, that no unfinished ticket
    /// uses. The daemon does this on every poll; this does it now, also
    /// while the daemon runs.
    Clean {
        /// Also delete the worktrees of blocked tickets. Their branches stay,
        /// and unblocking recreates the worktree.
        #[arg(long)]
        blocked: bool,
        /// List what would be deleted, and delete nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Check the tools and credentials the daemon needs.
    Doctor,
}

fn main() -> ExitCode {
    // As process 1 in a container, stay behind as its init.
    if let Some(code) = amaru_light::init::supervise() {
        return code;
    }
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("error: cannot start the runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(Box::pin(dispatch(cli))) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn dispatch(cli: Cli) -> Result<()> {
    if matches!(cli.command, Command::Doctor) {
        return doctor(&cli.config).await;
    }
    let svc = services(&cli.config)?;
    match cli.command {
        Command::Serve => run(svc, Intake::Autonomous, true).await,
        Command::Claim {
            issue,
            now,
            analyze,
            agent,
        } => Box::pin(claim(svc, &issue, now, analyze, agent.as_deref())).await,
        Command::Drain { repo, milestone } => {
            run(svc, Intake::Milestone { repo, milestone }, false).await
        }
        Command::Clean { blocked, dry_run } => clean(&svc, blocked, dry_run).await,
        Command::Doctor => Ok(()),
        other => operate(&svc, other).await,
    }
}

/// The commands that act on one ticket or project for the operator.
async fn operate(svc: &Services, command: Command) -> Result<()> {
    match command {
        Command::Status { ticket } => status(svc, ticket),
        Command::Unblock { ticket } => resume(svc, ticket).await,
        Command::Guide {
            ticket,
            message,
            file,
        } => guide(svc, ticket, &message, file.as_deref()).await,
        Command::SkipChecks { ticket } => skip_checks(svc, ticket).await,
        Command::Publish { ticket } => publish(svc, ticket).await,
        Command::Agent { ticket, agent } => switch_agent(svc, ticket, &agent),
        Command::DefaultAgent { repo, agent } => default_agent(svc, &repo, agent.as_deref()),
        Command::Cancel { ticket } => cancel(svc, ticket),
        _ => unreachable!("dispatch runs the other commands"),
    }
}

/// Get the guard's model before any work starts. Without a working guard no
/// ticket may run, so a failure stops the daemon; `guard: {enabled: false}`
/// in the daemon file turns the guard off.
async fn prepare_guard(svc: &Services) -> Result<()> {
    let Some(guard) = Guard::of(&svc.settings) else {
        eprintln!("warning: the prompt guard is off; any issue text reaches the agent");
        return Ok(());
    };
    eprintln!("preparing the prompt guard (the first start downloads its model)");
    guard.download().await.context(
        "the prompt guard is not ready; install amaru-guard, \
         or set `guard: {enabled: false}` in the daemon file",
    )
}

/// Run the scheduler, and with `web` the web page, until the scheduler is
/// done or Ctrl-C is pressed.
async fn run(svc: Arc<Services>, intake: Intake, web: bool) -> Result<()> {
    prepare_guard(&svc).await?;
    let (stop, stop_rx) = watch::channel(false);
    let server = if web && svc.settings.daemon.web.enabled {
        Some(amaru_light::web::start(Arc::clone(&svc), stop_rx.clone()).await?)
    } else {
        None
    };
    // The web page is already up, so the agents can be signed in while the
    // setup steps run; a failed step is reported and work starts anyway.
    let failed = setup::prepare(&svc.settings).await;
    if failed > 0 {
        eprintln!("agent setup: {failed} step(s) failed; they run again at the next start");
    }
    let ctrl_c = stop.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("stopping; unfinished tickets resume on the next start");
            let _ = ctrl_c.send(true);
        }
    });
    let result = Box::pin(Arc::new(Scheduler::new(svc, intake)).run(stop_rx)).await;
    let _ = stop.send(true);
    if let Some(server) = server {
        // The server ends with the stop signal; a panic in it is not ours.
        let _ = server.await;
    }
    result
}

async fn claim(
    svc: Arc<Services>,
    reference: &str,
    now: bool,
    analyze: bool,
    agent: Option<&str>,
) -> Result<()> {
    match actions::claim(&svc, reference, analyze, agent).await? {
        Claimed::Queued(t) => println!("queued {} as ticket {}", t.reference(), t.id),
        Claimed::Exists(t) => println!(
            "{} already has an unfinished ticket: {} ({})",
            t.reference(),
            t.id,
            t.state
        ),
    }
    if now {
        return run(svc, Intake::Manual, false).await;
    }
    Ok(())
}

fn switch_agent(svc: &Services, ticket: i64, agent: &str) -> Result<()> {
    actions::choose_agent(svc, ticket, agent, "command line")?;
    println!("ticket {ticket} works with {agent} from its next agent turn");
    Ok(())
}

fn default_agent(svc: &Services, repo: &str, agent: Option<&str>) -> Result<()> {
    let now = actions::choose_default_agent(svc, repo, agent)?;
    println!("new tickets of {repo} get {now}");
    Ok(())
}

fn status(svc: &Services, ticket: Option<i64>) -> Result<()> {
    let Some(id) = ticket else {
        for t in svc.store.recent(30)? {
            let pr = t.pr_number.map(|n| format!(" PR #{n}")).unwrap_or_default();
            let reason = t
                .reason
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default();
            println!("{:>4}  {:<18} {}{pr}{reason}", t.id, t.state, t.reference());
        }
        return Ok(());
    };
    let t = svc.store.get(id)?.context("no such ticket")?;
    println!("{} {}: {}\n", t.reference(), t.state, t.title);
    for event in svc.store.events(id, 0)? {
        println!("{}  {:<14} {}", event.at, event.kind, event.payload);
    }
    Ok(())
}

async fn resume(svc: &Services, id: i64) -> Result<()> {
    let ticket = actions::resume(svc, id).await?;
    println!("ticket {id} continues from {}", ticket.state);
    Ok(())
}

async fn skip_checks(svc: &Services, id: i64) -> Result<()> {
    let ticket = actions::skip_checks(svc, id, "command line").await?;
    println!(
        "ticket {id} ({}) skips its next checks, at the daemon's next poll",
        ticket.state
    );
    Ok(())
}

async fn publish(svc: &Services, id: i64) -> Result<()> {
    actions::publish(svc, id, "command line").await?;
    println!(
        "ticket {id} runs its checks, then pushes its branch and opens its pull request, at the daemon's next poll"
    );
    Ok(())
}

async fn guide(
    svc: &Services,
    id: i64,
    message: &[String],
    file: Option<&std::path::Path>,
) -> Result<()> {
    let text = match file {
        Some(path) => std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?,
        None => message.join(" "),
    };
    let ticket = actions::guide(svc, id, &text, "command line").await?;
    let when = if ticket.state == State::AwaitingReview {
        "runs a turn for it, checks and pushes"
    } else {
        "receives it in its next turn, and a running agent is restarted with it"
    };
    println!(
        "guidance saved for ticket {id} ({}): the agent {when} at the daemon's next poll",
        ticket.state
    );
    Ok(())
}

fn cancel(svc: &Services, id: i64) -> Result<()> {
    actions::cancel(svc, id)?;
    println!("ticket {id} cancelled; a running daemon stops it at once");
    Ok(())
}

async fn clean(svc: &Services, blocked: bool, dry_run: bool) -> Result<()> {
    let options = cleanup::Sweep {
        blocked,
        dry_run,
        ..Default::default()
    };
    let all = cleanup::sweep(svc, &options).await?;
    let (failed, removed): (Vec<_>, Vec<_>) = all.into_iter().partition(|r| r.error.is_some());
    let verb = if dry_run { "would delete" } else { "deleted" };
    for gone in &removed {
        let size = cleanup::human(gone.bytes);
        println!("{verb} {size:>9}  {}", gone.path.display());
    }
    for kept in &failed {
        let error = kept.error.as_deref().unwrap_or_default();
        eprintln!("cannot delete {}: {error}", kept.path.display());
    }
    let total = cleanup::human(removed.iter().map(|r| r.bytes).sum());
    println!("{verb} {} worktree(s), {total}", removed.len());
    if !failed.is_empty() {
        bail!("{} worktree(s) could not be deleted", failed.len());
    }
    Ok(())
}

/// Run a tool and report whether it works.
async fn probe(label: &str, program: &str, args: &[&str]) -> bool {
    let cwd = std::env::temp_dir();
    let result = process::capture(program, args, &cwd, Duration::from_secs(30)).await;
    match &result {
        Ok(out) => println!("ok    {label}: {}", out.lines().next().unwrap_or_default()),
        Err(e) => println!("FAIL  {label}: {e:#}"),
    }
    result.is_ok()
}

/// Reach every Jira server the projects use, with their tokens.
async fn check_jira(settings: &amaru_light::settings::Settings) -> bool {
    let mut ok = true;
    let jira: Vec<_> = settings
        .projects
        .iter()
        .filter_map(|p| p.jira.clone())
        .collect();
    if !jira.is_empty() {
        ok &= probe("curl", "curl", &["--version"]).await;
    }
    let http = std::sync::Arc::new(Curl::default());
    for config in jira {
        let label = format!("jira {}", config.project);
        match Jira::new(config, http.clone()).check().await {
            Ok(text) => println!("ok    {label}: {text}"),
            Err(e) => {
                println!("FAIL  {label}: {e:#}");
                ok = false;
            }
        }
    }
    ok
}

async fn doctor(config: &std::path::Path) -> Result<()> {
    let settings = amaru_light::settings::Settings::load(config)?;
    println!("ok    settings: {} project(s)", settings.projects.len());
    let mut ok = probe("git", "git", &["--version"]).await;
    ok &= probe("gh", &settings.daemon.gh, &["auth", "status"]).await;
    for (name, agent) in &settings.daemon.agents {
        ok &= probe(&format!("agent {name}"), &agent.command, &["--version"]).await;
        ok &= signed_in(name, agent).await;
    }
    ok &= check_jira(&settings).await;
    let guard = &settings.daemon.guard;
    if guard.enabled {
        ok &= probe("guard", &guard.command, &["--version"]).await;
    } else {
        println!("off   guard: any issue text reaches the agent");
    }
    if !ok {
        bail!("some checks failed");
    }
    Ok(())
}

/// Whether the agent CLI is signed in: the daemon takes no work for it
/// while it is not.
async fn signed_in(name: &str, agent: &amaru_light::settings::AgentSettings) -> bool {
    let found = amaru_light::login::readiness(agent).await;
    let detail = found.detail.lines().next().unwrap_or_default();
    let mark = if found.ready { "ok  " } else { "FAIL" };
    println!("{mark}  agent {name} sign-in: {detail}");
    found.ready
}
