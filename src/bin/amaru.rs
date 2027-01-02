#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
//! `amaru`: the daemon and its command line.

use amaru_light::{
    actions::{self, Claimed},
    app::{default_home, env, live},
    cleanup,
    configure::{self, Document},
    diagnostics::{self, Status},
    guard::{Guard, Loaded},
    host::client,
    lifecycle::Services,
    live::Live,
    scheduler::{Intake, Scheduler},
    settings::{Level, Settings},
    setup,
    ticket::{AdoptMode, State},
};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::watch,
};

#[derive(Parser)]
#[command(
    name = "amaru",
    version = amaru_light::VERSION.as_str(),
    about = "Personal AI software delivery daemon"
)]
struct Cli {
    /// The daemon settings file. Without one, `amaru.yaml` in the working
    /// directory is read when it exists; else the daemon starts with its
    /// defaults and is set up on the web page.
    #[arg(short, long, global = true, env = "AMARU_CONFIG")]
    config: Option<PathBuf>,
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
        /// Review a pull request and post the review on it.
        #[arg(long, conflicts_with_all = ["analyze", "babysit", "takeover", "effort", "plan", "no_plan"])]
        review: bool,
        /// The agent to work on it, a runtime's name or `profile:<id>`,
        /// instead of the project's default.
        #[arg(long)]
        agent: Option<String>,
        /// Adopt a PR by pushing to its head branch (babysit mode).
        #[arg(long, conflicts_with = "takeover")]
        babysit: bool,
        /// Adopt a PR by opening a new PR on a bot-owned branch.
        #[arg(long, conflicts_with = "babysit")]
        takeover: bool,
        /// The effort level: lite, balanced or max.
        #[arg(long)]
        effort: Option<Level>,
        /// Plan before implementing (used from #29).
        #[arg(long)]
        plan: bool,
        /// Do not plan before implementing (used from #29).
        #[arg(long, conflicts_with = "plan")]
        no_plan: bool,
        /// Work on the project's fork first, and open the upstream pull
        /// request once promoted and approved.
        #[arg(long, conflicts_with = "no_promote")]
        promote: bool,
        /// Open the pull request upstream directly, whatever the project's
        /// `promote` says.
        #[arg(long)]
        no_promote: bool,
    },
    /// Put a merged pull request on other branches too: one ticket, and one pull
    /// request, for each.
    Backport {
        /// `owner/name#number`, or the URL of the pull request.
        pull_request: String,
        /// The branches to put it on.
        #[arg(required = true)]
        branches: Vec<String>,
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
    /// Switch a ticket to another agent, a runtime's name or `profile:<id>`.
    /// It takes over at the next agent turn, in a new session that starts
    /// from the commits made so far.
    Agent { ticket: i64, agent: String },
    /// Choose the agent new tickets of a project get, instead of the
    /// project's own; without an agent, go back to that one.
    DefaultAgent { repo: String, agent: Option<String> },
    /// Stop working on a ticket. Its issue is not claimed again by itself:
    /// retry or guide the ticket, claim the issue, or take its label off and,
    /// after the next poll, put it on again.
    Cancel { ticket: i64 },
    /// Delete the worktrees, build output and all, that no unfinished ticket
    /// uses. The daemon does this on every poll; this does it now, also
    /// while the daemon runs.
    Clean {
        /// Also delete the worktrees of blocked tickets. Their branches stay,
        /// and unblocking recreates the worktree.
        #[arg(long)]
        blocked: bool,
        /// Instead of deleting worktrees, free the build output of those kept
        /// for a review, and of blocked ones still kept, with each project's
        /// `workspace.clean` command; the checkout, the branch and
        /// uncommitted work stay. It cannot see the jobs of a running daemon:
        /// it relies on the tickets' states alone, and leaves alone the
        /// tickets waiting for a worker slot. Prefer the Disk page while one
        /// runs: it frees those too. It covers only this machine: the daemon,
        /// and its Disk page, free the build output on remote hosts.
        #[arg(long, conflicts_with = "blocked")]
        build: bool,
        /// List what would be deleted or freed, and change nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Check the tools and credentials the daemon needs.
    Doctor,
    /// Run as a remote host for a daemon: connect out to it, and run the
    /// processes and file operations it sends, inside one root directory.
    /// The token comes from the environment variable AMARU_HOST_TOKEN.
    Host {
        /// The daemon's address; `http://` only for a loopback address.
        #[arg(long)]
        url: String,
        /// This host's name.
        #[arg(long)]
        name: String,
        /// The only directory calls may touch; created when missing.
        #[arg(long, default_value = "~/.amaru-host")]
        root: PathBuf,
    },
    /// Write the runtimes, projects and policy to a file, or take them from
    /// one.
    #[command(subcommand)]
    Config(ConfigCommand),
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// Print the runtimes, the projects, the profiles they name and the
    /// policy as YAML. Secrets, accounts and the values of environment
    /// variables are left out.
    Export,
    /// Create and change what the files name, all or nothing: an export, a
    /// project file, or a daemon file of an earlier release. Nothing is
    /// deleted.
    Apply {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Check the files and list the changes, and keep none.
        #[arg(long)]
        dry_run: bool,
        /// Take only what changed in the files since they were last applied
        /// with this option, and keep what was set on the web page meanwhile.
        #[arg(long)]
        changes: bool,
    },
}

/// Whether this process was started as `amaru-guard`. The container image
/// links that name to `amaru`, which has the guard's code in it already, so
/// that the image holds ONNX Runtime once.
fn started_as_guard() -> bool {
    std::env::args_os()
        .next()
        .is_some_and(|name| Path::new(&name).file_name() == Some(OsStr::new("amaru-guard")))
}

fn main() -> ExitCode {
    if started_as_guard() {
        return amaru_guard::cli::main();
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == amaru_plugin::sandbox::ARGUMENT)
    {
        return amaru_plugin::sandbox::main();
    }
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

#[allow(clippy::too_many_lines)]
async fn dispatch(cli: Cli) -> Result<()> {
    let config = cli.config.as_deref();
    if matches!(cli.command, Command::Doctor) {
        return doctor(config).await;
    }
    if let Command::Host { url, name, root } = &cli.command {
        return host(url, name, root).await;
    }
    let live = live(config)?;
    let svc = live.current();
    match cli.command {
        Command::Config(command) => transfer(&svc, command),
        Command::Serve => run(live, Intake::Autonomous, true).await,
        cmd @ Command::Claim { .. } => Box::pin(run_claim(live, cmd)).await,
        Command::Drain { repo, milestone } => {
            run(live, Intake::Milestone { repo, milestone }, false).await
        }
        Command::Clean {
            build: true,
            dry_run,
            ..
        } => free_build(&svc, dry_run).await,
        Command::Clean {
            blocked, dry_run, ..
        } => clean(&svc, blocked, dry_run).await,
        Command::Doctor | Command::Host { .. } => Ok(()),
        other => operate(&svc, other).await,
    }
}

/// Serve a daemon's calls on this machine. It needs no settings or database.
async fn host(url: &str, name: &str, root: &std::path::Path) -> Result<()> {
    let token = std::env::var("AMARU_HOST_TOKEN").context("AMARU_HOST_TOKEN is not set")?;
    let config = client::Config::new(url, name, root, &token)?;
    client::run(config).await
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
        Command::Backport {
            pull_request,
            branches,
        } => backport(svc, &pull_request, &branches).await,
        Command::Agent { ticket, agent } => switch_agent(svc, ticket, &agent),
        Command::DefaultAgent { repo, agent } => default_agent(svc, &repo, agent.as_deref()),
        Command::Cancel { ticket } => cancel(svc, ticket).await,
        _ => unreachable!("dispatch runs the other commands"),
    }
}

fn transfer(svc: &Services, command: ConfigCommand) -> Result<()> {
    let (files, dry_run, changes) = match command {
        ConfigCommand::Export => {
            print!("{}", configure::export(&svc.store)?);
            return Ok(());
        }
        ConfigCommand::Apply {
            files,
            dry_run,
            changes,
        } => (files, dry_run, changes),
    };
    let documents: Vec<Document> = files
        .iter()
        .map(|f| Document::read(f))
        .collect::<Result<_>>()?;
    let applied = if changes {
        configure::apply_changes(svc, &documents, dry_run)?
    } else {
        configure::apply(svc, &documents, dry_run)?
    };
    report(&applied, dry_run);
    Ok(())
}

/// Say what an apply did, or would do.
fn report(applied: &configure::Applied, dry_run: bool) {
    for change in &applied.changes {
        println!("{change}");
    }
    for warning in &applied.warnings {
        eprintln!("warning: {warning}");
    }
    match (applied.changes.is_empty(), dry_run) {
        (true, _) => println!("nothing to change"),
        (false, true) => println!("dry run: nothing was changed"),
        (false, false) => {
            println!("applied; a running daemon takes it on SIGHUP or at its next start");
        }
    }
}

/// Get the guard's model before any work starts. A guard that is not ready
/// does not stop the daemon: each check it cannot make fails, and with
/// `on_error: block` (the default) no unchecked text reaches an agent.
async fn prepare_guard(live: &Live) {
    let svc = live.current();
    let Some(guard) = Guard::of(&svc.settings) else {
        eprintln!("warning: the prompt guard is off; any issue text reaches the agent");
        return;
    };
    eprintln!("preparing the prompt guard (the first start downloads its model)");
    // The built-in guard runs in the daemon: load its model once and keep it
    // in the services, so no check spawns a subprocess or reloads the model.
    if svc.settings.daemon.guard.in_process() {
        let settings = Arc::clone(&svc.settings);
        match tokio::task::spawn_blocking(move || Loaded::from_settings(&settings)).await {
            Ok(Ok(loaded)) => match live.set_classifier(Arc::new(loaded)) {
                Ok(()) => return,
                Err(e) => eprintln!("warning: cannot install the in-process prompt guard: {e:#}"),
            },
            Ok(Err(e)) => eprintln!(
                "warning: the prompt guard is not ready ({e:#}); the daemon falls back to \
                 spawning amaru-guard, or turn the guard off on the web page"
            ),
            Err(e) => eprintln!("warning: loading the prompt guard failed: {e}"),
        }
        return;
    }
    // A custom guard command: fetch the model through it so the first check
    // does not wait, and keep spawning it for every check.
    if let Err(e) = guard.download().await {
        eprintln!(
            "warning: the prompt guard is not ready ({e:#}); install amaru-guard, \
             or turn the guard off on the web page"
        );
    }
}

/// Say which keys to remove from the daemon file, while it may have them.
fn warn_deprecated(svc: &Services) {
    if let Some(text) = configure::deprecation(&svc.settings) {
        eprintln!("warning: {text}");
    }
}

/// Read the daemon file and the stored settings again on SIGHUP.
fn reload_on_hangup(live: Arc<Live>, config: Option<PathBuf>) -> Result<()> {
    let mut hangups = signal(SignalKind::hangup())?;
    tokio::spawn(async move {
        while hangups.recv().await.is_some() {
            let file = Settings::bootstrap(config.as_deref(), &default_home(), &env);
            match file.and_then(|f| live.reload_file(f)) {
                Ok(svc) => {
                    warn_deprecated(&svc);
                    eprintln!("settings read again");
                }
                Err(e) => eprintln!("settings not read again: {e:#}"),
            }
        }
    });
    Ok(())
}

/// Run the scheduler, and with `web` the web page, until the scheduler is
/// done, or Ctrl-C is pressed or SIGTERM comes.
async fn run(live: Arc<Live>, intake: Intake, web: bool) -> Result<()> {
    warn_deprecated(&live.current());
    if !web {
        amaru_light::scheduler::refuse_without_web(&live.current().settings, &intake)?;
    }
    prepare_guard(&live).await;
    let svc = live.current();
    let file = svc.settings.sources.file.clone();
    reload_on_hangup(Arc::clone(&live), file)?;
    let (stop, stop_rx) = watch::channel(false);
    let server = if web && svc.settings.daemon.web.enabled {
        Some(amaru_light::web::start(Arc::clone(&live), stop_rx.clone()).await?)
    } else {
        None
    };
    // The web page is already up, so the agents can be signed in while the
    // setup steps run; a failed step is reported and work starts anyway.
    let failed = setup::prepare(&svc).await;
    if failed > 0 {
        eprintln!("agent setup: {failed} step(s) failed; they run again at the next start");
    }
    reconcile_wanaku(&svc);
    start_cron(Arc::clone(&live), stop_rx.clone());
    stop_on_signal(stop.clone())?;
    let result = Box::pin(Arc::new(Scheduler::live(Arc::clone(&live), intake)).run(stop_rx)).await;
    shutdown(live, stop, server).await;
    result
}

async fn shutdown(
    live: Arc<Live>,
    stop: watch::Sender<bool>,
    server: Option<tokio::task::JoinHandle<()>>,
) {
    let _ = stop.send(true);
    if let Some(hub) = &live.current().hub {
        hub.close();
    }
    if let Some(server) = server {
        // The server ends with the stop signal; a panic in it is not ours.
        let _ = server.await;
    }
}

/// Put Wanaku's forwards in step with the MCP servers, while Wanaku is on;
/// no turn waits for it.
fn reconcile_wanaku(svc: &Services) {
    if let Some(wanaku) = svc.settings.daemon.wanaku.on() {
        let store = Arc::clone(&svc.store);
        tokio::spawn(amaru_light::wanaku::reconcile_at_start(
            wanaku.clone(),
            store,
        ));
    }
}

/// Stop on Ctrl-C, or on SIGTERM from the container's entrypoint or
/// `podman stop`.
fn stop_on_signal(stop: watch::Sender<bool>) -> Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::spawn(async move {
        let stopped = tokio::select! {
            r = tokio::signal::ctrl_c() => r.is_ok(),
            r = terminate.recv() => r.is_some(),
        };
        if stopped {
            eprintln!("stopping; unfinished tickets resume on the next start");
            let _ = stop.send(true);
        }
    });
    Ok(())
}

fn start_cron(live: Arc<Live>, stop: watch::Receiver<bool>) {
    tokio::spawn(async move {
        amaru_light::cron::run(live, stop).await;
    });
}

/// Babysit or takeover from the `--babysit`/`--takeover` flags.
const fn adopt_mode(babysit: bool, takeover: bool) -> Option<AdoptMode> {
    if babysit {
        Some(AdoptMode::Babysit)
    } else if takeover {
        Some(AdoptMode::Takeover)
    } else {
        None
    }
}

/// Unpack a `claim` command and run it.
async fn run_claim(live: Arc<Live>, cmd: Command) -> Result<()> {
    let Command::Claim {
        issue,
        now,
        analyze,
        review,
        agent,
        babysit,
        takeover,
        effort,
        plan,
        no_plan,
        promote,
        no_promote,
    } = cmd
    else {
        unreachable!("run_claim gets a claim command");
    };
    let opts = actions::ClaimOpts {
        analyze,
        review,
        agent: agent.as_deref(),
        adopt_mode: adopt_mode(babysit, takeover),
        effort,
        plan: plan.then_some(true).or(no_plan.then_some(false)),
        workflow: None,
        promote: (promote || no_promote).then_some(promote),
    };
    claim(live, &issue, now, opts).await
}

async fn claim(
    live: Arc<Live>,
    reference: &str,
    now: bool,
    opts: actions::ClaimOpts<'_>,
) -> Result<()> {
    let svc = live.current();
    if now {
        amaru_light::scheduler::refuse_without_web(&svc.settings, &Intake::Manual)?;
    }
    print_claim(&actions::claim(&svc, reference, opts).await?);
    if now {
        return run(live, Intake::Manual, false).await;
    }
    Ok(())
}

async fn backport(svc: &Services, pull_request: &str, branches: &[String]) -> Result<()> {
    for claim in actions::backport(svc, pull_request, branches).await? {
        print_claim(&claim);
    }
    Ok(())
}

fn print_claim(claim: &Claimed) {
    match claim {
        Claimed::Queued(t) => println!("queued {} as ticket {}", t.reference(), t.id),
        Claimed::Exists(t) => println!(
            "{} already has an unfinished ticket: {} ({})",
            t.reference(),
            t.id,
            t.state
        ),
    }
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

/// " PR #N" for a ticket with a pull request, else nothing.
fn pr_label(t: &amaru_light::ticket::Ticket) -> String {
    t.pr()
        .map_or_else(String::new, |p| format!(" PR #{}", p.number))
}

fn status(svc: &Services, ticket: Option<i64>) -> Result<()> {
    let Some(id) = ticket else {
        for t in svc.store.recent(30)? {
            let pr = pr_label(&t);
            let reason = t
                .reason
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default();
            let decision = t
                .review_decision()
                .map(|d| format!(", {d}"))
                .unwrap_or_default();
            println!(
                "{:>4}  {:<18} {}{pr}{decision}{reason}",
                t.id,
                t.state,
                t.reference()
            );
        }
        return Ok(());
    };
    let t = svc.store.get(id)?.context("no such ticket")?;
    println!("{} {}: {}\n", t.reference(), t.state, t.title);
    if let (Some(pr), Some(decision)) = (t.pr(), t.review_decision()) {
        println!("Pull request #{}: {decision}\n", pr.number);
    }
    for event in svc.store.events(id, 0)? {
        println!("{}  {:<14} {}", event.at, event.kind, event.payload);
    }
    Ok(())
}

async fn resume(svc: &Services, id: i64) -> Result<()> {
    let ticket = actions::resume(svc, id, "command line").await?;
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
    if ticket.state == State::Blocked {
        // Still blocked: its workflow waits for an approval or a form.
        println!(
            "guidance saved for ticket {id}: its workflow waits for an answer on the web page; \
             the next agent step receives the guidance once it is answered"
        );
        return Ok(());
    }
    let when = if ticket.is_discussion() {
        // A discussion never checks or pushes: the agent only replies.
        "replies to it, and a reply being written is cut off and goes on with it"
    } else if ticket.state == State::AwaitingReview {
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

async fn cancel(svc: &Services, id: i64) -> Result<()> {
    actions::cancel(svc, id).await?;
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
        let size = cleanup::human_opt(gone.bytes);
        println!("{verb} {size:>9}  {}", gone.path.display());
    }
    for kept in &failed {
        let error = kept.error.as_deref().unwrap_or_default();
        eprintln!("cannot delete {}: {error}", kept.path.display());
    }
    let total = cleanup::human_total(&removed);
    println!("{verb} {} worktree(s), {total}", removed.len());
    if !failed.is_empty() {
        bail!("{} worktree(s) could not be deleted", failed.len());
    }
    Ok(())
}

/// Free the build output of the worktrees kept for review or blocked, on
/// this machine: without the daemon there is no connection to the hosts.
/// This process has no queue of its own, so tickets waiting for a slot in a
/// running daemon are left alone.
async fn free_build(svc: &Services, dry_run: bool) -> Result<()> {
    let options = cleanup::Free {
        dry_run,
        idle: cleanup::Idle::Ignore,
        ..Default::default()
    };
    let all = cleanup::free_build(svc, &options).await?;
    let (failed, freed): (Vec<_>, Vec<_>) = all.into_iter().partition(|r| r.error.is_some());
    let verb = if dry_run { "would free ≤" } else { "freed" };
    for done in &freed {
        let size = cleanup::human_opt(done.bytes);
        println!("{verb} {size:>9}  {}", done.path.display());
    }
    for kept in &failed {
        let error = kept.error.as_deref().unwrap_or_default();
        eprintln!(
            "cannot free the build output of {}: {error}",
            kept.path.display()
        );
    }
    let total = cleanup::human_freed(&freed);
    println!("{verb} {total} in {} worktree(s)", freed.len());
    only_here(svc);
    if !failed.is_empty() {
        bail!("{} worktree(s) could not be freed", failed.len());
    }
    Ok(())
}

/// With hosts on, say that `amaru clean --build` covered only this machine.
fn only_here(svc: &Services) {
    if svc.settings.daemon.hosts.enabled {
        println!(
            "only this machine: the daemon frees the build output on remote hosts \
             (Disk page, \"Free build output\")"
        );
    }
}

/// Check the tools, accounts and settings the daemon needs.
async fn doctor(config: Option<&std::path::Path>) -> Result<()> {
    let svc = live(config)?.current();
    let file = svc.settings.sources.file.as_ref();
    let from = file.map_or_else(|| "no daemon file".to_owned(), |f| f.display().to_string());
    println!("ok    settings: {from}");
    let checks = diagnostics::run(&svc.settings, svc.forge.as_ref()).await;
    for check in &checks {
        let mark = match check.status {
            Status::Ok => "ok  ",
            Status::Warn => "warn",
            Status::Fail => "FAIL",
            Status::Off => "off ",
        };
        println!("{mark}  {}: {}", check.label, check.detail);
    }
    if !diagnostics::ready(&checks) {
        bail!("some checks failed");
    }
    Ok(())
}
