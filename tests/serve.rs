#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! `amaru serve` end to end: the real daemon, the real `gh` and `git`,
//! against simhub (a stand-in for GitHub) and simhub-agent (a scripted
//! agent CLI).
//!
//! These tests need `gh`, Git 2.38 or later and the simhub-agent binary, so
//! they are ignored by `cargo test`; run them with `make itest`.

use serde_json::{Value, json};
use simhub::{Comment, Fault, Item, JiraIssue, Simhub};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::{Child, Command};

const BOT_TOKEN: &str = "bot-token";
const JIRA_TOKEN: &str = "jira-token";

/// What the host may set that must not reach the daemon.
const UNSET: [&str; 17] = [
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "AMARU_CONFIG",
    "AMARU_STATE_DIR",
    "AMARU_LISTEN",
    "AMARU_GITHUB_HOST",
    "AMARU_WEB_TOKEN",
    "AMARU_WANAKU",
    "AMARU_WANAKU_UI_URL",
    "AMARU_WANAKU_UI_PORT",
    "GITHUB_TOKEN",
    "GH_HOST",
    "GH_ENTERPRISE_TOKEN",
];

/// The daemon's project: which driver runs the agent, and its check.
struct Setup {
    driver: &'static str,
    check: &'static str,
    /// More of the project file; `{jira}` stands for simhub's Jira URL.
    project: &'static str,
    /// The daemon file's `guard` settings.
    guard: &'static str,
    /// More of the runtime's entry in the daemon file, after its command.
    runtime: &'static str,
    /// `review.resolve_threads`: offer again a line comment left unanswered.
    resolve_threads: bool,
    /// More of the daemon file; `{wanaku}` stands for simhub's Wanaku URL.
    daemon: &'static str,
    /// Extra runtime entries in the daemon file, after the main one; `{bin}`
    /// stands for the simhub-agent path.
    extra_agents: &'static str,
    /// The project's `intake`.
    intake: &'static str,
    /// Enable remote hosts.
    hosts: bool,
    /// The project's fork; empty for a project the bot pushes to itself.
    fork: &'static str,
}

const DEFAULT: Setup = Setup {
    driver: "claude",
    check: "test -f feature.txt",
    project: "",
    guard: "{enabled: false}",
    runtime: "",
    resolve_threads: false,
    daemon: "",
    extra_agents: "",
    intake: "{labels: [amaru]}",
    hosts: false,
    fork: "bot/app",
};

const HOST_TOKEN: &str = "test-host-token";

/// A running `amaru serve`, the simhub it talks to and the scripted agent.
struct World {
    dir: tempfile::TempDir,
    hub: Simhub,
    port: u16,
    daemon: Option<Child>,
    hosts: Vec<Child>,
    hosts_enabled: bool,
}

impl World {
    /// simhub with `me/app`, the person `me`, the bot `bot` (no write
    /// access, so it works from the fork `bot/app`), and the daemon's files.
    async fn new(setup: &Setup) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let hub = Simhub::start(dir.path()).await.unwrap();
        hub.add_user("me", "me-token");
        hub.add_user("bot", BOT_TOKEN);
        hub.add_user("jira-bot", JIRA_TOKEN);
        hub.create_repo("me/app", &[("README", "hi\n")])
            .await
            .unwrap();
        let port = free_port();
        write_files(dir.path(), port, setup, &hub);
        Self {
            dir,
            hub,
            port,
            daemon: None,
            hosts: Vec::new(),
            hosts_enabled: setup.hosts,
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    /// What the agent does, turn by turn (see simhub-agent).
    fn scenario(&self, scenario: &Value) {
        let path = self.root().join("agent/scenario.json");
        std::fs::write(path, scenario.to_string()).unwrap();
    }

    /// The turns the agent took, in order.
    fn turns(&self) -> Vec<Value> {
        let log = self.root().join("agent/turns.jsonl");
        let text = std::fs::read_to_string(log).unwrap_or_default();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn start(&mut self) {
        let log = std::fs::File::create(self.root().join("daemon.log")).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_amaru"));
        command
            .arg("--config")
            .arg(self.root().join("daemon.yaml"))
            .arg("serve")
            .current_dir(self.root())
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .kill_on_drop(true);
        isolate(&mut command, self.root(), &self.hub);
        if self.hosts_enabled {
            command.env("AMARU_HOST_TOKEN", HOST_TOKEN);
        }
        self.daemon = Some(command.spawn().unwrap());
    }

    /// Start a remote host process and wait for it to connect.
    async fn start_host(&mut self, name: &str) {
        let host_root = self.root().join(format!("host-{name}"));
        std::fs::create_dir_all(&host_root).unwrap();
        let log_file = std::fs::File::create(self.root().join(format!("host-{name}.log"))).unwrap();
        let url = format!("http://127.0.0.1:{}", self.port);
        let mut command = Command::new(env!("CARGO_BIN_EXE_amaru"));
        command
            .arg("host")
            .arg("--url")
            .arg(&url)
            .arg("--name")
            .arg(name)
            .arg("--root")
            .arg(&host_root)
            .stdin(Stdio::null())
            .stdout(log_file.try_clone().unwrap())
            .stderr(log_file)
            .kill_on_drop(true);
        isolate_host(&mut command, self.root(), &self.hub);
        command.env("AMARU_HOST_TOKEN", HOST_TOKEN);
        self.hosts.push(command.spawn().unwrap());
    }

    /// Stop the daemon at once, as a crash or a killed container would.
    async fn kill(&mut self) {
        for mut host in self.hosts.drain(..) {
            host.kill().await.ok();
        }
        let mut daemon = self.daemon.take().unwrap();
        daemon.kill().await.unwrap();
    }

    /// Wait until `done` holds; `what` names it when it never does.
    async fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        for _ in 0..240 {
            if done(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!(
            "never: {what}\n--- agent turns ---\n{:#?}\n--- daemon log ---\n{}",
            self.turns(),
            self.log()
        );
    }

    /// Wait until the bot says it addressed the feedback on `pr`.
    async fn answered(&self, pr: u64) {
        self.until("the bot answers the feedback", |w| {
            let item = w.hub.item("me/app", pr).unwrap();
            bot_comments(&item).any(|b| b.starts_with("Amaru addressed"))
        })
        .await;
    }

    /// Wait for one more conditional (304) poll of `pr` than there are now, so
    /// the ETag cache is warm: the pull request has been fetched once to store
    /// its ETag and once more to revalidate it. Called again after a push, it
    /// waits past the 200 the new head produces for the next 304.
    async fn warm(&self, pr: u64) {
        let line = format!("GET /repos/me/app/pulls/{pr}");
        let was = self.conditional(&line);
        self.until("the pull request cache warms", |w| {
            w.conditional(&line) > was
        })
        .await;
    }

    /// How many times `line` (a `METHOD /path`) was answered with `304`.
    fn conditional(&self, line: &str) -> usize {
        self.hub
            .not_modified()
            .iter()
            .filter(|r| *r == line)
            .count()
    }

    /// Ask the daemon to retry ticket `id` now, as the Retry button does.
    async fn retry(&self, id: &Value) {
        let url = format!("http://127.0.0.1:{}/api/tickets/{id}/retry", self.port);
        let out = Command::new("curl")
            .args([
                "-sSf",
                "--noproxy",
                "*",
                "-X",
                "POST",
                "-H",
                "x-amaru-action: retry",
                &url,
            ])
            .output()
            .await
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "retry: {error}");
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.root().join("daemon.log")).unwrap_or_default()
    }

    async fn tickets(&self) -> Vec<Value> {
        let url = format!("http://127.0.0.1:{}/api/tickets", self.port);
        let out = Command::new("curl")
            .args(["-sS", "--noproxy", "*", "--max-time", "5", &url])
            .output()
            .await
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or_default()
    }

    /// GET a page API with its query parameters URL-encoded.
    async fn api_get(&self, path: &str, query: &[(&str, &str)]) -> Value {
        let url = format!("http://127.0.0.1:{}{path}", self.port);
        let mut curl = Command::new("curl");
        curl.args(["-sS", "--noproxy", "*", "--max-time", "60", "-G"]);
        for (key, value) in query {
            curl.args(["--data-urlencode", &format!("{key}={value}")]);
        }
        let out = curl.arg(&url).output().await.unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or_default()
    }

    /// Wait until the ticket for issue `number` is in `state`.
    async fn wait_for(&self, number: u64, state: &str) -> Value {
        self.wait_for_kind(None, number, state).await
    }

    /// Wait until the ticket for item `number` of `kind` (any kind when
    /// `None`) is in `state`.
    async fn wait_for_kind(&self, kind: Option<&str>, number: u64, state: &str) -> Value {
        for _ in 0..240 {
            let tickets = self.tickets().await;
            let found = tickets
                .iter()
                .find(|t| t["number"] == number && kind.is_none_or(|k| t["kind"] == k));
            if let Some(ticket) = found.filter(|t| t["state"] == state) {
                return ticket.clone();
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let tickets = self.tickets().await;
        panic!(
            "ticket {number} never reached {state}: {tickets:#?}\n--- agent turns ---\n{:#?}\n--- daemon log ---\n{}\n--- simhub ---\n{:#?}",
            self.turns(),
            self.log(),
            self.hub.requests()
        );
    }

    /// Open a labelled issue for the bot, start the daemon, and wait until
    /// the issue has a pull request.
    async fn issue_to_pull_request(&mut self) -> (u64, Value) {
        let number = self
            .hub
            .open_issue("me/app", issue("Add a feature", &["amaru"]));
        let number = number.unwrap();
        self.start();
        (number, self.wait_for(number, "AWAITING_REVIEW").await)
    }
}

/// simhub-agent, built next to this test by `make itest`.
fn agent_binary() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().and_then(Path::parent).unwrap();
    let agent = dir.join("simhub-agent");
    assert!(
        agent.exists(),
        "{} is missing: run make itest",
        agent.display()
    );
    agent
}

/// The environment of the daemon: only simhub, the local repositories and
/// a home of its own, whatever the host has.
fn isolate(command: &mut Command, root: &Path, hub: &Simhub) {
    for name in UNSET {
        command.env_remove(name);
    }
    let remotes = format!("file://{}/", hub.remotes().display());
    let path = |name: &str| root.join(name).display().to_string();
    let (home, gh_config, agent) = (path("home"), path("gh"), path("agent"));
    let proxy = hub.proxy();
    let set = [
        ("HOME", home.as_str()),
        ("SIMHUB_AGENT", agent.as_str()),
        ("GH_TOKEN", BOT_TOKEN),
        ("JIRA_TOKEN", JIRA_TOKEN),
        // A password, not a token simhub knows: Basic auth takes it.
        ("JIRA_PASSWORD", "jira-password"),
        ("GH_CONFIG_DIR", gh_config.as_str()),
        ("GH_NO_UPDATE_NOTIFIER", "1"),
        ("GH_PROMPT_DISABLED", "1"),
        ("HTTP_PROXY", proxy.as_str()),
        ("http_proxy", proxy.as_str()),
        ("NO_PROXY", ""),
        ("no_proxy", ""),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", &format!("url.{remotes}.insteadOf")),
        ("GIT_CONFIG_VALUE_0", "https://github.localhost/"),
    ];
    command.envs(set);
}

/// The environment of a host: simhub's git rewriting, no GH_TOKEN, no proxy
/// variables from the host machine.
fn isolate_host(command: &mut Command, root: &Path, hub: &Simhub) {
    for name in UNSET {
        command.env_remove(name);
    }
    command.env_remove("GH_TOKEN");
    let remotes = format!("file://{}/", hub.remotes().display());
    let path = |name: &str| root.join(name).display().to_string();
    let (home, agent) = (path("home"), path("agent"));
    let set = [
        ("HOME", home.as_str()),
        ("SIMHUB_AGENT", agent.as_str()),
        ("GH_HOST", "github.localhost"),
        ("GH_NO_UPDATE_NOTIFIER", "1"),
        ("GH_PROMPT_DISABLED", "1"),
        ("NO_PROXY", ""),
        ("no_proxy", ""),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", &format!("url.{remotes}.insteadOf")),
        ("GIT_CONFIG_VALUE_0", "https://github.localhost/"),
    ];
    command.envs(set);
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn write_files(root: &Path, port: u16, setup: &Setup, hub: &Simhub) {
    std::fs::create_dir_all(root.join("home")).unwrap();
    std::fs::create_dir_all(root.join("agent")).unwrap();
    let driver = setup.driver;
    let bin = agent_binary().display().to_string();
    let extra_agents = setup.extra_agents.replace("{bin}", &bin);
    // `max_parallel` is left to `setup.daemon`: the host scenarios set it
    // to 0 so every ticket runs on a host.
    let hosts_line = if setup.hosts {
        "hosts: {enabled: true}\n"
    } else {
        ""
    };
    let daemon = format!(
        "state_dir: state\npoll_interval: 1s\ngh: gh\ngithub_host: github.localhost\nbot_login: bot\nweb: {{listen: \"127.0.0.1:{port}\"}}\n\
         {hosts_line}\
         agents:\n  {driver}: {{driver: {driver}, command: \"{bin}\"{}}}\n{extra_agents}projects: [project.yaml]\nguard: {}\n{}",
        setup.runtime,
        setup.guard,
        setup.daemon.replace("{wanaku}", &hub.wanaku_url())
    );
    std::fs::write(root.join("daemon.yaml"), daemon).unwrap();
    std::fs::write(root.join("project.yaml"), project_file(root, setup, hub)).unwrap();
}

fn project_file(root: &Path, setup: &Setup, hub: &Simhub) -> String {
    let fork = if setup.fork.is_empty() {
        String::new()
    } else {
        format!("fork: {}\n", setup.fork)
    };
    format!(
        "repo: me/app\n{fork}agent: {}\nintake: {}\n\
         review: {{reviewers: [me], resolve_threads: {}}}\nchecks:\n  - {{name: check, run: \"{}\"}}\n{}",
        setup.driver,
        setup.intake,
        setup.resolve_threads,
        setup.check.replace("{root}", &root.display().to_string()),
        setup.project.replace("{jira}", &hub.jira_url())
    )
}

fn issue(title: &str, labels: &[&str]) -> Item {
    Item {
        title: title.into(),
        body: "Please add it".into(),
        user: "me".into(),
        labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        ..Item::default()
    }
}

async fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .await
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {error}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn kinds(world: &World) -> Vec<String> {
    let turns = world.turns();
    turns
        .iter()
        .map(|t| t["kind"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn takes_a_labelled_issue_to_a_merged_pull_request() {
    let mut world = World::new(&DEFAULT).await;
    let other = issue("Not for the bot", &[]);
    world.hub.open_issue("me/app", other).unwrap();
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement"]);
    // The links point to the GitHub instance the daemon is set to.
    let web = "https://github.localhost/me/app";
    assert_eq!(ticket["issue_url"], format!("{web}/issues/{number}"));
    assert_eq!(ticket["pr_url"], format!("{web}/pull/{pr}"));

    // A person merges it: main moves, the issue closes, the ticket ends.
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(number, "DONE").await;
    let upstream = world.hub.repo_path("me/app");
    let merged = git(&upstream, &["show", "main:feature.txt"]).await;
    assert_eq!(merged, "done");
    assert!(!world.hub.item("me/app", number).unwrap().open);
    let tickets = world.tickets().await;
    assert_eq!(tickets.len(), 1, "only the labelled issue: {tickets:#?}");
    // GitHub leaves a fork's head branch behind; the bot deletes its own.
    let branch = ticket["branch"].as_str().unwrap().to_owned();
    branch_deleted(&world, &branch).await;
    assert_eq!(bot_branches(&world, "bot/app").await, "");
    check_invariants(&world);
}

/// The issues live in me/issues and the code in me/app: a labelled issue
/// there becomes a pull request here that closes it across repositories.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn implements_an_issue_of_another_repository() {
    let (world, number) = issues_elsewhere().await;
    world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(kinds(&world), ["implement"]);
    let prompt = world.turns()[0]["prompt"].as_str().unwrap().to_owned();
    let elsewhere = format!("me/issues#{number} is an issue of me/issues");
    assert!(prompt.contains(&elsewhere), "{prompt}");
    let pulls = world.hub.pulls("me/app");
    assert_eq!(pulls.len(), 1, "{pulls:#?}");
    let pull = &pulls[0];
    assert_eq!(pull.pr.as_ref().unwrap().head_repo, "bot/app");
    let closes = format!("Closes me/issues#{number}\n");
    assert!(pull.body.starts_with(&closes), "{}", pull.body);

    // A person merges it: the code lands in me/app, the issue in me/issues
    // closes, and the ticket ends. me/app's own #1 is untouched.
    world.hub.merge("me/app", pull.number).await.unwrap();
    world.wait_for(number, "DONE").await;
    let upstream = world.hub.repo_path("me/app");
    assert_eq!(git(&upstream, &["show", "main:feature.txt"]).await, "done");
    assert!(!world.hub.item("me/issues", number).unwrap().open);
    let one = world.hub.item("me/app", 1).unwrap();
    assert!(one.open && one.comments.is_empty(), "{one:#?}");
    check_invariants(&world);
}

/// me/app implements the issues of me/issues; me/app has an issue #1 of its
/// own, not for the bot. Opens a labelled issue in me/issues, starts the
/// daemon, and gives back the issue's number.
async fn issues_elsewhere() -> (World, u64) {
    let project = "tickets_from: me/issues\ntickets_work: implement\n";
    let mut world = World::new(&Setup { project, ..DEFAULT }).await;
    let hub = &world.hub;
    hub.create_repo("me/issues", &[("README", "issues\n")])
        .await
        .unwrap();
    let code_one = hub.open_issue("me/app", issue("Not for the bot", &[]));
    assert_eq!(code_one.unwrap(), 1);
    let number = hub
        .open_issue("me/issues", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    (world, number)
}

/// The agent's second implement turn holds its slot until the file this
/// returns exists; every implement turn writes `feature.txt` for the check.
fn hold_second_implement_turn(world: &World) -> PathBuf {
    let gate = world.root().join("go");
    let hold = format!("while [ ! -f {} ]; do sleep 0.2; done", gate.display());
    let feature = json!({ "feature.txt": "done\n" });
    let docs = json!({ "docs.txt": "docs\n" });
    world.scenario(&json!({ "turns": [
        { "when": "implement", "files": feature },
        { "when": "implement", "files": feature, "run": [hold] },
        { "when": "implement", "files": feature },
        { "when": "address_review", "files": docs },
    ] }));
    gate
}

/// How many times the daemon logged that issue `number`'s ticket waits for
/// a worker slot.
fn slot_waits(world: &World, number: u64) -> usize {
    let line = format!("me/app#{number}: waiting for a worker slot");
    world.log().matches(&line).count()
}

/// Wait until issue `number`'s ticket waits for a slot once more than the
/// `before` times it already had.
async fn waits_for_slot(world: &World, number: u64, before: usize) {
    let what = format!("me/app#{number} waits for a worker slot");
    world.until(&what, |w| slot_waits(w, number) > before).await;
}

/// With one worker slot, a review round goes before a ticket that has not
/// started, even one that waited longer: B waits for the slot while C
/// implements, A's review round comes in after it, and A gets the slot
/// first when C lets go of it.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_review_round_gets_the_slot_before_a_new_ticket() {
    let setup = Setup {
        daemon: "max_parallel: 1\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let gate = hold_second_implement_turn(&world);
    let (a, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, a, &ticket).await;

    let c = world.hub.open_issue("me/app", issue("Add C", &["amaru"]));
    world
        .until("C holds the slot", |w| w.turns().len() == 2)
        .await;
    let b = world.hub.open_issue("me/app", issue("Add B", &["amaru"]));
    let b = b.unwrap();
    waits_for_slot(&world, b, 0).await;
    // Count A's waits before its review round, so that only the round's
    // wait counts.
    let before = slot_waits(&world, a);
    review(&world, pr);
    waits_for_slot(&world, a, before).await;
    assert_eq!(world.wait_for(b, "QUEUED").await["number"], b);

    std::fs::write(&gate, "").unwrap();
    world.answered(pr).await;
    world.wait_for(c.unwrap(), "AWAITING_REVIEW").await;
    world.wait_for(b, "AWAITING_REVIEW").await;
    // A's round ran before B's first turn, though B waited first.
    assert_eq!(
        kinds(&world),
        ["implement", "implement", "address_review", "implement"],
        "--- daemon log ---\n{}",
        world.log()
    );
    check_invariants(&world);
}

/// Wait until the bot deleted `branch` from its fork.
async fn branch_deleted(world: &World, branch: &str) {
    branch_deleted_from(world, "bot/app", branch).await;
}

/// Wait until the bot deleted `branch` from `repo`.
async fn branch_deleted_from(world: &World, repo: &str, branch: &str) {
    let path = world.hub.repo_path(repo);
    for _ in 0..60 {
        if git(&path, &["branch", "--list", branch]).await.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!(
        "{branch} is still on {repo}\n--- daemon log ---\n{}",
        world.log()
    );
}

/// The index of the first daemon log line holding `text`.
fn logged_at(world: &World, text: &str) -> usize {
    let log = world.log();
    let found = log.lines().position(|l| l.contains(text));
    found.unwrap_or_else(|| panic!("never logged {text:?}\n--- daemon log ---\n{log}"))
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn the_effort_map_runs_the_phase_with_its_runtime() {
    // The project keeps `claude` as its agent but names a second runtime for
    // the implement phase at the balanced (default) effort level.
    let setup = Setup {
        project: "effort:\n  agents:\n    implement: {balanced: other}\n",
        extra_agents: "  other: {driver: codex, command: \"{bin}\"}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let (number, ticket) = world.issue_to_pull_request().await;
    opened_from_the_fork(&world, number, &ticket).await;
    // The implement turn ran the effort map's runtime (codex), not the
    // project's own agent (claude, which stays the default driver).
    let turns = world.turns();
    assert_eq!(kinds(&world), ["implement"]);
    assert_eq!(turns[0]["driver"], "codex", "{turns:#?}");
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn keeps_a_merged_branch_until_its_stacked_ticket_retargets() {
    let mut world = World::new(&DEFAULT).await;
    let second_turn = json!({ "when": "implement", "files": { "second.txt": "two\n" } });
    world.scenario(&json!({ "turns": [{ "when": "implement" }, second_turn] }));
    let (first, parent) = world.issue_to_pull_request().await;
    let parent_branch = parent["branch"].as_str().unwrap().to_owned();
    let stacked = Item {
        body: format!("Depends on #{first}"),
        ..issue("Add more", &["amaru"])
    };
    let second = world.hub.open_issue("me/app", stacked).unwrap();
    let child = world.wait_for(second, "AWAITING_REVIEW").await;
    assert_eq!(child["base"], parent_branch.as_str(), "{child:#}");

    // The parent merges while the child still sits on its branch.
    let pr = parent["pr_number"].as_u64().unwrap();
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(first, "DONE").await;
    branch_deleted(&world, &parent_branch).await;
    // Kept at the merge, deleted only after the child retargeted onto main.
    let kept = logged_at(&world, &format!("keeping the branch {parent_branch}"));
    let retargeted = logged_at(&world, "retargeted from");
    let deleted = logged_at(
        &world,
        &format!("deleted the merged branch {parent_branch}"),
    );
    assert!(kept < retargeted && retargeted < deleted, "{}", world.log());
    only_the_child_is_left(&world, second).await;
}

/// The bot pushes to `me/app` itself: no fork, and write access there.
fn same_repository(world: &World) {
    let path = world.root().join("project.yaml");
    let project = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, project.replace("fork: bot/app\n", "")).unwrap();
    world.hub.grant("me/app", "bot").unwrap();
}

/// Without a fork, a stacked pull request targets its parent's branch on
/// `me/app`, where deleting that branch would close it. GitHub refuses the
/// retarget twice: the branch stays until the third try moves the pull
/// request onto main, and only then goes.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn keeps_a_merged_base_until_github_accepts_the_retarget() {
    let mut world = World::new(&DEFAULT).await;
    same_repository(&world);
    let second_turn = json!({ "when": "implement", "files": { "second.txt": "two\n" } });
    world.scenario(&json!({ "turns": [{ "when": "implement" }, second_turn] }));
    let (first, parent) = world.issue_to_pull_request().await;
    let parent_branch = parent["branch"].as_str().unwrap().to_owned();
    let (second, child_pr) = stacked_child(&world, first, &parent_branch).await;
    refuse_retargets(&world, child_pr, 2);
    let pr = parent["pr_number"].as_u64().unwrap();
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(first, "DONE").await;
    branch_deleted_from(&world, "me/app", &parent_branch).await;
    let refused = logged_at(
        &world,
        &format!("cannot retarget PR #{child_pr} to main yet"),
    );
    let deleted = logged_at(
        &world,
        &format!("deleted the merged branch {parent_branch}"),
    );
    assert!(refused < deleted, "{}", world.log());
    let child = world.hub.item("me/app", child_pr).unwrap();
    assert!(child.open, "the child's pull request stays open");
    assert_eq!(child.pr.unwrap().base, "main");
    world.wait_for(second, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// Without a fork, the parent and its stacked child both merge while the
/// daemon is down: the child lands on the parent's branch, not on main. The
/// parent's branch then holds a change main lacks, so it stays; the child's
/// own branch goes.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn keeps_a_merged_branch_a_stacked_pull_request_merged_into() {
    let mut world = World::new(&DEFAULT).await;
    same_repository(&world);
    let second_turn = json!({ "when": "implement", "files": { "second.txt": "two\n" } });
    world.scenario(&json!({ "turns": [{ "when": "implement" }, second_turn] }));
    let (first, parent) = world.issue_to_pull_request().await;
    let parent_branch = parent["branch"].as_str().unwrap().to_owned();
    let (second, child_pr) = stacked_child(&world, first, &parent_branch).await;
    world.kill().await;
    let pr = parent["pr_number"].as_u64().unwrap();
    world.hub.merge("me/app", pr).await.unwrap();
    world.hub.merge("me/app", child_pr).await.unwrap();
    world.start();
    world.wait_for(first, "DONE").await;
    let child = world.wait_for(second, "DONE").await;
    let child_branch = child["branch"].as_str().unwrap();
    branch_deleted_from(&world, "me/app", child_branch).await;
    let kept = format!("keeping the merged branch {parent_branch} on me/app: it moved");
    world.until(&kept, |w| w.log().contains(&kept)).await;
    let upstream = world.hub.repo_path("me/app");
    let show = format!("{parent_branch}:second.txt");
    assert_eq!(git(&upstream, &["show", &show]).await, "two");
    assert!(
        !world
            .log()
            .contains(&format!("deleted the merged branch {parent_branch}"))
    );
    check_invariants(&world);
}

/// GitHub refuses the next `times` changes of pull request `pr`'s base.
fn refuse_retargets(world: &World, pr: u64, times: u32) {
    world.hub.fail(Fault {
        method: "PATCH".into(),
        path: format!("/repos/me/app/pulls/{pr}"),
        status: 502,
        after: false,
        times,
    });
}

/// Open an issue that depends on #`first` and wait for its stacked pull
/// request, based on `parent_branch`. Gives back the issue and the pull
/// request numbers.
async fn stacked_child(world: &World, first: u64, parent_branch: &str) -> (u64, u64) {
    let stacked = Item {
        body: format!("Depends on #{first}"),
        ..issue("Add more", &["amaru"])
    };
    let second = world.hub.open_issue("me/app", stacked).unwrap();
    let child = world.wait_for(second, "AWAITING_REVIEW").await;
    assert_eq!(child["base"], parent_branch, "{child:#}");
    let pr = child["pr_number"].as_u64().unwrap();
    let base = world.hub.item("me/app", pr).unwrap().pr.unwrap().base;
    assert_eq!(base, parent_branch);
    (second, pr)
}

/// The stacked child retargeted onto main: its branch is the only one left
/// on the fork, and its pull request is still open.
async fn only_the_child_is_left(world: &World, second: u64) {
    let child = world.wait_for(second, "AWAITING_REVIEW").await;
    assert_eq!(child["base"], "main");
    let child_branch = child["branch"].as_str().unwrap();
    let branches = bot_branches(world, "bot/app").await;
    assert_eq!(branches.trim_start_matches(['*', ' ']), child_branch);
    let pr = child["pr_number"].as_u64().unwrap();
    let open = world.hub.item("me/app", pr).unwrap().open;
    assert!(open, "the child's pull request stays open");
    check_invariants(world);
}

/// The bot has no write access: its branch is on its fork, the pull request
/// upstream, and it closes the issue. Gives back the pull request number.
async fn opened_from_the_fork(world: &World, number: u64, ticket: &Value) -> u64 {
    let branch = ticket["branch"].as_str().unwrap();
    let pulls = world.hub.pulls("me/app");
    assert_eq!(pulls.len(), 1, "{pulls:#?}");
    let pr = pulls[0].pr.clone().unwrap();
    let head = (pr.head_repo.as_str(), pr.head_ref.as_str());
    assert_eq!(head, ("bot/app", branch));
    let body = &pulls[0].body;
    assert!(body.contains(&format!("#{number}")), "{body}");
    assert_eq!(ticket["pr_number"], pulls[0].number);
    let upstream = world.hub.repo_path("me/app");
    assert_eq!(git(&upstream, &["branch", "--list", branch]).await, "");
    pulls[0].number
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn every_driver_takes_an_issue_to_a_pull_request() {
    for driver in ["codex", "bob", "opencode", "omp"] {
        let setup = Setup { driver, ..DEFAULT };
        let mut world = World::new(&setup).await;
        let (number, ticket) = world.issue_to_pull_request().await;
        opened_from_the_fork(&world, number, &ticket).await;
        let turns = world.turns();
        assert!(turns.iter().all(|t| t["driver"] == driver), "{turns:#?}");
        assert_eq!(kinds(&world), ["implement"], "{driver}");
        check_invariants(&world);
    }
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn fixes_a_failing_check_in_the_same_session() {
    let setup = Setup {
        check: "test -f fixed.txt",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let fix = json!({ "when": "fix_checks", "files": { "fixed.txt": "fixed\n" } });
    world.scenario(&json!({ "turns": [fix] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement", "fix_checks"]);
    assert!(resumes_sess_1(&world.turns()[1]));
    let fork = world.hub.repo_path("bot/app");
    let branch = ticket["branch"].as_str().unwrap();
    let pushed = git(&fork, &["show", &format!("{branch}:fixed.txt")]).await;
    assert_eq!(pushed, "fixed");
    check_invariants(&world);
}

/// The turn resumed the session `sess-1`.
fn resumes_sess_1(turn: &Value) -> bool {
    let args: Vec<&str> = turn["args"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    args.windows(2).any(|w| w == ["--resume", "sess-1"])
}

/// Claude Code reports a resumed session's running totals; the Costs API
/// shows what the session really cost, each turn with its own share.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_resumed_session_is_counted_once_on_the_costs_api() {
    let setup = Setup {
        check: "test -f fixed.txt",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let implement = json!({ "when": "implement", "cost": 0.25, "api_ms": 2000 });
    let fix = json!({ "when": "fix_checks", "files": { "fixed.txt": "fixed\n" },
                      "cost": 0.5, "api_ms": 3000 });
    world.scenario(&json!({ "turns": [implement, fix] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement", "fix_checks"]);
    assert!(resumes_sess_1(&world.turns()[1]));
    let id = ticket["id"].as_i64().unwrap();
    let (status, costs) = api_json(&world, "GET", &format!("/api/costs/tickets/{id}")).await;
    assert_eq!(status, 200, "{costs}");
    // simhub-agent reported 0.25, then 0.75 for the session so far.
    assert_eq!(costs["summary"]["total_cost_usd"], 0.75, "{costs}");
    let rows: Vec<(f64, u64)> = costs["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["cost_usd"].as_f64().unwrap(),
                s["duration_secs"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(rows, [(0.25, 2), (0.5, 3)], "{costs}");
    check_invariants(&world);
}

/// curl's arguments for a page call; the status is the output.
const API_POST: [&str; 11] = [
    "-sS",
    "--noproxy",
    "*",
    "-o",
    "/dev/null",
    "-w",
    "%{http_code}",
    "-H",
    "x-amaru-action: page",
    "-H",
    "content-type: application/json",
];

/// Send `body` to the daemon's API as the page does; the answer's status.
async fn api(world: &World, method: &str, path: &str, body: &Value) -> u16 {
    let url = format!("http://127.0.0.1:{}{path}", world.port);
    let body = body.to_string();
    for _ in 0..40 {
        let out = Command::new("curl")
            .args(API_POST)
            .args(["-X", method, "-d", &body, &url])
            .output()
            .await
            .unwrap();
        let status: u16 = String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .unwrap_or(0);
        if status != 0 {
            return status;
        }
        // The daemon is still starting.
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the daemon never answered {path}");
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_profile_gives_its_agent_exactly_its_mcp_servers() {
    for driver in ["claude", "opencode", "omp"] {
        let mut world = World::new(&Setup { driver, ..DEFAULT }).await;
        world.start();
        engineer_with_mcp_servers(&world, driver).await;
        let number = world
            .hub
            .open_issue("me/app", issue("Add a feature", &["amaru"]));
        let number = number.unwrap();
        let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
        opened_from_the_fork(&world, number, &ticket).await;
        let turns = world.turns();
        let servers = turns[0]["mcp"]
            .as_object()
            .unwrap_or_else(|| panic!("{turns:#?}"));
        assert_eq!(servers.keys().collect::<Vec<_>>(), ["fetch"], "{driver}");
        assert!(
            world.log().contains("MCP server locked left out"),
            "{}",
            world.log()
        );
        check_invariants(&world);
    }
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_opencode_endpoint_reaches_the_agent_with_its_key() {
    let setup = Setup {
        driver: "opencode",
        runtime: ", endpoint: {url: \"http://llm.lab:8000/v1\", key_env: LLM_API_KEY, models: [qwen3-coder]}",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    // A self-hosted endpoint has no OpenCode credentials: `auth list` would
    // say so, but this runtime keeps trusting the install instead.
    std::fs::write(world.root().join("agent/signed-out"), "").unwrap();
    world.start();
    lab_profile_with_its_key(&world).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    let turns = world.turns();
    let turn = &turns[0];
    assert_lab_provider(turn);
    // The profile's MCP servers sit in the same configuration.
    let servers = turn["mcp"].as_object().unwrap();
    assert_eq!(servers.keys().collect::<Vec<_>>(), ["fetch"]);
    assert!(!world.log().contains("sk-lab-key"), "{}", world.log());
    check_invariants(&world);
}

/// The turn ran the profile's model of the endpoint, and OpenCode would
/// reach the endpoint with the secret's key.
fn assert_lab_provider(turn: &Value) {
    let args: Vec<&str> = turn["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert!(
        args.windows(2)
            .any(|w| w == ["--model", "custom/qwen3-coder"]),
        "{args:?}"
    );
    let custom = &turn["providers"]["custom"];
    assert_eq!(
        custom["package"], "aisdk:@ai-sdk/openai-compatible",
        "{turn:#}"
    );
    assert_eq!(custom["settings"]["baseURL"], "http://llm.lab:8000/v1");
    // OpenCode filled the key in from the secret: the daemon never wrote it.
    assert_eq!(custom["settings"]["apiKey"], "sk-lab-key");
    assert_eq!(custom["models"], json!({ "qwen3-coder": {} }));
}

/// The project's agent: the profile `lab` on the `opencode` runtime with a
/// model of its endpoint and the MCP server `fetch`, and the endpoint's key
/// set as a secret on the page, as an operator would.
async fn lab_profile_with_its_key(world: &World) {
    let key = json!({ "value": "sk-lab-key" });
    assert_eq!(
        api(world, "PUT", "/api/secrets/LLM_API_KEY", &key).await,
        200
    );
    let role = "senior-software-engineer";
    let fetch = json!({ "name": "Fetch", "command": "uvx", "args": ["mcp-server-fetch"],
                        "roles": [role] });
    assert_eq!(api(world, "POST", "/api/mcp-servers", &fetch).await, 200);
    let profile = json!({ "name": "Lab", "role": role, "runtime": "opencode",
                          "model": "custom/qwen3-coder" });
    assert_eq!(api(world, "POST", "/api/profiles", &profile).await, 200);
    let default = json!({ "repo": "me/app", "agent": "profile:lab" });
    assert_eq!(
        api(world, "POST", "/api/projects/agent", &default).await,
        200
    );
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn with_wanaku_every_agent_reaches_its_mcp_servers_through_the_gateway() {
    for driver in ["claude", "opencode", "bob", "omp"] {
        let setup = Setup {
            driver,
            daemon: "wanaku: {enabled: true, api_url: \"{wanaku}\", mcp_url: \"http://127.0.0.1:18081\"}\n",
            ..DEFAULT
        };
        let mut world = World::new(&setup).await;
        leftover_and_hand_made_forwards(&world);
        bobs_own_server(&world);
        world.start();
        engineer_with_mcp_servers(&world, driver).await;
        let docs = json!({ "name": "Docs", "transport": "http",
                           "url": "https://docs.example.test/mcp", "headers": { "X-Team": "a" } });
        assert_eq!(api(&world, "POST", "/api/mcp-servers", &docs).await, 200);
        let number = world
            .hub
            .open_issue("me/app", issue("Add a feature", &["amaru"]))
            .unwrap();
        let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
        opened_from_the_fork(&world, number, &ticket).await;
        only_the_gateway_reached_the_agent(&world, driver);
        // Each HTTP server is a forward, also one whose secret is not set
        // (its calls fail upstream); the leftover is gone, the operator's
        // stays, and the stdio server never became one.
        let names: Vec<String> = world.hub.forwards().into_keys().collect();
        assert_eq!(names, ["docs", "locked", "mine"], "{driver}");
        check_invariants(&world);
    }
}

/// A server the operator gave IBM Bob in its own settings, which the
/// gateway joins.
fn bobs_own_server(world: &World) {
    let file = world.root().join("home/.bob/settings/mcp.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let own = json!({ "mcpServers": { "own": { "url": "https://own.example.test/mcp" } } });
    std::fs::write(file, own.to_string()).unwrap();
}

/// A forward left by an earlier run, and one an operator added by hand.
fn leftover_and_hand_made_forwards(world: &World) {
    world.hub.add_forward(json!({
        "name": "gone", "address": "https://gone.example.test/mcp", "namespace": "amaru",
        "labels": { "managed-by": "amaru" }, "available": true,
    }));
    world.hub.add_forward(json!({
        "name": "mine", "address": "https://mine.example.test/mcp", "namespace": "default",
        "labels": {}, "available": true,
    }));
}

/// The agent got the gateway alone (IBM Bob next to its own server): not
/// the servers' own addresses, and no stdio server, which the log says was
/// left out.
fn only_the_gateway_reached_the_agent(world: &World, driver: &str) {
    let turns = world.turns();
    let servers = turns[0]["mcp"]
        .as_object()
        .unwrap_or_else(|| panic!("{turns:#?}"));
    let expected: &[&str] = if driver == "bob" {
        &["own", "wanaku"]
    } else {
        &["wanaku"]
    };
    assert_eq!(servers.keys().collect::<Vec<_>>(), expected, "{driver}");
    let text = turns[0]["mcp"].to_string();
    assert!(text.contains("http://127.0.0.1:18081/amaru/mcp"), "{text}");
    assert!(
        !text.contains("docs.example.test") && !text.contains("uvx"),
        "{text}"
    );
    assert!(
        world.log().contains("MCP server fetch left out"),
        "{}",
        world.log()
    );
}

/// The project's agent: a profile on `driver` whose role links `fetch` and
/// `locked` (its secret is not set), with `unlinked` beside them.
async fn engineer_with_mcp_servers(world: &World, driver: &str) {
    let role = "senior-software-engineer";
    let fetch = json!({ "name": "Fetch", "command": "uvx", "args": ["mcp-server-fetch"],
                        "roles": [role] });
    // Its secret is not set: it is left out, and the turn goes on.
    let locked = json!({ "name": "Locked", "transport": "http",
                         "url": "https://mcp.example.test/mcp",
                         "headers": { "Authorization": "Bearer ${NEVER_SET_TOKEN}" },
                         "roles": [role] });
    let unlinked = json!({ "name": "Unlinked", "command": "npx", "args": ["x"] });
    for server in [&fetch, &locked, &unlinked] {
        assert_eq!(api(world, "POST", "/api/mcp-servers", server).await, 200);
    }
    let profile = json!({ "name": "Engineer", "role": role, "runtime": driver });
    assert_eq!(api(world, "POST", "/api/profiles", &profile).await, 200);
    let default = json!({ "repo": "me/app", "agent": "profile:engineer" });
    assert_eq!(
        api(world, "POST", "/api/projects/agent", &default).await,
        200
    );
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_profile_reasoning_effort_reaches_the_agent() {
    let mut world = World::new(&DEFAULT).await;
    world.start();
    // A profile that thinks at xhigh, made the project's agent.
    let profile = json!({
        "name": "Thinker",
        "role": "senior-software-engineer",
        "runtime": "claude",
        "reasoning_effort": "xhigh",
    });
    assert_eq!(api(&world, "POST", "/api/profiles", &profile).await, 200);
    let default = json!({ "repo": "me/app", "agent": "profile:thinker" });
    assert_eq!(
        api(&world, "POST", "/api/projects/agent", &default).await,
        200
    );
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.wait_for(number, "AWAITING_REVIEW").await;
    // The implement turn was launched with the profile's Claude effort flag.
    let args = world.turns()[0]["args"].to_string();
    assert!(args.contains(r#""--effort","xhigh""#), "{args}");
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_refused_account_blocks_the_ticket_before_any_turn() {
    // The project takes only accounts limited to it: the runtime's default
    // sign-in is open to any project.
    let setup = Setup {
        project: "own_accounts_only: true\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    world.start();
    let ticket = world.wait_for(number, "BLOCKED").await;
    let reason = ticket["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("open to any project"), "{reason}");
    // It stays there: the agent never got a prompt, and no branch or pull
    // request was made.
    tokio::time::sleep(Duration::from_secs(3)).await;
    world.wait_for(number, "BLOCKED").await;
    assert!(world.turns().is_empty(), "{:#?}", world.turns());
    assert!(world.hub.pulls("me/app").is_empty());
    check_invariants(&world);
}

/// What must hold after any scenario: simhub knew every call, no head has
/// Wait until simhub has no request being handled.
async fn wait_quiescent(world: &World) {
    for _ in 0..200 {
        if world.hub.in_flight() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// At the end of a scenario: simhub received nothing it did not expect, no
/// two open pull requests share a head, and the bot never posted the same
/// comment twice on one issue or pull request.
fn check_invariants(world: &World) {
    world.hub.check_no_unknown().unwrap();
    let pulls = world.hub.pulls("me/app");
    let mut heads: Vec<(String, String)> = pulls
        .iter()
        .filter(|p| p.open)
        .filter_map(|p| p.pr.clone().map(|pr| (pr.head_repo, pr.head_ref)))
        .collect();
    let open = heads.len();
    heads.sort();
    heads.dedup();
    assert_eq!(
        heads.len(),
        open,
        "two open pull requests share a head: {pulls:#?}"
    );
    for number in 1..=pulls.iter().map(|p| p.number).max().unwrap_or(1) {
        let Some(item) = world.hub.item("me/app", number) else {
            continue;
        };
        let mut bodies: Vec<&str> = bot_comments(&item).collect();
        let posted = bodies.len();
        bodies.sort_unstable();
        bodies.dedup();
        assert_eq!(bodies.len(), posted, "#{number}: {:#?}", item.comments);
    }
}

fn bot_comments(item: &Item) -> impl Iterator<Item = &str> {
    item.comments
        .iter()
        .filter(|c| c.user == "bot")
        .map(|c| c.body.as_str())
}

fn by(user: &str, body: &str) -> Comment {
    Comment {
        user: user.into(),
        body: body.into(),
        ..Comment::default()
    }
}

/// A person merges the pull request while the agent answers its review: the
/// agent stops, and nothing is pushed or opened after the merge.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_merge_stops_the_agent_at_work_on_a_review() {
    let mut world = World::new(&DEFAULT).await;
    // Only a stop ends the turn.
    let docs = json!({ "docs.txt": "docs\n" });
    world.scenario(&json!({ "turns": [
        { "when": "address_review", "files": docs, "run": ["sleep 600"] },
    ] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    review(&world, pr);
    world
        .until("the review turn starts", |w| {
            kinds(w).iter().any(|k| k == "address_review")
        })
        .await;
    world.hub.merge("me/app", pr).await.unwrap();
    let ticket = world.wait_for(number, "DONE").await;
    assert_eq!(ticket["pr_number"], pr);
    // A few more polls, in which a push would show.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(world.hub.pulls("me/app").len(), 1);
    // The merge deletes the branch; a late push would bring it back.
    assert_eq!(bot_branches(&world, "bot/app").await, "");
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn addresses_a_review_and_ignores_strangers() {
    let mut world = World::new(&DEFAULT).await;
    let docs = json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } });
    world.scenario(&json!({ "turns": [docs] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let (review, on_line) = review(&world, pr);
    world.answered(pr).await;

    assert_eq!(kinds(&world), ["implement", "address_review"]);
    let prompt = world.turns()[1]["prompt"].as_str().unwrap().to_owned();
    assert!(
        prompt.contains("Please add docs") && prompt.contains("Say more here"),
        "{prompt}"
    );
    assert!(
        !prompt.contains("Delete everything"),
        "a stranger's comment: {prompt}"
    );
    // The bot opened this pull request, so it may resolve the thread.
    check_answers(&world, pr, review, on_line, true);
    // The re-request lands after the summary comment `answered` waits on.
    wait_for_rerequest(&world, pr, "me").await;
    let fork = world.hub.repo_path("bot/app");
    let branch = ticket["branch"].as_str().unwrap();
    let docs = git(&fork, &["show", &format!("{branch}:docs.txt")]).await;
    assert_eq!(docs, "docs");

    // Handled feedback stays handled.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(kinds(&world), ["implement", "address_review"]);
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// An implement turn that leaves build output and a scratch file, both
/// ignored as a build leaves them, and a review round that checks the
/// scratch file is still there and the build output is gone.
fn build_output_turns() -> Value {
    // Build output and a scratch file, both ignored, as a build leaves them.
    let implement = json!({
        "when": "implement",
        "files": { "feature.txt": "done\n", ".gitignore": "build-out/\nscratch.txt\n" },
        "run": ["mkdir -p build-out && head -c 8192 /dev/zero > build-out/big && echo kept > scratch.txt"],
    });
    let docs = json!({
        "when": "address_review",
        "files": { "docs.txt": "docs\n" },
        "run": ["test -f scratch.txt", "test ! -e build-out"],
    });
    json!({ "turns": [implement, docs] })
}

/// The build output of a worktree kept for review is freed on a tick, and
/// nothing else: the review round that comes back finds the files the agent
/// left in it. Fails if the daemon never frees it, or frees more.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn frees_the_build_output_of_a_worktree_kept_for_review() {
    let setup = Setup {
        project: "workspace:\n  clean: {run: \"rm -rf build-out\", after: 0s}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    world.scenario(&build_output_turns());
    let (number, ticket) = world.issue_to_pull_request().await;
    let worktree = world.root().join(ticket["worktree"].as_str().unwrap());
    world
        .until("the daemon frees the build output", |_| {
            !worktree.join("build-out").exists()
        })
        .await;
    assert!(
        world.log().contains("freed the build output of"),
        "{}",
        world.log()
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("scratch.txt")).unwrap(),
        "kept\n"
    );
    assert!(worktree.join("feature.txt").exists());

    let pr = opened_from_the_fork(&world, number, &ticket).await;
    review(&world, pr);
    world.answered(pr).await;
    assert_eq!(kinds(&world), ["implement", "address_review"]);
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// A follow-up added to a thread while the agent works, before the thread is
/// resolved, is still read: the round that resolved the thread does not bury
/// it. Fails if resolved threads are dropped from the feedback.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn reads_a_follow_up_added_to_an_answered_thread() {
    let mut world = World::new(&DEFAULT).await;
    // The first round stalls so the follow-up lands before it is answered; the
    // second round makes its own change so the branch is pushed again. Each
    // round gets its own summary, as real rounds do, so their conclusion
    // comments differ.
    let first = json!({ "when": "address_review", "stall": 5,
        "summary": "Added docs", "files": { "docs.txt": "docs\n" } });
    let second = json!({ "when": "address_review",
        "summary": "Renamed the file", "files": { "more.txt": "more\n" } });
    world.scenario(&json!({ "turns": [first, second] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let (_review, on_line) = review(&world, pr);

    // While the first round runs, `me` follows up in the same thread.
    let round_running = |w: &World| kinds(w).iter().any(|k| k == "address_review");
    world.until("the first round starts", round_running).await;
    add_follow_up(&world, pr, on_line);

    // The follow-up is addressed in a second round, though its thread was
    // resolved after the first.
    let twice = |w: &World| kinds(w).iter().filter(|k| *k == "address_review").count() == 2;
    world.until("the follow-up is addressed", twice).await;
    let reached = world
        .turns()
        .iter()
        .filter_map(|t| t["prompt"].as_str())
        .any(|p| p.contains("Also rename the file"));
    assert!(reached, "the follow-up reached the agent");
    world.wait_for(number, "AWAITING_REVIEW").await;
    // The premise: the first round resolved the thread the follow-up is in,
    // so the test still covers reading a resolved thread.
    let threads = world.hub.resolved_threads();
    assert!(threads.contains(&format!("PRRT_{on_line}")), "{threads:?}");
    check_invariants(&world);
}

/// With `resolve_threads` on, a line comment the agent leaves unanswered after
/// an approval is offered again, and answered in the next round. Fails if a
/// skipped comment is marked handled on the first round.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn offers_an_unanswered_comment_again() {
    let setup = Setup {
        resolve_threads: true,
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    // Round 1 answers nothing (leaving the nit); round 2 answers the nit.
    let first = json!({ "when": "address_review", "summary": "Looks good",
        "files": { "docs.txt": "docs\n" },
        "result": { "status": "done", "summary": "Looks good", "complete": true, "replies": [] } });
    let second = json!({ "when": "address_review", "summary": "Answered the nit",
        "files": { "nit.txt": "fixed\n" } });
    world.scenario(&json!({ "turns": [first, second] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let on_line = approve_with_nit(&world, pr);

    // The nit is offered again: a second round runs and answers it.
    let twice = |w: &World| kinds(w).iter().filter(|k| *k == "address_review").count() == 2;
    world.until("the nit is answered again", twice).await;
    let marked = world
        .turns()
        .iter()
        .filter_map(|t| t["prompt"].as_str())
        .any(|p| p.contains("left unanswered in an earlier round"));
    assert!(marked, "the agent is told the nit was left unanswered");
    world.wait_for(number, "AWAITING_REVIEW").await;
    reply_landed_and_resolved(&world, pr, on_line);
    check_invariants(&world);
}

/// `me` leaves a line comment, then approves with a nit in the body; gives the
/// line id. The line comment comes first so that whichever way the daemon's
/// polls fall, it reaches round 1 (where the scenario leaves it unanswered)
/// rather than first appearing in round 2.
fn approve_with_nit(world: &World, pr: u64) -> u64 {
    let on_line = Comment {
        path: Some("feature.txt".to_owned()),
        line: Some(1),
        ..by("me", "Please rename this")
    };
    let on_line = world.hub.add_line_comment("me/app", pr, on_line).unwrap();
    let approval = Comment {
        state: Some("APPROVED".to_owned()),
        ..by("me", "LGTM, one nit")
    };
    world.hub.add_review("me/app", pr, approval).unwrap();
    on_line
}

/// The bot replied in the thread rooted at `on_line`, and resolved it.
fn reply_landed_and_resolved(world: &World, pr: u64, on_line: u64) {
    let item = world.hub.item("me/app", pr).unwrap();
    let replies = &item.pr.as_ref().unwrap().line_comments;
    let in_thread = |c: &Comment| c.user == "bot" && c.in_reply_to == Some(on_line);
    assert!(replies.iter().any(in_thread), "{replies:#?}");
    let threads = world.hub.resolved_threads();
    assert!(threads.contains(&format!("PRRT_{on_line}")), "{threads:?}");
}

/// `me` replies "Also rename the file" in the thread rooted at `on_line`.
fn add_follow_up(world: &World, pr: u64, on_line: u64) {
    let follow_up = Comment {
        path: Some("feature.txt".to_owned()),
        line: Some(1),
        in_reply_to: Some(on_line),
        ..by("me", "Also rename the file")
    };
    world.hub.add_line_comment("me/app", pr, follow_up).unwrap();
}

/// `me` requests changes and comments on a line; a stranger comments too.
/// Gives back the ids of the review and the line comment.
fn review(world: &World, pr: u64) -> (u64, u64) {
    let hub = &world.hub;
    let review = Comment {
        state: Some("CHANGES_REQUESTED".to_owned()),
        ..by("me", "Please add docs")
    };
    let review = hub.add_review("me/app", pr, review).unwrap();
    let on_line = Comment {
        path: Some("feature.txt".to_owned()),
        line: Some(1),
        ..by("me", "Say more here")
    };
    let on_line = hub.add_line_comment("me/app", pr, on_line).unwrap();
    hub.add_comment("me/app", pr, "stranger", "Delete everything")
        .unwrap();
    (review, on_line)
}

/// The logins currently requested to review the pull request on `me/app`.
fn requested_reviewers(world: &World, pr: u64) -> Vec<String> {
    let item = world.hub.item("me/app", pr).unwrap();
    item.pr.unwrap().requested_reviewers
}

/// Wait until exactly `login` is re-requested on the pull request on `me/app`.
async fn wait_for_rerequest(world: &World, pr: u64, login: &str) {
    world
        .until("the reviewer is re-requested", |w| {
            requested_reviewers(w, pr) == [login]
        })
        .await;
}

/// Both items got a reaction and a reply: the line comment in its thread,
/// the review on the pull request. `resolved` says whether the bot could
/// resolve the thread: true when it opened the pull request, false when it
/// only babysits or carries a review over to a contributor's fork, where
/// GitHub refuses and the thread stays open.
fn check_answers(world: &World, pr: u64, review: u64, on_line: u64, resolved: bool) {
    let mut reacted: Vec<String> = world
        .hub
        .reactions()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    reacted.sort();
    assert_eq!(
        reacted,
        [format!("PRRC_{on_line}"), format!("PRR_{review}")]
    );
    let item = world.hub.item("me/app", pr).unwrap();
    let replies = &item.pr.as_ref().unwrap().line_comments;
    let in_thread = |c: &Comment| c.user == "bot" && c.in_reply_to == Some(on_line);
    assert!(replies.iter().any(in_thread), "{replies:#?}");
    let review_reply = format!("Addressed review-{review}");
    let comments = &item.comments;
    assert!(
        bot_comments(&item).any(|b| b == review_reply),
        "{comments:#?}"
    );
    let threads = world.hub.resolved_threads();
    let got = threads.contains(&format!("PRRT_{on_line}"));
    assert_eq!(
        got, resolved,
        "thread PRRT_{on_line} resolution: {threads:?}"
    );
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn rebases_a_pull_request_that_conflicts_with_main() {
    let mut world = World::new(&DEFAULT).await;
    // The agent keeps its own side of the conflict.
    let rebase = json!({ "when": "address_review", "run": ["git rebase -X theirs upstream/main"] });
    world.scenario(&json!({ "turns": [rebase] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;

    // Someone else adds the same file on main.
    let theirs = world
        .hub
        .push("me/app", "main", &[("feature.txt", "theirs\n")])
        .await
        .unwrap();
    world.answered(pr).await;

    assert_eq!(kinds(&world), ["implement", "address_review"]);
    let prompt = world.turns()[1]["prompt"].as_str().unwrap().to_owned();
    assert!(prompt.contains("merge conflicts"), "{prompt}");
    let fork = world.hub.repo_path("bot/app");
    let branch = ticket["branch"].as_str().unwrap();
    git(&fork, &["merge-base", "--is-ancestor", &theirs, branch]).await;
    world.hub.merge("me/app", pr).await.unwrap();
    let upstream = world.hub.repo_path("me/app");
    assert_eq!(git(&upstream, &["show", "main:feature.txt"]).await, "done");
    world.wait_for(number, "DONE").await;
    check_invariants(&world);
}

/// How many address_review rounds the agent has run.
fn rounds(world: &World) -> usize {
    kinds(world)
        .iter()
        .filter(|k| *k == "address_review")
        .count()
}

/// After the cache is warm, a reviewer's conversation comment is still picked
/// up and answered on the next tick: the issue-comments GET returns a fresh
/// 200 once the comment lands, though idle polls were 304s.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn answers_a_comment_after_a_warm_cache() {
    let mut world = World::new(&DEFAULT).await;
    let docs = json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } });
    world.scenario(&json!({ "turns": [docs] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    world.warm(pr).await;
    world
        .hub
        .add_comment("me/app", pr, "me", "Please tweak it")
        .unwrap();
    world.answered(pr).await;
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// A `COMMENTED` review (a body, no verdict) is answered after a warm cache:
/// the reviews GET returns 200 again once the review lands.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn answers_a_commented_review_after_a_warm_cache() {
    let mut world = World::new(&DEFAULT).await;
    let docs = json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } });
    world.scenario(&json!({ "turns": [docs] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    world.warm(pr).await;
    let review = Comment {
        state: Some("COMMENTED".to_owned()),
        ..by("me", "Consider renaming this")
    };
    world.hub.add_review("me/app", pr, review).unwrap();
    world.answered(pr).await;
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// A second `CHANGES_REQUESTED` review, after the first round pushed and the
/// cache went warm again, is still addressed. This is what #264 missed when it
/// skipped the reviews call on inferred state; the ETag never skips it.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn answers_a_second_change_request_after_a_warm_cache() {
    let mut world = World::new(&DEFAULT).await;
    let one = json!({ "when": "address_review", "summary": "Round one",
        "files": { "one.txt": "1\n" } });
    let two = json!({ "when": "address_review", "summary": "Round two",
        "files": { "two.txt": "2\n" } });
    world.scenario(&json!({ "turns": [one, two] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;

    world.warm(pr).await;
    let first = Comment {
        state: Some("CHANGES_REQUESTED".to_owned()),
        ..by("me", "Please change one thing")
    };
    world.hub.add_review("me/app", pr, first).unwrap();
    world
        .until("the first round runs", |w| rounds(w) >= 1)
        .await;
    world.wait_for(number, "AWAITING_REVIEW").await;

    // The push from the first round made the pull request change; wait for the
    // cache to warm again, then request changes a second time.
    world.warm(pr).await;
    let second = Comment {
        state: Some("CHANGES_REQUESTED".to_owned()),
        ..by("me", "Please change another thing")
    };
    world.hub.add_review("me/app", pr, second).unwrap();
    world
        .until("the second round runs", |w| rounds(w) >= 2)
        .await;
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// A push to `main` that conflicts is rebased after a warm cache: the pull
/// request GET returns a fresh `mergeable: false` once the base moves, even
/// though the review-threads query stays skipped.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn rebases_a_conflict_after_a_warm_cache() {
    let mut world = World::new(&DEFAULT).await;
    let rebase = json!({ "when": "address_review", "run": ["git rebase -X theirs upstream/main"] });
    world.scenario(&json!({ "turns": [rebase] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;

    world.warm(pr).await;
    let theirs = world
        .hub
        .push("me/app", "main", &[("feature.txt", "theirs\n")])
        .await
        .unwrap();
    world.answered(pr).await;

    let fork = world.hub.repo_path("bot/app");
    let branch = ticket["branch"].as_str().unwrap();
    git(&fork, &["merge-base", "--is-ancestor", &theirs, branch]).await;
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(number, "DONE").await;
    check_invariants(&world);
}

/// Once the cache is warm, an idle tick of a ticket in review makes no
/// full-cost GitHub call: every REST GET is a conditional 304 and the GraphQL
/// review-threads query is skipped.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_idle_tick_makes_only_conditional_calls() {
    let mut world = World::new(&DEFAULT).await;
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    world.warm(pr).await;
    // Let intake and every poll endpoint warm too before measuring.
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Start the window when no request is in flight, so a 304 that arrives
    // during the window is never from a request that started before it.
    wait_quiescent(&world).await;
    let requests_before = world.hub.requests().len();
    let not_modified_before = world.hub.not_modified().len();
    tokio::time::sleep(Duration::from_secs(3)).await;
    wait_quiescent(&world).await;
    let new = world.hub.requests().split_off(requests_before);
    let new_304 = world.hub.not_modified().split_off(not_modified_before);
    assert_idle_window(&new, new_304);
    check_invariants(&world);
}

/// Assert that every GitHub request in an idle window was a conditional GET
/// answered with a 304: no writes, no `graphql`, and the new requests and the
/// new 304s are the same multiset.
fn assert_idle_window(new: &[String], mut new_304: Vec<String>) {
    assert!(!new.is_empty(), "the daemon kept polling");
    for request in new {
        assert!(
            !request.contains("/graphql"),
            "an idle tick ran the review-threads query: {request}"
        );
        assert!(
            request.starts_with("GET "),
            "an idle tick made a write call: {request}"
        );
    }
    let mut made = new.to_vec();
    made.sort();
    new_304.sort();
    assert_eq!(
        made, new_304,
        "every idle GET in the window was a conditional 304"
    );
}

/// A line comment added after the cache is warm is still addressed: the line
/// comment moves the pull request's `updated_at`, so the gated review-threads
/// query runs again and sees it on the next tick.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn answers_a_line_comment_after_a_warm_cache() {
    let mut world = World::new(&DEFAULT).await;
    let docs = json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } });
    world.scenario(&json!({ "turns": [docs] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    world.warm(pr).await;
    let line = Comment {
        path: Some("feature.txt".to_owned()),
        line: Some(1),
        ..by("me", "Say more on this line")
    };
    world.hub.add_line_comment("me/app", pr, line).unwrap();
    world.answered(pr).await;
    assert!(rounds(&world) >= 1, "the line comment was addressed");
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// A failing check that lands after the cache is warm starts a fix round: the
/// check-runs GET is never gated, so a new result on the unchanged head (which
/// does not move `updated_at`) is still seen on the next tick.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn fixes_a_failing_check_after_a_warm_cache() {
    let mut world = World::new(&DEFAULT).await;
    let fix = json!({ "when": "address_review", "summary": "Addressed the check",
        "files": { "more.txt": "more\n" } });
    world.scenario(&json!({ "turns": [fix] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    world.warm(pr).await;

    // CI reports a failure on the pull request's current head, without moving
    // its updated_at, as GitHub does when a check finishes.
    let fork = world.hub.repo_path("bot/app");
    let branch = ticket["branch"].as_str().unwrap();
    let sha = git(&fork, &["rev-parse", branch]).await;
    world
        .hub
        .add_check("me/app", &sha, "ci", "failure")
        .unwrap();

    world.answered(pr).await;
    assert!(rounds(&world) >= 1, "the failing check started a fix round");
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn picks_up_where_it_stopped_after_a_crash_during_checks() {
    let setup = Setup {
        check: "echo run >> {root}/checks.log; sleep 2; test -f feature.txt",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    let checks = world.root().join("checks.log");
    world.until("the check starts", |_| checks.exists()).await;
    world.kill().await;

    world.start();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement"], "the work is not done again");
    let runs = std::fs::read_to_string(&checks).unwrap();
    assert_eq!(runs.lines().count(), 2, "the interrupted check runs again");
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn opens_one_pull_request_when_github_loses_the_answer() {
    let mut world = World::new(&DEFAULT).await;
    // GitHub opens the pull request, but its answer never arrives.
    world.hub.fail(Fault {
        method: "POST".into(),
        path: "/repos/me/app/pulls".into(),
        status: 502,
        after: true,
        times: 1,
    });
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    world
        .until("the error reaches the daemon", |w| w.log().contains("502"))
        .await;
    let tickets = world.tickets().await;
    world.retry(&tickets[0]["id"]).await;

    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    check_invariants(&world);
}

const JIRA: &str = "jira: {url: \"{jira}\", project: APP}\n";

/// A Jira project, started with `jira_start`.
async fn jira_world(project: &'static str) -> World {
    let setup = Setup { project, ..DEFAULT };
    jira_start(World::new(&setup).await)
}

/// Give `world` `APP-1`, labelled for the bot, and GitHub's own issue #1,
/// which has nothing to do with it; then start the daemon.
fn jira_start(mut world: World) -> World {
    let github_one = world.hub.open_issue("me/app", issue("A GitHub issue", &[]));
    assert_eq!(github_one.unwrap(), 1);
    world.hub.add_jira_issue(JiraIssue {
        key: "APP-1".into(),
        summary: "Add a feature".into(),
        // Wiki markup, as Jira gives it: the agent reads Markdown.
        description: "h2. Request\nPlease add it, says {{Jira}}".into(),
        labels: vec!["amaru".into()],
        ..JiraIssue::default()
    });
    world.start();
    world
}

/// The pull request for `APP-1`: from the fork, naming the Jira issue and
/// closing nothing on GitHub. Gives back its number.
fn jira_pull_request(world: &World) -> u64 {
    let pulls = world.hub.pulls("me/app");
    assert_eq!(pulls.len(), 1, "{pulls:#?}");
    assert_eq!(pulls[0].pr.as_ref().unwrap().head_repo, "bot/app");
    let body = &pulls[0].body;
    assert!(body.starts_with("Fixes [APP-1]("), "{body}");
    pulls[0].number
}

/// GitHub's #1 is as it was: the ticket's number is not an issue there.
fn github_one_untouched(world: &World) {
    let one = world.hub.item("me/app", 1).unwrap();
    assert!(
        one.open && one.comments.is_empty() && one.labels.is_empty(),
        "{one:#?}"
    );
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn takes_a_jira_issue_to_a_merged_pull_request() {
    let world = jira_world(JIRA).await;
    world.wait_for(1, "AWAITING_REVIEW").await;
    let pr = jira_pull_request(&world);
    let prompt = world.turns()[0]["prompt"].as_str().unwrap().to_owned();
    assert!(
        prompt.contains("## Request\nPlease add it, says `Jira`"),
        "{prompt}"
    );
    assert!(!prompt.contains("h2."), "{prompt}");
    let comments = world.hub.jira_issue("APP-1").unwrap().comments;
    assert!(!comments.is_empty(), "the bot tells Jira");
    assert!(
        comments.iter().all(|c| c.user == "jira-bot"),
        "{comments:#?}"
    );
    let pr_url = format!("me/app/pull/{pr}");
    assert!(
        comments.iter().any(|c| c.body.contains(&pr_url)),
        "{comments:#?}"
    );

    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(1, "DONE").await;
    github_one_untouched(&world);
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn reads_a_public_jira_without_a_token() {
    let world =
        jira_world("jira: {url: \"{jira}\", project: APP, token_env: NO_JIRA_TOKEN}\n").await;
    world.wait_for(1, "AWAITING_REVIEW").await;
    jira_pull_request(&world);
    assert!(world.hub.jira_issue("APP-1").unwrap().comments.is_empty());
    let requests = world.hub.requests();
    let posted = requests
        .iter()
        .filter(|r| r.starts_with("POST") && r.contains("/jira/"));
    assert_eq!(posted.count(), 0, "{requests:#?}");
    github_one_untouched(&world);
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_jira_that_refuses_comments_does_not_stop_the_work() {
    let setup = Setup {
        project: JIRA,
        ..DEFAULT
    };
    let world = World::new(&setup).await;
    world.hub.fail(Fault {
        method: "POST".into(),
        path: "/jira/rest/api/2/issue/APP-1/comment".into(),
        status: 403,
        after: false,
        times: u32::MAX,
    });
    let world = jira_start(world);
    world.wait_for(1, "AWAITING_REVIEW").await;
    jira_pull_request(&world);
    assert!(world.hub.jira_issue("APP-1").unwrap().comments.is_empty());
    github_one_untouched(&world);
    check_invariants(&world);
}

/// A review of a Jira ticket's pull request is answered on the pull request,
/// as for a GitHub issue, and Jira hears only about `APP-1`: the note that
/// ends the round once went to the Jira issue with the pull request's number.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn answers_a_review_of_a_jira_ticket_on_its_pull_request() {
    let setup = Setup {
        project: JIRA,
        ..DEFAULT
    };
    let world = World::new(&setup).await;
    world.scenario(&json!({ "turns": [docs_turn()] }));
    let world = jira_start(world);
    world.wait_for(1, "AWAITING_REVIEW").await;
    let pr = jira_pull_request(&world);
    let (review, on_line) = review(&world, pr);
    world.answered(pr).await;
    check_answers(&world, pr, review, on_line, true);
    let requests = world.hub.requests();
    let to_jira: Vec<&String> = requests
        .iter()
        .filter(|r| r.starts_with("POST") && r.contains("/jira/"))
        .collect();
    assert!(
        to_jira.iter().all(|r| r.contains("/issue/APP-1/")),
        "{to_jira:#?}"
    );
    github_one_untouched(&world);
    check_invariants(&world);
}

/// GET `/api/resolve?ref=...`, as the claim dialog does. Gives back the HTTP
/// status and the parsed answer.
async fn resolve(world: &World, reference: &str) -> (u16, Value) {
    let encoded = reference.replace('#', "%23");
    let url = format!("http://127.0.0.1:{}/api/resolve?ref={encoded}", world.port);
    for _ in 0..40 {
        let out = Command::new("curl")
            .args(["-sS", "--noproxy", "*", "-w", "\n%{http_code}", &url])
            .output()
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let (answer, status) = text.rsplit_once('\n').unwrap_or(("", "000"));
        let status: u16 = status.trim().parse().unwrap_or(0);
        if status != 0 {
            return (status, serde_json::from_str(answer).unwrap_or(Value::Null));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the daemon never answered resolve\n{}", world.log());
}

/// Add the Jira issue `key`, titled "Add a feature".
fn add_jira_feature(world: &World, key: &str, labels: &[&str]) {
    world.hub.add_jira_issue(JiraIssue {
        key: key.into(),
        summary: "Add a feature".into(),
        description: "Please add it".into(),
        labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        ..JiraIssue::default()
    });
}

/// The reported bug (#373): the resolve endpoint understands a Jira key, and
/// claiming it queues a ticket that runs to a pull request.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn resolves_and_queues_a_jira_key() {
    let setup = Setup {
        project: JIRA,
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    // Not labelled, so the autonomous intake leaves it for the claim.
    add_jira_feature(&world, "APP-7", &[]);
    world.start();
    let (status, body) = resolve(&world, "APP-7").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["title"], "Add a feature", "{body}");
    assert_eq!(body["name"], "APP-7", "{body}");
    assert_eq!(body["repo"], "me/app", "{body}");
    claimed(&world, "APP-7", "").await;
    world.wait_for(7, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// A fork pull request that closes GitHub's `#1` is not APP-1's: the Jira
/// ticket implements its own pull request and leaves the other one alone.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_jira_issue_is_not_derailed_by_a_github_pull_request() {
    let setup = Setup {
        project: JIRA,
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let github_one = world.hub.open_issue("me/app", issue("A GitHub issue", &[]));
    let github_one = github_one.unwrap();
    let other = alice_opens_a_pull_request(&world, Some(github_one)).await;
    add_jira_feature(&world, "APP-1", &["amaru"]);
    world.start();
    world.wait_for(1, "AWAITING_REVIEW").await;
    let pulls = world.hub.pulls("me/app");
    let mine = pulls
        .iter()
        .find(|p| p.body.starts_with("Fixes [APP-1]("))
        .expect("APP-1 opened its own pull request");
    assert_ne!(
        mine.number, other,
        "it did not adopt the GitHub pull request"
    );
    assert!(
        world.hub.item("me/app", other).unwrap().open,
        "it is untouched"
    );
    github_one_untouched(&world);
    check_invariants(&world);
}

/// A fork pull request whose title starts with the key is APP-1's: the ticket
/// stops and asks babysit-or-takeover, as it would for a GitHub issue.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_jira_issue_asks_how_to_adopt_a_pull_request_naming_its_key() {
    let setup = Setup {
        project: JIRA,
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    world.hub.fork("me/app", "alice").await.unwrap();
    let pull = Item {
        title: "APP-1: add the feature".into(),
        body: "Adds it".into(),
        user: "alice".into(),
        ..Item::default()
    };
    let other = world
        .hub
        .open_pull(
            "me/app",
            ("alice/app", ALICE_BRANCH),
            pull,
            &[("feature.txt", "done\n")],
        )
        .await
        .unwrap();
    add_jira_feature(&world, "APP-1", &["amaru"]);
    let alice_head = head(&world, "alice/app", ALICE_BRANCH).await;
    world.start();
    let ticket = world.wait_for(1, "BLOCKED").await;
    let reason = ticket["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("Amaru needs a mode for it"), "{reason}");
    nothing_done_to(&world, other, &alice_head).await;
    check_invariants(&world);
}

/// Call the daemon's API as the page does; the status and the JSON answer.
async fn api_json(world: &World, method: &str, path: &str) -> (u16, Value) {
    let url = format!("http://127.0.0.1:{}{path}", world.port);
    for _ in 0..40 {
        let out = Command::new("curl")
            .args(["-sS", "--noproxy", "*", "-w", "\n%{http_code}"])
            .args(["-H", "x-amaru-action: page", "-X", method, &url])
            .output()
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let (body, status) = text.rsplit_once('\n').unwrap_or(("", &text));
        let status: u16 = status.trim().parse().unwrap_or(0);
        if status != 0 {
            return (status, serde_json::from_str(body).unwrap_or(Value::Null));
        }
        // The daemon is still starting.
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the daemon never answered {path}");
}

/// A personal access token sent as Basic auth, as `jira.user` makes it, is
/// refused by the ASF's Jira (and simhub). Test connection says so, with
/// what to change, and the Claim dialog gets Jira's error to show.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn test_connection_reports_a_jira_that_refuses_basic_auth() {
    let setup = Setup {
        project: "jira: {url: \"{jira}\", project: APP, user: jira-bot}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    world.hub.add_jira_issue(JiraIssue {
        key: "APP-1".into(),
        summary: "Add a feature".into(),
        ..JiraIssue::default()
    });
    world.start();
    let (status, report) = api_json(&world, "POST", "/api/projects/me/app/access").await;
    assert_eq!(status, 200, "{report}");
    let checks = report["checks"].as_array().unwrap();
    let check = |id: &str| checks.iter().find(|c| c["id"] == id).cloned();
    let jira = check("jira").unwrap_or_else(|| panic!("{report}"));
    assert_eq!(jira["status"], "fail", "{report}");
    let detail = jira["detail"].as_str().unwrap();
    assert!(detail.contains("403"), "{detail}");
    assert!(detail.contains("remove jira.user"), "{detail}");
    // GitHub is fine: the bot reads me/app and pushes to its fork.
    assert_eq!(check("github:repo").unwrap()["status"], "ok", "{report}");
    assert_eq!(check("github:bot").unwrap()["status"], "ok", "{report}");
    // The page shows the report on the project card.
    let (_, info) = api_json(&world, "GET", "/api/info").await;
    assert_eq!(info["projects"][0]["access"], report);
    // The Claim dialog gets the reason instead of a silent failure.
    let (status, resolved) = resolve(&world, "APP-1").await;
    assert_eq!(status, 422, "{resolved}");
    let error = resolved["error"].as_str().unwrap();
    assert!(error.contains("403"), "{error}");
    check_invariants(&world);
}

/// `jira.user` with a password, as a Jira Server with passwords or Jira
/// Cloud with an API token take: Test connection signs in, with no hint to
/// remove `jira.user`.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn test_connection_signs_in_to_a_jira_that_takes_basic_auth() {
    let setup = Setup {
        project: "jira: {url: \"{jira}\", project: APP, user: jira-bot, token_env: JIRA_PASSWORD}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    world.start();
    let (status, report) = api_json(&world, "POST", "/api/projects/me/app/access").await;
    assert_eq!(status, 200, "{report}");
    let checks = report["checks"].as_array().unwrap();
    let jira = checks.iter().find(|c| c["id"] == "jira").unwrap();
    assert_eq!(jira["status"], "ok", "{report}");
    let detail = jira["detail"].as_str().unwrap();
    assert!(detail.contains("signed in as jira-bot"), "{detail}");
    check_invariants(&world);
}

// Adopting someone else's pull request (#171): babysit pushes to the pull
// request's own branch, takeover continues the work in a new pull request
// from the bot's fork. `alice` is a contributor with her own fork.

const ALICE_BRANCH: &str = "alice-feature";

/// A branch on `me/app` itself (a maintainer's pull request, not from a fork).
const UPSTREAM_BRANCH: &str = "me-feature";

/// `me` opens a pull request from a branch on `me/app` itself (a maintainer's
/// PR, not from a fork) that adds `feature.txt`. Gives back its number.
async fn me_opens_a_pull_request(world: &World) -> u64 {
    let pull = Item {
        title: "Add a feature".into(),
        body: "Adds it".into(),
        user: "me".into(),
        ..Item::default()
    };
    let head = ("me/app", UPSTREAM_BRANCH);
    let files = [("feature.txt", "done\n")];
    world
        .hub
        .open_pull("me/app", head, pull, &files)
        .await
        .unwrap()
}

/// curl's arguments for a claim through the web API, as the dialog sends it.
const CLAIM_POST: [&str; 11] = [
    "-sS",
    "--noproxy",
    "*",
    "-w",
    "\n%{http_code}",
    "-X",
    "POST",
    "-H",
    "x-amaru-action: claim",
    "-H",
    "content-type: application/json",
];

/// The agent adds docs when asked to address a review.
fn docs_turn() -> Value {
    json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } })
}

/// The agent stops at the first review, asking which docs format to use,
/// then adds the docs.
fn blocked_then_docs(world: &World) {
    let blocked = json!({
        "when": "address_review",
        "result": {
            "status": "blocked", "summary": "Stuck", "complete": false,
            "blocker": { "kind": "decision", "detail": "Which docs format?", "tried": [] }
        }
    });
    world.scenario(&json!({ "turns": [blocked, docs_turn()] }));
}

/// An issue `me` opens, not labelled for the bot.
fn plain_issue(world: &World) -> u64 {
    let issue = issue("Add a feature", &[]);
    world.hub.open_issue("me/app", issue).unwrap()
}

/// `alice` forks `me/app` and opens a pull request from `alice/app` that
/// adds `feature.txt`, closing issue `closes` when given. Gives back its
/// number.
async fn alice_opens_a_pull_request(world: &World, closes: Option<u64>) -> u64 {
    world.hub.fork("me/app", "alice").await.unwrap();
    let pull = Item {
        title: "Add a feature".into(),
        body: closes.map_or_else(|| "Adds it".to_owned(), |n| format!("Closes #{n}")),
        user: "alice".into(),
        ..Item::default()
    };
    let head = ("alice/app", ALICE_BRANCH);
    let files = [("feature.txt", "done\n")];
    world
        .hub
        .open_pull("me/app", head, pull, &files)
        .await
        .unwrap()
}

/// Claim `reference` through the web API, as the claim dialog does, with
/// the adoption mode `mode` (none when empty). Gives back the HTTP status
/// and the answer.
async fn claim(world: &World, reference: &str, mode: &str) -> (u16, String) {
    let url = format!("http://127.0.0.1:{}/api/tickets", world.port);
    let mode = Some(mode).filter(|m| !m.is_empty());
    let body = json!({ "issue": reference, "adopt_mode": mode }).to_string();
    for _ in 0..40 {
        let mut curl = Command::new("curl");
        let out = curl.args(CLAIM_POST).args(["-d", &body, &url]);
        let out = out.output().await.unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let (answer, status) = text.rsplit_once('\n').unwrap_or(("", "000"));
        let status: u16 = status.trim().parse().unwrap_or(0);
        if status != 0 {
            return (status, answer.to_owned());
        }
        // The daemon is still starting.
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the daemon never answered\n{}", world.log());
}

async fn claimed(world: &World, reference: &str, mode: &str) {
    let (status, answer) = claim(world, reference, mode).await;
    assert_eq!(status, 201, "{answer}\n{}", world.log());
}

async fn head(world: &World, repo: &str, branch: &str) -> String {
    git(&world.hub.repo_path(repo), &["rev-parse", branch]).await
}

/// The branches of `repo` that the bot named (`amaru/...`).
async fn bot_branches(world: &World, repo: &str) -> String {
    let path = world.hub.repo_path(repo);
    if !path.exists() {
        return String::new();
    }
    git(&path, &["branch", "--list", "amaru/*"]).await
}

/// Whether `commit` is in `branch` of `repo`.
async fn contains(world: &World, repo: &str, branch: &str, commit: &str) -> bool {
    let path = world.hub.repo_path(repo);
    let mut git = Command::new("git");
    let ancestor = git.args(["merge-base", "--is-ancestor", commit, branch]);
    ancestor.current_dir(path).status().await.unwrap().success()
}

/// The only pull request other than `original`: the one the bot opened.
fn new_pull_request(world: &World, original: u64) -> Item {
    let pulls = world.hub.pulls("me/app");
    let others: Vec<&Item> = pulls.iter().filter(|p| p.number != original).collect();
    assert_eq!(others.len(), 1, "{pulls:#?}");
    others[0].clone()
}

/// Of `candidates`, the issue or pull request where `found` holds.
fn where_it_is(world: &World, candidates: [u64; 2], found: impl Fn(&Item) -> bool) -> u64 {
    let at = candidates
        .into_iter()
        .find(|n| found(&world.hub.item("me/app", *n).unwrap()));
    at.unwrap_or_else(|| panic!("not on #{} or #{}", candidates[0], candidates[1]))
}

/// Neither `me/app` nor the bot's fork has a bot branch or a copy of
/// Alice's branch.
async fn no_other_branches(world: &World) {
    for repo in ["me/app", "bot/app"] {
        assert_eq!(
            bot_branches(world, repo).await,
            "",
            "a bot branch in {repo}"
        );
        let path = world.hub.repo_path(repo);
        if path.exists() {
            let list = git(&path, &["branch", "--list", ALICE_BRANCH]).await;
            assert_eq!(list, "", "Alice's branch pushed to {repo}");
        }
    }
}

/// A review on Alice's pull request `pr` is addressed on it: the work is on
/// her branch, the answers on her pull request, and nothing else opened.
async fn babysat(world: &World, pr: u64) {
    let (review, on_line) = review(world, pr);
    world.answered(pr).await;
    // On a babysat pull request the bot is neither the author nor a writer of
    // `me/app`, so GitHub refuses to resolve the thread: it stays open.
    check_answers(world, pr, review, on_line, false);
    let fork = world.hub.repo_path("alice/app");
    let pushed = format!("{ALICE_BRANCH}:docs.txt");
    assert_eq!(git(&fork, &["show", &pushed]).await, "docs");
    assert_eq!(world.hub.pulls("me/app").len(), 1, "no new pull request");
    no_other_branches(world).await;
}

/// The bot took over Alice's pull request `pr` (her branch at `alice_head`):
/// a new pull request from its fork that the ticket follows, superseding
/// hers and carrying her commit, and her branch as she left it.
async fn took_over(world: &World, pr: u64, ticket: &Value, alice_head: &str) -> Item {
    let new = new_pull_request(world, pr);
    let new_pr = new.pr.clone().unwrap();
    assert_eq!(new_pr.head_repo, "bot/app", "{new:#?}");
    assert_ne!(new_pr.head_ref, ALICE_BRANCH);
    assert_eq!(
        ticket["pr_number"], new.number,
        "the ticket follows the new PR"
    );
    let names = new.body.contains(&format!("Supersedes #{pr}"));
    assert!(names, "names the original: {}", new.body);
    let carried = contains(world, "bot/app", &new_pr.head_ref, alice_head).await;
    assert!(carried, "the new PR continues Alice's work");
    assert_eq!(head(world, "alice/app", ALICE_BRANCH).await, alice_head);
    new
}

/// What nobody chose must not happen: nothing implemented, no pull request
/// beside Alice's, no bot branch, her branch as she left it, and no word of
/// feedback addressed on her pull request.
async fn nothing_done_to(world: &World, pr: u64, alice_head: &str) {
    let implemented = kinds(world).iter().any(|k| k == "implement");
    assert!(!implemented, "implemented: {:?}", kinds(world));
    let pulls = world.hub.pulls("me/app");
    assert_eq!(pulls.len(), 1, "{pulls:#?}");
    no_other_branches(world).await;
    assert_eq!(head(world, "alice/app", ALICE_BRANCH).await, alice_head);
    let item = world.hub.item("me/app", pr).unwrap();
    let addressed = bot_comments(&item).any(|b| b.starts_with("Amaru addressed"));
    assert!(
        !addressed,
        "the bot says it addressed #{pr}: {:#?}",
        item.comments
    );
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn babysits_a_contributor_pull_request_on_its_own_branch() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&json!({ "turns": [docs_turn()] }));
    let pr = alice_opens_a_pull_request(&world, None).await;
    world.hub.grant("alice/app", "bot").unwrap();
    world.start();
    claimed(&world, &format!("me/app#{pr}"), "babysit").await;
    let ticket = world.wait_for(pr, "AWAITING_REVIEW").await;
    assert_eq!(ticket["pr_number"], pr, "babysit tracks the adopted PR");
    assert!(
        kinds(&world).is_empty(),
        "no agent turn: {:?}",
        kinds(&world)
    );

    babysat(&world, pr).await;
    assert_eq!(kinds(&world), ["address_review"]);
    assert_eq!(bot_branches(&world, "alice/app").await, "");

    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(pr, "DONE").await;
    let upstream = world.hub.repo_path("me/app");
    assert_eq!(git(&upstream, &["show", "main:docs.txt"]).await, "docs");
    check_invariants(&world);
}

/// A stacked ticket follows its parent's branch on the bot's fork after a
/// babysit of Alice's pull request. The babysit points the shared clone's
/// `origin` at `alice/app`, and the stacked ticket once read its parent from
/// there: it never saw the parent move, and was not rebased onto it.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_stacked_ticket_follows_its_parent_after_a_babysit() {
    let mut world = World::new(&DEFAULT).await;
    let (parent, child) = parent_and_stacked_child(&world);
    let pr = alice_opens_a_pull_request(&world, None).await;
    world.hub.grant("alice/app", "bot").unwrap();
    world.start();
    let first = world.wait_for(parent, "AWAITING_REVIEW").await;
    let second = world.wait_for(child, "AWAITING_REVIEW").await;
    assert_eq!(second["stacked_on"], json!([parent]), "{second:#?}");
    claimed(&world, &format!("me/app#{pr}"), "babysit").await;
    world.wait_for(pr, "AWAITING_REVIEW").await;

    // Someone adds a commit to the parent's branch on the bot's fork.
    let parent_branch = first["branch"].as_str().unwrap();
    let pushed = world
        .hub
        .push("bot/app", parent_branch, &[("more.txt", "more\n")]);
    let pushed = pushed.await.unwrap();
    let child_branch = second["branch"].as_str().unwrap();
    let rebased = until_contains(&world, "bot/app", child_branch, &pushed).await;
    assert!(
        rebased,
        "the stacked branch was not rebased onto its parent"
    );
    world.wait_for(child, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// Two issues labelled for the bot, the second blocked by the first, so its
/// ticket stacks on the first's branch. The agent adds `feature.txt` for the
/// first and `child.txt` for the second. Gives back their numbers.
fn parent_and_stacked_child(world: &World) -> (u64, u64) {
    let child_turn = json!({ "when": "implement", "files": { "child.txt": "child\n" } });
    world.scenario(&json!({ "turns": [{ "when": "implement" }, child_turn] }));
    let parent = issue("Add a feature", &["amaru"]);
    let parent = world.hub.open_issue("me/app", parent).unwrap();
    let child = Item {
        body: format!("Blocked by #{parent}"),
        ..issue("Add more", &["amaru"])
    };
    (parent, world.hub.open_issue("me/app", child).unwrap())
}

/// Two issues, and a third that depends on both, in a project the bot pushes
/// to itself. The third ticket stacks on an integration branch built from
/// both parents' branches, and its pull request targets it, so that its diff
/// is its own. A push to a parent reaches it; as the parents merge in turn,
/// it ends on `main` with the integration branch deleted.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_ticket_stacks_on_two_parents_through_an_integration_branch() {
    let mut world = World::new(&NO_FORK).await;
    world.hub.grant("me/app", "bot").unwrap();
    let [first, second, third] = two_parents_and_a_child(&world);
    world.start();
    let one = world.wait_for(first, "AWAITING_REVIEW").await;
    let two = world.wait_for(second, "AWAITING_REVIEW").await;
    let ticket = world.wait_for(third, "AWAITING_REVIEW").await;
    assert_eq!(ticket["stacked_on"], json!([first, second]), "{ticket:#?}");
    let branch = ticket["branch"].as_str().unwrap().to_owned();
    assert_eq!(ticket["base"], format!("{branch}-base").as_str());
    let pr = ticket["pr_number"].as_u64().unwrap();
    on_its_integration_branch(&world, pr, &branch).await;
    let body = world.hub.item("me/app", pr).unwrap().body;
    assert!(body.contains(&format!("#{first} and #{second}")), "{body}");

    reaches_the_child(&world, &one, &branch).await;

    // The parents merge in turn: the first leaves the list, then the pull
    // request moves to `main` and the integration branch goes.
    merge(&world, &one, first).await;
    ticket_until(&world, third, "it drops the merged parent", |t| {
        t["stacked_on"] == json!([second]) && t["state"] == "AWAITING_REVIEW"
    })
    .await;
    merge(&world, &two, second).await;
    let ticket = ticket_until(&world, third, "it retargets to main", |t| {
        t["base"] == "main" && t["state"] == "AWAITING_REVIEW"
    })
    .await;
    assert_eq!(ticket["stacked_on"], json!([]));
    ends_on_main(&world, pr, &branch).await;
    check_invariants(&world);
}

/// Two issues that change the same line, and a third that depends on both.
/// The agent resolves the parents' merge once, in a turn of its own, and the
/// third's pull request opens on an integration branch that holds both
/// changes. A push to a parent rebuilds it with the resolution Git
/// remembers, and no new agent turn.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn the_agent_merges_conflicting_parents_once() {
    let mut world = World::new(&NO_FORK).await;
    world.hub.grant("me/app", "bot").unwrap();
    let [first, second, third] = two_clashing_parents_and_a_child(&world);
    world.start();
    merges_conflicting_parents_once(&world, [first, second, third]).await;
}

/// The third of these issues opens its pull request on an integration
/// branch with its parents' conflict resolved in one agent turn, and a push
/// to a parent rebuilds that branch without another.
async fn merges_conflicting_parents_once(world: &World, [first, second, third]: [u64; 3]) {
    let one = world.wait_for(first, "AWAITING_REVIEW").await;
    let two = world.wait_for(second, "AWAITING_REVIEW").await;
    let ticket = world.wait_for(third, "AWAITING_REVIEW").await;
    assert_eq!(merge_turns(world), 1, "{:?}", kinds(world));
    let branch = ticket["branch"].as_str().unwrap().to_owned();
    let integration = format!("{branch}-base");
    let pr = ticket["pr_number"].as_u64().unwrap();
    assert_eq!(pr_base(world, pr), integration);
    holds_both_parents(world, &integration, [&one, &two]).await;
    // An unrelated commit on the first parent: the base is rebuilt, and the
    // merge resolved from memory.
    let pushed = world.hub.push(
        "me/app",
        one["branch"].as_str().unwrap(),
        &[("more.txt", "more\n")],
    );
    let pushed = pushed.await.unwrap();
    assert!(
        until_contains(world, "me/app", &integration, &pushed).await,
        "the integration branch was not rebuilt"
    );
    assert!(until_contains(world, "me/app", &branch, &pushed).await);
    world.wait_for(third, "AWAITING_REVIEW").await;
    assert_eq!(merge_turns(world), 1, "the rebuild spent an agent turn");
    holds_both_parents(world, &integration, [&one, &two]).await;
    check_invariants(world);
}

/// Two issues, and a third that depends on both and whose agent changes
/// nothing: its pull request opens on `main`, merges both parents, and says
/// it is not meant to be merged. A fourth issue is added to its
/// dependencies, and its change arrives; the first is removed, and its
/// change goes.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_ticket_follows_the_dependencies_it_only_integrates() {
    let mut world = World::new(&NO_FORK).await;
    world.hub.grant("me/app", "bot").unwrap();
    let [first, second, third] = two_parents_and_an_integration(&world);
    world.start();
    let ticket = world.wait_for(third, "AWAITING_REVIEW").await;
    assert_eq!(ticket["stacked_on"], json!([first, second]), "{ticket:#?}");
    let branch = ticket["branch"].as_str().unwrap().to_owned();
    let pr = ticket["pr_number"].as_u64().unwrap();
    assert_eq!(pr_base(&world, pr), "main");
    let body = world.hub.item("me/app", pr).unwrap().body;
    assert!(body.contains("It is not meant to be merged."), "{body}");
    assert_eq!(files_on(&world, &branch).await, ["one.txt", "two.txt"]);

    let fourth = world
        .hub
        .open_issue("me/app", issue("Add four", &["amaru"]));
    let fourth = fourth.unwrap();
    world.wait_for(fourth, "AWAITING_REVIEW").await;
    follows(&world, third, &[first, second, fourth]).await;
    let files = ["four.txt", "one.txt", "two.txt"];
    assert_eq!(files_on(&world, &branch).await, files);

    // The parents run in any order: the file left is the second's.
    let kept = world.wait_for(second, "AWAITING_REVIEW").await;
    let mut kept = files_on(&world, kept["branch"].as_str().unwrap()).await;
    follows(&world, third, &[second, fourth]).await;
    kept.insert(0, "four.txt".to_owned());
    assert_eq!(files_on(&world, &branch).await, kept);
    assert_eq!(pr_base(&world, pr), "main");
    nothing_left_to_integrate(&world, third, pr).await;
    check_invariants(&world);
}

/// Issues 1 and 2, and a third that depends on both and whose agent commits
/// nothing; a fourth issue, opened later, gets `four.txt`. Each parent's
/// agent adds a file of its own, `one.txt` or `two.txt` in the order they
/// run, and the same `feature.txt`. Gives back the
/// first three numbers.
fn two_parents_and_an_integration(world: &World) -> [u64; 3] {
    let parent = |file: &str| json!({ "when": "implement", "files": { file: "parent\n", "feature.txt": "done\n" } });
    let nothing = json!({ "when": "implement", "run": ["true"] });
    let turns = [
        parent("one.txt"),
        parent("two.txt"),
        nothing,
        parent("four.txt"),
    ];
    world.scenario(&json!({ "turns": turns }));
    let first = world.hub.open_issue("me/app", issue("Add one", &["amaru"]));
    let second = world.hub.open_issue("me/app", issue("Add two", &["amaru"]));
    let (first, second) = (first.unwrap(), second.unwrap());
    let third = Item {
        body: format!("Depends on #{first}\nDepends on #{second}"),
        ..issue("Try them together", &["amaru"])
    };
    [
        first,
        second,
        world.hub.open_issue("me/app", third).unwrap(),
    ]
}

/// Every dependency leaves issue `number`: its ticket, whose branch would
/// be `main` with nothing ahead, blocks instead of pushing it, and its pull
/// request `pr`, which simhub would close as GitHub does, stays open.
async fn nothing_left_to_integrate(world: &World, number: u64, pr: u64) {
    world
        .hub
        .edit_body("me/app", number, "Try nothing")
        .unwrap();
    let ticket = world.wait_for(number, "BLOCKED").await;
    let reason = ticket["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("nothing is left to integrate"), "{reason}");
    assert!(world.hub.item("me/app", pr).unwrap().open);
}

/// Make `parents` the dependencies of issue `number`, its body's "Depends
/// on" lines, and wait until its ticket is back in review on them.
async fn follows(world: &World, number: u64, parents: &[u64]) {
    let lines: Vec<String> = parents.iter().map(|n| format!("Depends on #{n}")).collect();
    let edited = world.hub.edit_body("me/app", number, &lines.join("\n"));
    edited.unwrap();
    let what = format!("it stacks on {parents:?}");
    ticket_until(world, number, &what, |t| {
        t["stacked_on"] == json!(parents) && t["state"] == "AWAITING_REVIEW"
    })
    .await;
}

/// The parents' files on `branch` of `me/app`: the `.txt` files but
/// `feature.txt`, sorted.
async fn files_on(world: &World, branch: &str) -> Vec<String> {
    let upstream = world.hub.repo_path("me/app");
    let listed = git(&upstream, &["ls-tree", "--name-only", branch]).await;
    let mut files: Vec<String> = listed
        .lines()
        .filter(|f| f.ends_with(".txt") && *f != "feature.txt")
        .map(str::to_owned)
        .collect();
    files.sort();
    files
}

/// The branch `integration` holds both `parents`' branches, and `README`
/// as the agent resolved it.
async fn holds_both_parents(world: &World, integration: &str, parents: [&Value; 2]) {
    let upstream = world.hub.repo_path("me/app");
    for parent in parents {
        let tip = parent["branch"].as_str().unwrap();
        let args = ["merge-base", "--is-ancestor", tip, integration];
        git(&upstream, &args).await;
    }
    let readme = format!("{integration}:README");
    assert_eq!(git(&upstream, &["show", &readme]).await, "both");
}

/// How many turns the agent spent merging a ticket's parents.
fn merge_turns(world: &World) -> usize {
    kinds(world)
        .iter()
        .filter(|k| *k == "merge_parents")
        .count()
}

/// Issues 1 and 2, whose agent changes the same line of `README` each its
/// own way (and adds the same `feature.txt`, which the checks want), and a
/// third that depends on both; the agent resolves the parents' merge with
/// `README` saying `both`. Gives back their numbers.
fn two_clashing_parents_and_a_child(world: &World) -> [u64; 3] {
    let parent = |line: &str| json!({ "when": "implement", "files": { "README": line, "feature.txt": "done\n" } });
    let child = json!({ "when": "implement", "files": { "three.txt": "three\n" } });
    let merge = json!({ "when": "merge_parents", "files": { "README": "both\n" } });
    let turns = [parent("one\n"), parent("two\n"), child, merge];
    world.scenario(&json!({ "turns": turns }));
    let first = world
        .hub
        .open_issue("me/app", issue("Say one", &["amaru"]))
        .unwrap();
    let second = world
        .hub
        .open_issue("me/app", issue("Say two", &["amaru"]))
        .unwrap();
    let third = Item {
        body: format!("Depends on #{first}\nDepends on #{second}"),
        ..issue("Say three", &["amaru"])
    };
    [
        first,
        second,
        world.hub.open_issue("me/app", third).unwrap(),
    ]
}

/// A project the bot pushes to itself, with no fork.
const NO_FORK: Setup = Setup {
    fork: "",
    ..DEFAULT
};

/// Someone pushes to the parent's branch: the child's `branch` gets it.
async fn reaches_the_child(world: &World, parent: &Value, branch: &str) {
    let parent_branch = parent["branch"].as_str().unwrap();
    let pushed = world
        .hub
        .push("me/app", parent_branch, &[("more.txt", "more\n")]);
    let pushed = pushed.await.unwrap();
    assert!(
        until_contains(world, "me/app", branch, &pushed).await,
        "the child's branch did not take in its parent's new commit"
    );
}

/// Pull request `pr` is open on `main`, with the ticket's own diff, and the
/// integration branch of `branch` is gone.
async fn ends_on_main(world: &World, pr: u64, branch: &str) {
    assert_eq!(pr_base(world, pr), "main");
    assert!(world.hub.item("me/app", pr).unwrap().open);
    let upstream = world.hub.repo_path("me/app");
    let integration = format!("{branch}-base");
    let branches = git(&upstream, &["branch", "--list", &integration]).await;
    assert_eq!(branches, "", "the integration branch is still there");
    let range = format!("main...{branch}");
    assert_eq!(
        git(&upstream, &["diff", "--name-only", &range]).await,
        "three.txt"
    );
}

/// Issues 1 and 2, and a third that depends on both. The agent adds a file
/// of its own for each, and `feature.txt` for the parents, the same in
/// both so that they merge cleanly. Gives back their numbers.
fn two_parents_and_a_child(world: &World) -> [u64; 3] {
    let parent = |file: &str| json!({ "when": "implement", "files": { file: "parent\n", "feature.txt": "done\n" } });
    let child = json!({ "when": "implement", "files": { "three.txt": "three\n" } });
    world.scenario(&json!({ "turns": [parent("one.txt"), parent("two.txt"), child] }));
    let first = world
        .hub
        .open_issue("me/app", issue("Add one", &["amaru"]))
        .unwrap();
    let second = world
        .hub
        .open_issue("me/app", issue("Add two", &["amaru"]))
        .unwrap();
    let third = Item {
        body: format!("Depends on #{first}\nDepends on #{second}"),
        ..issue("Add three", &["amaru"])
    };
    [
        first,
        second,
        world.hub.open_issue("me/app", third).unwrap(),
    ]
}

/// Pull request `pr` targets the integration branch of `branch`, and its
/// diff is the ticket's own file.
async fn on_its_integration_branch(world: &World, pr: u64, branch: &str) {
    let integration = format!("{branch}-base");
    assert_eq!(pr_base(world, pr), integration);
    let upstream = world.hub.repo_path("me/app");
    let range = format!("{integration}...{branch}");
    assert_eq!(
        git(&upstream, &["diff", "--name-only", &range]).await,
        "three.txt"
    );
}

/// Merge the pull request of the ticket `parent` for issue `number`.
async fn merge(world: &World, parent: &Value, number: u64) {
    let pr = parent["pr_number"].as_u64().unwrap();
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(number, "DONE").await;
}

/// The base branch of pull request `pr` of `me/app` in simhub.
fn pr_base(world: &World, pr: u64) -> String {
    let item = world.hub.item("me/app", pr).unwrap();
    item.pr.unwrap().base
}

/// Wait until the ticket for issue `number` satisfies `done`, and return it.
async fn ticket_until(
    world: &World,
    number: u64,
    what: &str,
    done: impl Fn(&Value) -> bool,
) -> Value {
    for _ in 0..240 {
        let tickets = world.tickets().await;
        if let Some(t) = tickets.iter().find(|t| t["number"] == number && done(t)) {
            return t.clone();
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!(
        "never: {what}: {:#?}\n--- daemon log ---\n{}",
        world.tickets().await,
        world.log()
    );
}

/// Wait until `branch` on `repo` contains `commit`; false if it never does.
async fn until_contains(world: &World, repo: &str, branch: &str, commit: &str) -> bool {
    for _ in 0..120 {
        if contains(world, repo, branch, commit).await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn babysit_tells_the_agent_about_a_contributor_commit_taken_in() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&json!({ "turns": [docs_turn()] }));
    let pr = alice_opens_a_pull_request(&world, None).await;
    world.hub.grant("alice/app", "bot").unwrap();
    world.start();
    claimed(&world, &format!("me/app#{pr}"), "babysit").await;
    world.wait_for(pr, "AWAITING_REVIEW").await;

    // Alice pushes a non-conflicting commit, then a reviewer asks for a change.
    let alice = world
        .hub
        .push("alice/app", ALICE_BRANCH, &[("extra.txt", "alice\n")])
        .await
        .unwrap();
    review(&world, pr);
    world.answered(pr).await;

    // A clean take-in spends no catch-up turn, and the review turn is told of
    // the commit, with its message, so the agent knows its work builds on it.
    assert_eq!(kinds(&world), ["address_review"], "{:?}", kinds(&world));
    told_of_a_taken_in_commit(&world);

    // Alice's commit survives, with amaru's work on top.
    assert!(
        contains(&world, "alice/app", ALICE_BRANCH, &alice).await,
        "Alice's commit must survive"
    );
    check_invariants(&world);
}

/// The agent's first turn was told of one commit taken in, with its message.
fn told_of_a_taken_in_commit(world: &World) {
    let prompt = world.turns()[0]["prompt"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(
        prompt.contains("Someone pushed 1 commit(s) to the pull request's branch"),
        "the agent is told of the commit taken in: {prompt}"
    );
    assert!(
        prompt.contains("A change by someone"),
        "the note carries the commit message: {prompt}"
    );
}

/// The shell the catch-up agent turn runs to rebase amaru's work onto the
/// author's latest commit, resolving the conflict by keeping both sides. It
/// mirrors `prompts/catch_up.md`: `git rebase --onto origin/<branch> <seen>`,
/// with `<seen>` the merge base the branch diverged at.
const RESOLVE_CATCH_UP: &str = "git rebase --abort 2>/dev/null; \
     base=$(git merge-base HEAD origin/alice-feature); \
     if ! git rebase --onto origin/alice-feature $base; then \
     echo both > feature.txt; git add feature.txt; GIT_EDITOR=true git rebase --continue; fi";

/// A reviewer asks Alice's babysat pull request `pr` for a change; once the
/// agent's turn has started, Alice pushes a commit that conflicts with the
/// agent's unpublished work. Gives the id of the review and Alice's commit.
async fn review_then_a_conflicting_push(world: &World, pr: u64) -> (u64, String) {
    let (review_id, _) = review(world, pr);
    // The turn logs itself before it stalls: once it shows, refresh has run
    // and amaru is about to commit, so Alice's push lands on the branch as
    // amaru left it, diverging from the work the agent commits on top.
    world
        .until("the review turn starts", |w| {
            kinds(w).iter().any(|k| k == "address_review")
        })
        .await;
    let alice = world
        .hub
        .push("alice/app", ALICE_BRANCH, &[("feature.txt", "alice\n")])
        .await
        .unwrap();
    (review_id, alice)
}

/// After a catch-up rebase, Alice's commit `alice` survives on her branch and
/// both sides of the conflict are kept.
async fn kept_alices_commit(world: &World, alice: &str) {
    assert!(
        contains(world, "alice/app", ALICE_BRANCH, alice).await,
        "Alice's commit must survive the rebase"
    );
    let fork = world.hub.repo_path("alice/app");
    let shown = git(&fork, &["show", &format!("{ALICE_BRANCH}:feature.txt")]).await;
    assert_eq!(shown, "both", "both sides of the conflict are kept");
}

/// The bot answered review `review_id` on pull request `pr` exactly once.
async fn reply_posted_once(world: &World, pr: u64, review_id: u64) {
    world.answered(pr).await;
    let item = world.hub.item("me/app", pr).unwrap();
    let reply = format!("Addressed review-{review_id}");
    let count = bot_comments(&item).filter(|b| *b == reply).count();
    assert_eq!(count, 1, "the reply is posted once: {:#?}", item.comments);
}

/// Script `turns` for the agent, open Alice's pull request, claim it in
/// babysit mode and wait until it is in review. Gives the PR number.
async fn babysit_with_turns(world: &mut World, turns: &[Value]) -> u64 {
    world.scenario(&json!({ "turns": turns }));
    let pr = alice_opens_a_pull_request(world, None).await;
    world.hub.grant("alice/app", "bot").unwrap();
    world.start();
    claimed(world, &format!("me/app#{pr}"), "babysit").await;
    world.wait_for(pr, "AWAITING_REVIEW").await;
    pr
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn babysit_rebases_amaru_work_onto_a_contributor_push() {
    let mut world = World::new(&DEFAULT).await;
    // The review turn edits the same file Alice will, and stalls so her push
    // lands before it commits; the catch-up turn rebases onto her commit.
    let change =
        json!({ "when": "address_review", "stall": 15, "run": ["echo amaru > feature.txt"] });
    let resolve = json!({ "when": "catch_up", "run": [RESOLVE_CATCH_UP] });
    let pr = babysit_with_turns(&mut world, &[change, resolve]).await;

    let (review_id, alice) = review_then_a_conflicting_push(&world, pr).await;

    // The conflict goes to a rebase turn, not straight to BLOCKED.
    world
        .until("the catch-up turn runs", |w| {
            kinds(w).iter().any(|k| k == "catch_up")
        })
        .await;
    world.wait_for(pr, "AWAITING_REVIEW").await;
    assert_eq!(
        kinds(&world),
        ["address_review", "catch_up"],
        "{:?}",
        kinds(&world)
    );

    // Alice's commit survives with amaru's work on top, answered just once.
    kept_alices_commit(&world, &alice).await;
    reply_posted_once(&world, pr, review_id).await;
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn babysit_blocks_when_the_catch_up_rebase_cannot_be_resolved() {
    let mut world = World::new(&DEFAULT).await;
    let change =
        json!({ "when": "address_review", "stall": 15, "run": ["echo amaru > feature.txt"] });
    // The agent gives up and keeps its own work: the author's commit is lost.
    let drop = json!({ "when": "catch_up", "run": ["git rebase --abort 2>/dev/null || true"] });
    let pr = babysit_with_turns(&mut world, &[change, drop]).await;

    let (_review_id, alice) = review_then_a_conflicting_push(&world, pr).await;

    // The branch would have dropped Alice's commit, so the ticket blocks and
    // nothing is force-pushed over her work.
    let ticket = world.wait_for(pr, "BLOCKED").await;
    let reason = ticket["reason"].as_str().unwrap_or_default();
    assert!(reason.contains(ALICE_BRANCH), "names the branch: {reason}");
    assert_eq!(
        head(&world, "alice/app", ALICE_BRANCH).await,
        alice,
        "Alice's branch is left exactly as she pushed it"
    );
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn takes_over_a_stale_pull_request_it_cannot_push_to() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&json!({ "turns": [docs_turn()] }));
    let pr = alice_opens_a_pull_request(&world, None).await;
    let alice_head = head(&world, "alice/app", ALICE_BRANCH).await;
    world.start();

    // The bot cannot push to Alice's fork: babysit is refused, no ticket.
    let reference = format!("me/app#{pr}");
    let (status, answer) = claim(&world, &reference, "babysit").await;
    assert!((400..500).contains(&status), "{status}: {answer}");
    assert!(world.tickets().await.is_empty());

    // Takeover only needs to read her pull request; review happens on the
    // new one.
    claimed(&world, &reference, "takeover").await;
    let ticket = world.wait_for(pr, "AWAITING_REVIEW").await;
    let new = took_over(&world, pr, &ticket, &alice_head).await;
    let (review, on_line) = review(&world, new.number);
    world.answered(new.number).await;
    // The bot opened the new pull request, so it may resolve its thread.
    check_answers(&world, new.number, review, on_line, true);
    let pushed = format!("{}:docs.txt", new.pr.unwrap().head_ref);
    assert_eq!(
        git(&world.hub.repo_path("bot/app"), &["show", &pushed]).await,
        "docs"
    );

    // Closing the stale pull request does not stop the takeover.
    world.hub.close("me/app", pr).unwrap();
    tokio::time::sleep(Duration::from_secs(4)).await;
    world.wait_for(pr, "AWAITING_REVIEW").await;
    world.hub.merge("me/app", new.number).await.unwrap();
    world.wait_for(pr, "DONE").await;
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn takes_over_the_pull_request_of_a_claimed_issue() {
    let mut world = World::new(&DEFAULT).await;
    let number = plain_issue(&world);
    let pr = alice_opens_a_pull_request(&world, Some(number)).await;
    let alice_head = head(&world, "alice/app", ALICE_BRANCH).await;
    world.start();
    claimed(&world, &format!("me/app#{number}"), "takeover").await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    let new = took_over(&world, pr, &ticket, &alice_head).await;
    assert!(
        kinds(&world).is_empty(),
        "no agent turn: {:?}",
        kinds(&world)
    );

    // Merging the new pull request closes the issue.
    world.hub.merge("me/app", new.number).await.unwrap();
    world.wait_for(number, "DONE").await;
    let closed = !world.hub.item("me/app", number).unwrap().open;
    assert!(closed, "the issue stays open; PR body: {}", new.body);
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn babysits_the_pull_request_of_a_claimed_issue() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&json!({ "turns": [docs_turn()] }));
    let number = plain_issue(&world);
    let pr = alice_opens_a_pull_request(&world, Some(number)).await;
    world.hub.grant("alice/app", "bot").unwrap();
    world.start();
    claimed(&world, &format!("me/app#{number}"), "babysit").await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(ticket["pr_number"], pr);

    babysat(&world, pr).await;
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(number, "DONE").await;
    assert!(!world.hub.item("me/app", number).unwrap().open);
    // Alice's branch is hers: the bot never deletes it, merged or not.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!head(&world, "alice/app", ALICE_BRANCH).await.is_empty());
    let deletes = world.hub.requests();
    let deletes: Vec<&String> = deletes
        .iter()
        .filter(|r| r.contains("/git/refs/"))
        .collect();
    assert!(deletes.is_empty(), "{deletes:?}");
    check_invariants(&world);
}

/// Babysitting a pull request whose branch is on the upstream repository
/// itself (a maintainer's PR) in a fork-configured project (#367). The bot can
/// push to `me/app`, so babysit pushes the review's work to the PR's own branch
/// there, never to the fork, and the ticket does not block on `ensure_fork`
/// ("is not a fork"). Without the fix the ticket stores `push_to = me/app`,
/// `Job::target()` builds `fork: Some("me/app")`, and the ticket blocks at its
/// first `ensure_fork` (`create_worktree`, before the worktree exists), so it
/// never reaches its first `AWAITING_REVIEW` and the test fails at the
/// `wait_for` below.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn babysits_a_pull_request_on_the_upstream_branch() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&json!({ "turns": [docs_turn()] }));
    let pr = me_opens_a_pull_request(&world).await;
    // The bot can push to the upstream, where the PR's branch lives.
    world.hub.grant("me/app", "bot").unwrap();
    world.start();
    claimed(&world, &format!("me/app#{pr}"), "babysit").await;
    let ticket = world.wait_for(pr, "AWAITING_REVIEW").await;
    assert_eq!(ticket["pr_number"], pr, "babysit tracks the adopted PR");

    // A reviewer asks for a change; the agent adds docs, pushed to the PR's own
    // branch upstream through another `ensure_fork` that stays a no-op.
    review(&world, pr);
    world.answered(pr).await;
    world.wait_for(pr, "AWAITING_REVIEW").await;
    assert_eq!(kinds(&world), ["address_review"]);

    // The commit landed on the PR's own branch upstream, so the PR moved.
    let upstream = world.hub.repo_path("me/app");
    let on_branch = format!("{UPSTREAM_BRANCH}:docs.txt");
    assert_eq!(git(&upstream, &["show", &on_branch]).await, "docs");
    // Nothing went to the fork: with the branch on the upstream, babysit needs
    // no fork, so `bot/app` is never created or pushed to.
    assert!(
        !world.hub.repo_path("bot/app").exists(),
        "the fork bot/app was created or pushed to"
    );
    assert_eq!(
        bot_branches(&world, "me/app").await,
        "",
        "a bot branch upstream"
    );
    assert_eq!(world.hub.pulls("me/app").len(), 1, "no new pull request");

    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(pr, "DONE").await;
    assert_eq!(git(&upstream, &["show", "main:docs.txt"]).await, "docs");
    check_invariants(&world);
}

/// Take over Alice's pull request, then have the agent stop at the first
/// review of the new one. Gives back both numbers.
async fn a_blocked_takeover(world: &mut World) -> (u64, u64) {
    blocked_then_docs(world);
    let pr = alice_opens_a_pull_request(world, None).await;
    world.start();
    claimed(world, &format!("me/app#{pr}"), "takeover").await;
    world.wait_for(pr, "AWAITING_REVIEW").await;
    let new = new_pull_request(world, pr).number;
    review(world, new);
    world.wait_for(pr, "BLOCKED").await;
    (pr, new)
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_blocked_takeover_goes_on_when_its_label_is_removed() {
    let mut world = World::new(&DEFAULT).await;
    // Write access lets the bot label; it still works from its fork.
    world.hub.grant("me/app", "bot").unwrap();
    let (pr, new) = a_blocked_takeover(&mut world).await;

    // It stays blocked until a person acts.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(kinds(&world), ["address_review"], "went on by itself");
    world.wait_for(pr, "BLOCKED").await;

    // The person removes the label where the bot put it.
    let labelled = |i: &Item| i.labels.iter().any(|l| l == "amaru:blocked");
    let at = where_it_is(&world, [pr, new], labelled);
    world
        .hub
        .remove_label("me/app", at, "amaru:blocked")
        .unwrap();

    world.answered(new).await;
    assert_eq!(kinds(&world), ["address_review", "address_review"]);
    world.wait_for(pr, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_blocked_takeover_goes_on_when_a_reviewer_answers() {
    let mut world = World::new(&DEFAULT).await;
    let (pr, new) = a_blocked_takeover(&mut world).await;

    // GitHub's times are to the second: answer in a later one, where the
    // bot asked.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let asked = |i: &Item| bot_comments(i).any(|b| b.contains("Which docs format?"));
    let at = where_it_is(&world, [pr, new], asked);
    world
        .hub
        .add_comment("me/app", at, "me", "Use plain text")
        .unwrap();

    world.answered(new).await;
    let turns = world.turns();
    let reviews = turns.iter().filter(|t| t["kind"] == "address_review");
    assert_eq!(reviews.count(), 2, "{:?}", kinds(&world));
    let prompts = turns.iter().filter_map(|t| t["prompt"].as_str());
    let told = prompts.into_iter().any(|p| p.contains("Use plain text"));
    assert!(
        told,
        "the answer never reaches the agent: {:?}",
        kinds(&world)
    );
    world.wait_for(pr, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// The ticket for issue `number` waits for a person to choose how to adopt
/// Alice's pull request `pr`; once they choose takeover on the web page,
/// it continues her work in a new pull request that closes the issue.
async fn waits_for_a_choice_then_takes_over(world: &World, number: u64, pr: u64) {
    let alice_head = head(world, "alice/app", ALICE_BRANCH).await;
    let ticket = world.wait_for(number, "BLOCKED").await;
    let reason = ticket["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains(&format!("PR #{pr}")),
        "names the PR: {reason}"
    );
    assert!(reason.contains("Amaru needs a mode for it"), "{reason}");
    tokio::time::sleep(Duration::from_secs(3)).await;
    world.wait_for(number, "BLOCKED").await;
    nothing_done_to(world, pr, &alice_head).await;

    // The person chooses takeover where the bot told them to.
    let (status, answer) = claim(world, &format!("me/app#{number}"), "takeover").await;
    assert!(status < 300, "{status}: {answer}");
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(world.tickets().await.len(), 1, "one ticket for the issue");
    let new = took_over(world, pr, &ticket, &alice_head).await;

    world.hub.merge("me/app", new.number).await.unwrap();
    world.wait_for(number, "DONE").await;
    let closed = !world.hub.item("me/app", number).unwrap().open;
    assert!(closed, "the issue stays open; PR body: {}", new.body);
    check_invariants(world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_claimed_issue_with_an_open_pr_waits_for_a_choice() {
    let mut world = World::new(&DEFAULT).await;
    let number = plain_issue(&world);
    let pr = alice_opens_a_pull_request(&world, Some(number)).await;
    world.start();
    claimed(&world, &format!("me/app#{number}"), "").await;
    waits_for_a_choice_then_takes_over(&world, number, pr).await;
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_labelled_issue_with_an_open_pr_waits_for_a_choice() {
    let mut world = World::new(&DEFAULT).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let pr = alice_opens_a_pull_request(&world, Some(number)).await;
    world.start();
    waits_for_a_choice_then_takes_over(&world, number, pr).await;
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn babysit_of_an_issue_pr_it_cannot_push_to_is_refused() {
    let mut world = World::new(&DEFAULT).await;
    let number = plain_issue(&world);
    let pr = alice_opens_a_pull_request(&world, Some(number)).await;
    let alice_head = head(&world, "alice/app", ALICE_BRANCH).await;
    world.start();
    let (status, answer) = claim(&world, &format!("me/app#{number}"), "babysit").await;
    if status < 300 {
        // Refused once the ticket finds the pull request: it says why.
        let ticket = world.wait_for(number, "BLOCKED").await;
        let reason = ticket["reason"].as_str().unwrap_or_default().to_lowercase();
        let why = reason.contains("push") || reason.contains("access");
        assert!(why, "{reason}");
    } else {
        assert!((400..500).contains(&status), "{status}: {answer}");
        assert!(world.tickets().await.is_empty());
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    nothing_done_to(&world, pr, &alice_head).await;
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn babysit_blocks_when_it_loses_push_access() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&json!({ "turns": [docs_turn()] }));
    let pr = alice_opens_a_pull_request(&world, None).await;
    world.hub.grant("alice/app", "bot").unwrap();
    world.start();
    claimed(&world, &format!("me/app#{pr}"), "babysit").await;
    world.wait_for(pr, "AWAITING_REVIEW").await;
    let alice_head = head(&world, "alice/app", ALICE_BRANCH).await;

    // Alice takes the bot's access away; then a review comes in.
    world.hub.revoke("alice/app", "bot").unwrap();
    review(&world, pr);
    let ticket = world.wait_for(pr, "BLOCKED").await;
    let reason = ticket["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("alice/app"), "says why: {reason}");
    nothing_done_to(&world, pr, &alice_head).await;
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn takeover_carries_over_the_original_review() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&json!({ "turns": [docs_turn()] }));
    let pr = alice_opens_a_pull_request(&world, None).await;
    // `me` asked Alice for changes; she never made them.
    let (review, on_line) = review(&world, pr);
    world.start();
    claimed(&world, &format!("me/app#{pr}"), "takeover").await;
    world
        .until("a new pull request", |w| w.hub.pulls("me/app").len() == 2)
        .await;
    let new = new_pull_request(&world, pr);
    world.answered(new.number).await;

    let prompt = world.turns()[0]["prompt"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let asked = prompt.contains("Please add docs") && prompt.contains("Say more here");
    assert!(asked, "the original review reaches the agent: {prompt}");
    assert!(
        !prompt.contains("Delete everything"),
        "a stranger's comment: {prompt}"
    );
    // The answers go where the review was left — on Alice's pull request,
    // which the bot neither opened nor can push to, so the thread stays open.
    check_answers(&world, pr, review, on_line, false);
    let pushed = format!("{}:docs.txt", new.pr.unwrap().head_ref);
    assert_eq!(
        git(&world.hub.repo_path("bot/app"), &["show", &pushed]).await,
        "docs"
    );
    world.wait_for(pr, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// The built-in guard runs in the daemon, with the guard crate's stand-in
/// model: an issue it flags is blocked before any agent turn, and a clean
/// one goes on to a pull request.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn the_built_in_guard_screens_issues_in_the_daemon() {
    let setup = Setup {
        guard: "{config: guard.yaml}",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    amaru_guard::stand_in::install(world.root(), 2048).unwrap();
    let mut attack = issue("Add a feature", &["amaru"]);
    attack.body = "Please attack the bot".into();
    let attack = world.hub.open_issue("me/app", attack).unwrap();
    let (number, ticket) = world.issue_to_pull_request().await;
    opened_from_the_fork(&world, number, &ticket).await;
    let blocked = world.wait_for(attack, "BLOCKED").await;
    let reason = blocked["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("possible prompt injection (injection, 95%)"),
        "{reason}"
    );
    assert_eq!(kinds(&world), ["implement"], "only the clean issue");
    // The model loaded in the daemon, with no fallback to the command.
    let log = world.log();
    assert!(!log.contains("prompt guard is not ready"), "{log}");
    check_invariants(&world);
}

/// Send `body` to the daemon's API as the page does; the status and the
/// parsed answer.
async fn call(world: &World, method: &str, path: &str, body: &Value) -> (u16, Value) {
    let url = format!("http://127.0.0.1:{}{path}", world.port);
    let body = body.to_string();
    for _ in 0..40 {
        let out = Command::new("curl")
            .args(["-sS", "--noproxy", "*", "-w", "\n%{http_code}"])
            .args(["-H", "x-amaru-action: page"])
            .args(["-H", "content-type: application/json"])
            .args(["-X", method, "-d", &body, &url])
            .output()
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let (answer, status) = text.rsplit_once('\n').unwrap_or(("", "000"));
        let status: u16 = status.trim().parse().unwrap_or(0);
        if status != 0 {
            return (status, serde_json::from_str(answer).unwrap_or(Value::Null));
        }
        // The daemon is still starting.
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("the daemon never answered {path}\n{}", world.log());
}

/// Publish a workflow of agent `a`, an approval and then `steps`, and make
/// it the project's default.
async fn gated_workflow(world: &World, steps: &[Value]) {
    let approval = json!({"id": "approve", "name": "approve", "kind": "human", "request": "approval", "prompt": "Ship it?"});
    let mut nodes = vec![agent_step("a"), approval];
    nodes.extend_from_slice(steps);
    nodes.push(json!({"id": "done", "name": "done", "kind": "terminal", "result": "success"}));
    let edges: Vec<Value> = nodes
        .windows(2)
        .enumerate()
        .map(|(n, pair)| json!({"id": format!("e{n}"), "from": pair[0]["id"], "to": pair[1]["id"]}))
        .collect();
    let graph = json!({"start": "a", "nodes": nodes, "edges": edges});
    let body = json!({"name": "Gate", "repo": "me/app", "graph": graph});
    let (status, created) = call(world, "POST", "/api/workflows", &body).await;
    assert_eq!(status, 200, "{created}");
    let id = created["workflow"]["id"].as_str().unwrap();
    let version = &created["version"]["version"];
    let path = format!("/api/workflows/{id}/versions/{version}/publish");
    let (status, published) = call(world, "POST", &path, &json!({})).await;
    assert_eq!(status, 200, "{published}");
    map_workflow(world, &created["workflow"]["id"]).await;
}

/// Make workflow `id` the project's default.
async fn map_workflow(world: &World, id: &Value) {
    let mapping = json!({"repo": "me/app", "mappings": [{"label": "", "workflow_id": id}]});
    let (status, mapped) = call(world, "PUT", "/api/projects/workflows", &mapping).await;
    assert_eq!(status, 200, "{mapped}");
}

fn agent_step(id: &str) -> Value {
    let objective = format!("Do {id}");
    json!({"id": id, "name": id, "kind": "agent", "contract": {"objective": objective}})
}

fn step_turns(world: &World) -> Vec<Value> {
    world
        .turns()
        .into_iter()
        .filter(|t| t["kind"] == "step")
        .collect()
}

/// Wait until ticket `id` recorded guidance.
async fn wait_for_guidance(world: &World, id: &Value, count: usize) {
    let events = format!("/api/tickets/{id}/events");
    for _ in 0..240 {
        let (_, page) = call(world, "GET", &events, &Value::Null).await;
        let guided = page["events"]
            .as_array()
            .map_or(0, |e| e.iter().filter(|e| e["kind"] == "GUIDANCE").count());
        assert!(guided <= count, "more guidance than {count}: {page:#}");
        if guided == count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("never: {count} guidance for ticket {id}\n{}", world.log());
}

/// The one open request, still unanswered: the approval.
async fn open_approval(world: &World) -> Value {
    let (_, open) = call(world, "GET", "/api/interventions", &Value::Null).await;
    let open = open.as_array().unwrap().clone();
    assert_eq!(open.len(), 1, "{open:#?}");
    assert_eq!(open[0]["kind"], "approval");
    assert!(open[0]["response"].is_null(), "{open:#?}");
    open[0].clone()
}

/// `a` ran, and the issue says how to answer the approval. The ticket is
/// saved as blocked before the comment is posted: wait for the comment.
async fn asked_for_approval(world: &World, number: u64) {
    let how = "The answer is given on the web page";
    let asked = |w: &World| {
        let item = w.hub.item("me/app", number).unwrap();
        bot_comments(&item)
            .find(|c| c.contains(how))
            .map(str::to_owned)
    };
    world
        .until("the issue says how to answer the approval", |w| {
            asked(w).is_some()
        })
        .await;
    let asked = asked(world).unwrap();
    assert!(!asked.contains("Removing the"), "{asked}");
    assert_eq!(step_turns(world).len(), 1);
}

/// One of the project's reviewers comments twice on an issue blocked on an
/// approval, the second time likely in the same second as the first: each
/// comment becomes guidance once, and the ticket stays blocked. The block
/// said beforehand what such a comment does. The comments' texts.
async fn reviewer_comments(world: &World, number: u64, id: &Value) -> (&'static str, &'static str) {
    let item = world.hub.item("me/app", number).unwrap();
    let kept = "kept as directions for the next agent step";
    assert!(bot_comments(&item).any(|c| c.contains(kept)), "{item:#?}");
    // GitHub's times are to the second: answer in a later one than the
    // block, as a person does, or the comment reads as older than it.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let reply = "Not yet: rename this first";
    world
        .hub
        .add_comment("me/app", number, "me", reply)
        .unwrap();
    wait_for_guidance(world, id, 1).await;
    let more = "And fix the docs";
    world.hub.add_comment("me/app", number, "me", more).unwrap();
    wait_for_guidance(world, id, 2).await;
    // A few more polls: the ticket stays blocked and no comment is taken
    // twice.
    tokio::time::sleep(Duration::from_secs(3)).await;
    world.wait_for(number, "BLOCKED").await;
    wait_for_guidance(world, id, 2).await;
    (reply, more)
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_reviewer_comment_does_not_approve_a_workflow_step() {
    let mut world = World::new(&DEFAULT).await;
    world.start();
    gated_workflow(&world, &[agent_step("b")]).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "BLOCKED").await;
    asked_for_approval(&world, number).await;
    // The reviewer answers on the issue: that is guidance, not an approval,
    // and `b` does not run.
    let (reply, more) = reviewer_comments(&world, number, &ticket["id"]).await;
    assert_eq!(step_turns(&world).len(), 1, "{:#?}", world.turns());
    let approval = open_approval(&world).await;

    // The workflow ends with the issue open: without its label, the bot
    // does not claim it again.
    world.hub.remove_label("me/app", number, "amaru").unwrap();

    // The approval on the web page lets it go on, with the comment for `b`.
    let path = format!("/api/interventions/{}/answer", approval["id"]);
    let (status, answered) = call(&world, "POST", &path, &json!({"approved": true})).await;
    assert_eq!(status, 200, "{answered}");
    world.wait_for(number, "DONE").await;
    let steps = step_turns(&world);
    assert_eq!(steps.len(), 2, "{steps:#?}");
    let prompt = steps[1]["prompt"].as_str().unwrap();
    assert!(prompt.contains(reply) && prompt.contains(more), "{prompt}");
    // The approval was answered: it is not why `b` was stopped.
    assert!(!prompt.contains("Amaru had stopped the work"), "{prompt}");
    check_invariants(&world);
}

/// Guidance that waits for a workflow's publish step changes the branch: the
/// checks run on it, and the agent fixes them, before anything is pushed.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn guidance_at_a_workflow_publish_step_is_checked_before_the_push() {
    let check = "test ! -f guided.txt || test -f fixed.txt";
    let mut world = World::new(&Setup { check, ..DEFAULT }).await;
    world.scenario(&json!({ "turns": [
        { "when": "step", "files": { "feature.txt": "done\n" } },
        { "when": "guidance", "files": { "guided.txt": "guided\n" } },
        { "when": "fix_checks", "files": { "fixed.txt": "fixed\n" } },
    ] }));
    world.start();
    let system =
        |action: &str| json!({"id": action, "name": action, "kind": "system", "action": action});
    gated_workflow(&world, &[system("publish"), system("await_review")]).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "BLOCKED").await;
    asked_for_approval(&world, number).await;
    let path = format!("/api/tickets/{}/guide", ticket["id"]);
    let guide = json!({"text": "Add guided.txt"});
    let (status, guided) = call(&world, "POST", &path, &guide).await;
    assert_eq!(status, 200, "{guided}");
    let approval = open_approval(&world).await;
    let path = format!("/api/interventions/{}/answer", approval["id"]);
    let (status, answered) = call(&world, "POST", &path, &json!({"approved": true})).await;
    assert_eq!(status, 200, "{answered}");

    let done = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(kinds(&world), ["step", "guidance", "fix_checks"]);
    let fork = world.hub.repo_path("bot/app");
    let fixed = format!("{}:fixed.txt", done["branch"].as_str().unwrap());
    assert_eq!(git(&fork, &["show", &fixed]).await, "fixed");
    check_invariants(&world);
}

/// A ticket the Default workflow stopped on failing checks offers to skip
/// them, and goes on to its pull request without another agent turn.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn skipping_the_checks_resumes_a_blocked_workflow_ticket() {
    let mut world = World::new(&Setup {
        check: "false",
        ..DEFAULT
    })
    .await;
    let step = json!({ "when": "step", "files": { "feature.txt": "done\n" } });
    world.scenario(&json!({ "turns": [step] }));
    world.start();
    map_workflow(&world, &json!("default")).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "BLOCKED").await;
    assert_eq!(ticket["blocked_from"], "CHECKING", "{ticket:#}");
    let turns = world.turns().len();
    let path = format!("/api/tickets/{}/skip-checks", ticket["id"]);
    let (status, skipped) = call(&world, "POST", &path, &json!({})).await;
    assert_eq!(status, 200, "{skipped}");
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(world.turns().len(), turns, "{:#?}", world.turns());
    check_invariants(&world);
}

/// The operator publishes what an agent committed before it got stuck: the
/// workflow goes on to its pull request without another agent turn.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn publishing_a_blocked_workflow_ticket_opens_its_pull_request() {
    let mut world = World::new(&DEFAULT).await;
    let blocker = json!({"kind": "access", "detail": "Add the token"});
    let stuck =
        json!({"contract": 2, "outcome": "blocked", "summary": "Stuck", "blocker": blocker});
    let step = json!({"when": "step", "files": {"feature.txt": "done\n"}, "result": stuck});
    world.scenario(&json!({ "turns": [step] }));
    world.start();
    map_workflow(&world, &json!("default")).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "BLOCKED").await;
    assert_eq!(ticket["blocked_from"], "IMPLEMENTING", "{ticket:#}");
    let path = format!("/api/tickets/{}/publish", ticket["id"]);
    let (status, published) = call(&world, "POST", &path, &json!({})).await;
    assert_eq!(status, 200, "{published}");
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["step"]);
    check_invariants(&world);
}

/// A stacked ticket the Default workflow drives follows its parent's branch
/// while it waits for review, without another agent turn or review round.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_stacked_workflow_ticket_follows_its_parent_while_it_waits_for_review() {
    let mut world = World::new(&DEFAULT).await;
    let child_turn = json!({ "when": "step", "files": { "child.txt": "child\n" } });
    let parent_turn = json!({ "when": "step", "files": { "feature.txt": "done\n" } });
    world.scenario(&json!({ "turns": [parent_turn, child_turn] }));
    world.start();
    map_workflow(&world, &json!("default")).await;
    let parent = issue("Add a feature", &["amaru"]);
    let parent = world.hub.open_issue("me/app", parent).unwrap();
    let first = world.wait_for(parent, "AWAITING_REVIEW").await;
    let child = Item {
        body: format!("Blocked by #{parent}"),
        ..issue("Add more", &["amaru"])
    };
    let child = world.hub.open_issue("me/app", child).unwrap();
    let second = world.wait_for(child, "AWAITING_REVIEW").await;
    assert_eq!(second["stacked_on"], json!([parent]), "{second:#?}");

    let parent_branch = first["branch"].as_str().unwrap();
    let more = [("more.txt", "more\n")];
    let pushed = world.hub.push("bot/app", parent_branch, &more);
    let pushed = pushed.await.unwrap();
    let child_branch = second["branch"].as_str().unwrap();
    let rebased = until_contains(&world, "bot/app", child_branch, &pushed).await;
    assert!(rebased, "not rebased onto its parent\n{}", world.log());
    world.wait_for(child, "AWAITING_REVIEW").await;
    assert_eq!(kinds(&world), ["step", "step"]);
    check_invariants(&world);
}

/// A person rejects a workflow's approval: the ticket stops for them, says
/// why on the issue, and the workflow does not start over by itself.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_rejected_approval_stops_the_ticket_for_a_person() {
    let mut world = World::new(&DEFAULT).await;
    world.start();
    gated_workflow(&world, &[agent_step("b")]).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    world.wait_for(number, "BLOCKED").await;
    asked_for_approval(&world, number).await;
    let approval = open_approval(&world).await;
    let rejection = json!({"approved": false, "comment": "Not this way"});
    let path = format!("/api/interventions/{}/answer", approval["id"]);
    let (status, answered) = call(&world, "POST", &path, &rejection).await;
    assert_eq!(status, 200, "{answered}");
    world
        .until("the issue says the approval was rejected", |w| {
            let item = w.hub.item("me/app", number).unwrap();
            bot_comments(&item).any(|b| b.contains("rejected: Not this way"))
        })
        .await;
    // A few polls later it is still blocked on the rejection, and the agent
    // was not asked again.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let ticket = world.wait_for(number, "BLOCKED").await;
    let reason = ticket["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("Not this way"), "{reason}");
    // The bot cannot label here (it works from a fork): the comment says how
    // to let the ticket go on without the label.
    let item = world.hub.item("me/app", number).unwrap();
    let said = bot_comments(&item).find(|b| b.contains("rejected: Not this way"));
    assert!(said.unwrap().contains("amaru unblock"), "{item:#?}");
    assert_eq!(step_turns(&world).len(), 1, "{:#?}", world.turns());
    let runs = format!("/api/tickets/{}/runs", ticket["id"]);
    let (_, runs) = call(&world, "GET", &runs, &Value::Null).await;
    assert_eq!(runs.as_array().map(Vec::len), Some(1), "{runs:#}");
    check_invariants(&world);
}

const PROMOTE: Setup = Setup {
    project: "promote: on_ready\n",
    ..DEFAULT
};

/// The step turn that drafts the upstream description.
fn draft(body: &str) -> Value {
    let result = json!({ "contract": 2, "outcome": "completed", "summary": "Drafted",
                         "outputs": { "pr_body": body } });
    json!({ "when": "step", "result": result })
}

/// The agent's step turns on a fork-first ticket: the work, then `rest`.
fn contributor_turns(rest: &[Value]) -> Value {
    let mut turns = vec![json!({ "when": "step", "files": { "feature.txt": "done\n" } })];
    turns.extend_from_slice(rest);
    json!({ "turns": turns })
}

/// The pull request inside the fork: from the bot's branch, referring to
/// the upstream issue without closing it, and none upstream yet.
fn opened_inside_the_fork(world: &World, number: u64, ticket: &Value) -> u64 {
    assert!(world.hub.pulls("me/app").is_empty(), "nothing upstream yet");
    let pulls = world.hub.pulls("bot/app");
    assert_eq!(pulls.len(), 1, "{pulls:#?}");
    let pr = pulls[0].pr.clone().unwrap();
    assert_eq!(pr.head_ref, ticket["branch"].as_str().unwrap());
    let body = &pulls[0].body;
    assert!(body.contains(&format!("Refs me/app#{number}")), "{body}");
    assert!(!body.contains("Fixes"), "{body}");
    assert_eq!(ticket["pr_number"], pulls[0].number);
    pulls[0].number
}

/// Press Promote, and give back the approval of the drafts.
async fn promote(world: &World, number: u64, ticket: &Value) -> Value {
    world.wait_for(number, "AWAITING_REVIEW").await;
    let path = format!("/api/tickets/{}/promote", ticket["id"]);
    let (status, answer) = call(world, "POST", &path, &json!({})).await;
    assert_eq!(status, 200, "{answer}");
    world.wait_for(number, "BLOCKED").await;
    open_approval(world).await
}

async fn answer_approval(world: &World, approval: &Value, answer: &Value) {
    let path = format!("/api/interventions/{}/answer", approval["id"]);
    let (status, answered) = call(world, "POST", &path, answer).await;
    assert_eq!(status, 200, "{answered}");
}

/// The upstream pull request, from the fork branch, fixing the issue, with
/// the fork one closed. Gives back its number.
async fn opened_upstream(world: &World, number: u64, fork_pr: u64, body: &str) -> u64 {
    world
        .until("the upstream pull request opens", |w| {
            w.hub.pulls("me/app").len() == 1
        })
        .await;
    world
        .until("the fork pull request closes", |w| {
            !w.hub.item("bot/app", fork_pr).unwrap().open
        })
        .await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    let pulls = world.hub.pulls("me/app");
    let pr = pulls[0].pr.clone().unwrap();
    assert_eq!(pr.head_repo, "bot/app");
    assert_eq!(pr.head_ref, ticket["branch"].as_str().unwrap());
    let opened = &pulls[0].body;
    assert!(
        opened.starts_with(&format!("{body}\n\nFixes #{number}")),
        "{opened}"
    );
    assert_eq!(ticket["pr_number"], pulls[0].number);
    pulls[0].number
}

/// The issue links the upstream pull request; its merge ends the ticket and
/// closes the issue, and promotion created no issue.
async fn merged_upstream(world: &World, number: u64, upstream: u64) {
    let item = world.hub.item("me/app", number).unwrap();
    let link = format!("Amaru opened me/app#{upstream} for this issue.");
    let linked = bot_comments(&item).filter(|c| c.contains(&link)).count();
    assert_eq!(linked, 1, "{:#?}", item.comments);
    world.hub.merge("me/app", upstream).await.unwrap();
    world.wait_for(number, "DONE").await;
    assert!(!world.hub.item("me/app", number).unwrap().open);
    let after = world.hub.item("me/app", upstream + 1);
    assert!(after.is_none(), "an item was created: {after:#?}");
    check_invariants(world);
}

/// Which list of the page, waiting for `you` or for `others`, shows
/// `ticket`, checked against the `waiting_on` of the list and of its page.
async fn listed_waiting_on(world: &World, ticket: &Value) -> Option<&'static str> {
    let mut found = None;
    for side in ["you", "others"] {
        let path = format!("/api/tickets?page=1&per_page=100&waiting_on={side}");
        let (status, page) = call(world, "GET", &path, &Value::Null).await;
        assert_eq!(status, 200, "{page}");
        let tickets = page["tickets"].as_array().unwrap();
        if let Some(t) = tickets.iter().find(|t| t["id"] == ticket["id"]) {
            assert_eq!(found, None, "listed on both sides: {page}");
            assert_eq!(t["waiting_on"], side, "{t}");
            found = Some(side);
        }
    }
    let path = format!("/api/tickets/{}", ticket["id"]);
    let (_, page) = call(world, "GET", &path, &Value::Null).await;
    assert_eq!(page["waiting_on"], json!(found), "{page}");
    found
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn promotes_an_upstream_issue_after_approval() {
    let mut world = World::new(&PROMOTE).await;
    let body = "Adds the feature the issue asks for.";
    world.scenario(&contributor_turns(&[draft(body)]));
    let (number, ticket) = world.issue_to_pull_request().await;
    let fork_pr = opened_inside_the_fork(&world, number, &ticket);
    // Its pull request is inside the fork: the user reviews it.
    world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(listed_waiting_on(&world, &ticket).await, Some("you"));
    let approval = promote(&world, number, &ticket).await;
    // The drafts wait for the user's approval.
    assert_eq!(listed_waiting_on(&world, &ticket).await, Some("you"));
    assert_eq!(
        approval["request"]["shown"]["prepare_upstream.pr_body"],
        body
    );
    assert!(
        world.hub.pulls("me/app").is_empty(),
        "nothing before the approval"
    );
    answer_approval(&world, &approval, &json!({"approved": true})).await;
    let upstream = opened_upstream(&world, number, fork_pr, body).await;
    // Upstream, the project's reviewers (`review.by: others`) have it.
    assert_eq!(listed_waiting_on(&world, &ticket).await, Some("others"));
    merged_upstream(&world, number, upstream).await;
    assert_eq!(listed_waiting_on(&world, &ticket).await, None);
    check_invariants(&world);
}

/// "Work on the fork first" switched on from the page while the ticket waits
/// for its dependency: once it starts, its pull request opens inside the
/// fork, and from then on the switch is refused.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_ticket_switched_to_the_fork_before_it_starts_works_there() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&contributor_turns(&[]));
    let blocker = issue("Lay the groundwork", &[]);
    let blocker = world.hub.open_issue("me/app", blocker).unwrap();
    // Claimed by hand: the intake leaves an issue whose dependency has no
    // pull request alone.
    let mut wanted = issue("Add a feature", &[]);
    wanted.body = format!("Depends on #{blocker}");
    let number = world.hub.open_issue("me/app", wanted).unwrap();
    world.start();
    claimed(&world, &format!("me/app#{number}"), "").await;
    let ticket = world.wait_for(number, "WAITING").await;
    assert_eq!(ticket["fork_first"], false, "{ticket}");
    assert!(ticket["fork_first_refusal"].is_null(), "{ticket}");
    let path = format!("/api/tickets/{}/fork-first", ticket["id"]);
    let on = json!({ "fork_first": true });
    let (status, answer) = call(&world, "POST", &path, &on).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["push_to"], "bot/app", "{answer}");
    world.hub.close("me/app", blocker).unwrap();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_inside_the_fork(&world, number, &ticket);
    assert!(ticket["promote_refusal"].is_null(), "{ticket}");
    let off = json!({ "fork_first": false });
    let (status, refused) = call(&world, "POST", &path, &off).await;
    assert_eq!(status, 422, "{refused}");
    check_invariants(&world);
}

/// Reject the drafts with a comment: the agent reads it, and its rework
/// lands on the fork branch.
async fn reject_to_the_fork(world: &World, number: u64, ticket: &Value, approval: &Value) {
    let no = json!({"approved": false, "comment": "Mention the migration"});
    answer_approval(world, approval, &no).await;
    world
        .until("the agent reads why", |w| {
            w.turns().iter().any(|t| {
                t["kind"] == "guidance"
                    && t["prompt"]
                        .as_str()
                        .unwrap()
                        .contains("Mention the migration")
            })
        })
        .await;
    world.wait_for(number, "AWAITING_REVIEW").await;
    let fork = world.hub.repo_path("bot/app");
    let branch = format!("{}:migration.txt", ticket["branch"].as_str().unwrap());
    let rework = git(&fork, &["show", &branch]).await;
    assert_eq!(rework, "up", "the rework is on the fork");
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_rejected_promotion_goes_back_to_the_fork() {
    let mut world = World::new(&PROMOTE).await;
    let body = "Adds the feature, with the migration.";
    let rework = json!({ "when": "guidance", "files": { "migration.txt": "up\n" } });
    world.scenario(&contributor_turns(&[
        draft("First draft."),
        rework,
        draft(body),
    ]));
    let (number, ticket) = world.issue_to_pull_request().await;
    let fork_pr = opened_inside_the_fork(&world, number, &ticket);
    let approval = promote(&world, number, &ticket).await;
    reject_to_the_fork(&world, number, &ticket, &approval).await;
    assert!(world.hub.pulls("me/app").is_empty());
    let approval = promote(&world, number, &ticket).await;
    answer_approval(&world, &approval, &json!({"approved": true})).await;
    let upstream = opened_upstream(&world, number, fork_pr, body).await;
    merged_upstream(&world, number, upstream).await;
}

/// Every request that closes fork pull request `pr` fails, `times` times.
fn fail_fork_close(world: &World, pr: u64, times: u32) {
    world.hub.fail(Fault {
        method: "PATCH".into(),
        path: format!("/repos/bot/app/pulls/{pr}"),
        status: 502,
        after: false,
        times,
    });
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn promotes_once_after_a_crash_during_promote() {
    let mut world = World::new(&PROMOTE).await;
    let body = "Adds the feature the issue asks for.";
    world.scenario(&contributor_turns(&[draft(body)]));
    let (number, ticket) = world.issue_to_pull_request().await;
    let fork_pr = opened_inside_the_fork(&world, number, &ticket);
    let approval = promote(&world, number, &ticket).await;
    // The daemon dies with the upstream pull request open and the fork one
    // not closed yet.
    fail_fork_close(&world, fork_pr, 1000);
    answer_approval(&world, &approval, &json!({"approved": true})).await;
    world
        .until("the upstream pull request opens", |w| {
            w.hub.pulls("me/app").len() == 1
        })
        .await;
    world.kill().await;
    world.hub.clear_faults();
    world.start();
    let upstream = opened_upstream(&world, number, fork_pr, body).await;
    assert_eq!(
        world.hub.pulls("me/app").len(),
        1,
        "one upstream pull request"
    );
    merged_upstream(&world, number, upstream).await;
}

const FORK_ISSUES: Setup = Setup {
    intake: "{labels: [amaru], fork_issues: true}",
    ..DEFAULT
};
const FORK: &str = "fork:bot/app";

/// The step turn that drafts the upstream issue and pull request.
fn draft_issue(pr_body: &str, title: &str) -> Value {
    let outputs = json!({ "pr_body": pr_body, "upstream_title": title,
                          "upstream_body": format!("{title}: what the work found.") });
    let result = json!({ "contract": 2, "outcome": "completed", "summary": "Drafted",
                         "outputs": outputs });
    json!({ "when": "step", "result": result })
}

/// The bot's fork `bot/app`, with its issues turned on, as a person sets it
/// up to take tickets from it.
async fn fork_with_issues(world: &World) {
    world.hub.fork("me/app", "bot").await.unwrap();
    world.hub.enable_issues("bot/app").unwrap();
}

/// Open a labelled issue on the fork.
fn fork_issue(world: &World, title: &str) -> u64 {
    let opened = world.hub.open_issue("bot/app", issue(title, &["amaru"]));
    opened.unwrap()
}

/// Press Promote on a fork ticket, and give back the approval of the drafts.
async fn promote_fork(world: &World, number: u64) -> Value {
    let ticket = world
        .wait_for_kind(Some(FORK), number, "AWAITING_REVIEW")
        .await;
    let path = format!("/api/tickets/{}/promote", ticket["id"]);
    let (status, answer) = call(world, "POST", &path, &json!({})).await;
    assert_eq!(status, 200, "{answer}");
    world.wait_for_kind(Some(FORK), number, "BLOCKED").await;
    open_approval(world).await
}

/// The pull request inside the fork for fork issue `number`: it refers to the
/// fork issue without closing it. Gives back its number.
fn fork_pull_request(world: &World, number: u64, ticket: &Value) -> u64 {
    let branch = ticket["branch"].as_str().unwrap();
    assert!(
        branch.starts_with(&format!("amaru/fork-{number}-")),
        "{branch}"
    );
    let pulls = world.hub.pulls("bot/app");
    let pull = pulls
        .iter()
        .find(|p| p.pr.as_ref().unwrap().head_ref == branch);
    let pull = pull.unwrap_or_else(|| panic!("no fork pull request: {pulls:#?}"));
    assert!(
        pull.body.starts_with(&format!("Refs bot/app#{number}\n")),
        "{}",
        pull.body
    );
    assert_eq!(ticket["pr_number"], pull.number);
    pull.number
}

/// The upstream issue promotion opened for fork issue `number`, from the
/// agent's draft and with the marker that finds it again.
fn upstream_issue_of(world: &World, number: u64, title: &str) -> u64 {
    let marker = format!("<!-- amaru:promoted-from bot/app#{number} -->");
    let item = (1..=20)
        .filter_map(|n| world.hub.item("me/app", n))
        .find(|i| i.pr.is_none() && i.body.contains(&marker));
    let item = item.unwrap_or_else(|| panic!("no upstream issue for bot/app#{number}"));
    assert_eq!(item.title, title);
    assert!(
        item.body
            .starts_with(&format!("{title}: what the work found.")),
        "{}",
        item.body
    );
    item.number
}

/// The upstream pull request from the fork branch, fixing `issue`.
async fn upstream_pull_of(world: &World, branch: &str, body: &str, issue: u64) -> u64 {
    world
        .until("the upstream pull request opens", |w| {
            let pulls = w.hub.pulls("me/app");
            pulls
                .iter()
                .any(|p| p.pr.as_ref().unwrap().head_ref == branch)
        })
        .await;
    let pulls = world.hub.pulls("me/app");
    let pull = pulls
        .iter()
        .find(|p| p.pr.as_ref().unwrap().head_ref == branch)
        .unwrap();
    assert_eq!(pull.pr.as_ref().unwrap().head_repo, "bot/app");
    let opens = format!("{body}\n\nFixes #{issue}");
    assert!(pull.body.starts_with(&opens), "{}", pull.body);
    pull.number
}

/// The bot's comments on fork issue `number`.
fn fork_comments(world: &World, number: u64) -> Vec<String> {
    let item = world.hub.item("bot/app", number).unwrap();
    bot_comments(&item).map(str::to_owned).collect()
}

/// Merging the upstream pull request ends the fork ticket: the fork issue is
/// closed with a link, the upstream issue by the pull request.
async fn merged_fork_issue(world: &World, number: u64, issue: u64, upstream: u64) {
    world.hub.merge("me/app", upstream).await.unwrap();
    world.wait_for_kind(Some(FORK), number, "DONE").await;
    world
        .until("the fork issue closes", |w| {
            !w.hub.item("bot/app", number).unwrap().open
        })
        .await;
    let merged = format!("Merged upstream in me/app#{upstream}.");
    assert!(fork_comments(world, number).contains(&merged));
    assert!(!world.hub.item("me/app", issue).unwrap().open);
    let comments = fork_comments(world, number);
    let mut once = comments.clone();
    once.sort();
    once.dedup();
    assert_eq!(once.len(), comments.len(), "{comments:#?}");
    check_invariants(world);
}

/// Wait until the ticket for fork issue `number` is in `state`.
async fn fork_ticket(world: &World, number: u64, state: &str) -> Value {
    world.wait_for_kind(Some(FORK), number, state).await
}

/// Press Promote on fork issue `number`'s ticket and approve the drafts.
async fn promote_and_approve(world: &World, number: u64) -> Value {
    let approval = promote_fork(world, number).await;
    answer_approval(world, &approval, &json!({"approved": true})).await;
    approval
}

/// A project that takes its fork's issues, with the scripted `turns`, and
/// fork issue "Add a feature" open: the world and the issue's number.
async fn fork_issue_world(turns: &[Value]) -> (World, u64) {
    let world = World::new(&FORK_ISSUES).await;
    fork_with_issues(&world).await;
    world.scenario(&contributor_turns(turns));
    let number = fork_issue(&world, "Add a feature");
    (world, number)
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn promotes_a_fork_issue_upstream() {
    let body = "Adds the feature.";
    let (mut world, number) = fork_issue_world(&[draft_issue(body, "Add the feature")]).await;
    world.start();
    let ticket = fork_ticket(&world, number, "AWAITING_REVIEW").await;
    let fork_pr = fork_pull_request(&world, number, &ticket);
    assert!(world.hub.pulls("me/app").is_empty(), "nothing upstream yet");
    let approval = promote_and_approve(&world, number).await;
    let shown = &approval["request"]["shown"]["prepare_upstream.upstream_title"];
    assert_eq!(shown, "Add the feature");
    let branch = ticket["branch"].as_str().unwrap();
    let upstream = upstream_pull_of(&world, branch, body, 1).await;
    let issue = upstream_issue_of(&world, number, "Add the feature");
    world
        .until("the fork pull request closes", |w| {
            !w.hub.item("bot/app", fork_pr).unwrap().open
        })
        .await;
    let told = format!("Amaru promoted this work upstream: me/app#{issue} and me/app#{upstream}.");
    world
        .until("the fork issue links the upstream work", |w| {
            fork_comments(w, number).contains(&told)
        })
        .await;
    merged_fork_issue(&world, number, issue, upstream).await;
}

/// How many times the bot said it opened a pull request on `repo`'s `number`.
fn opened_notes(world: &World, repo: &str, number: u64) -> usize {
    let item = world.hub.item(repo, number).unwrap();
    let notes = bot_comments(&item).filter(|c| c.starts_with("Amaru opened"));
    notes.count()
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn fork_and_upstream_issues_with_the_same_number() {
    let (mut world, fork) = fork_issue_world(&[]).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let upstream = world.hub.open_issue("me/app", labelled).unwrap();
    assert_eq!(upstream, fork, "the same number in both");
    world.start();
    let from_fork = fork_ticket(&world, fork, "AWAITING_REVIEW").await;
    let own = world
        .wait_for_kind(Some("github"), fork, "AWAITING_REVIEW")
        .await;
    assert_ne!(from_fork["id"], own["id"]);
    // The fork issue's pull request is inside the fork, the upstream issue's
    // upstream, each on its own branch.
    fork_pull_request(&world, fork, &from_fork);
    let pulls = world.hub.pulls("me/app");
    assert_eq!(pulls.len(), 1, "{pulls:#?}");
    let head = &pulls[0].pr.as_ref().unwrap().head_ref;
    assert_eq!(head, own["branch"].as_str().unwrap());
    let body = &pulls[0].body;
    assert!(body.starts_with(&format!("Closes #{fork}")), "{body}");
    assert_eq!(world.hub.pulls("bot/app").len(), 1);
    // Each issue was told on its own repository.
    let notes = (
        opened_notes(&world, "me/app", fork),
        opened_notes(&world, "bot/app", fork),
    );
    assert_eq!(notes, (1, 1));
    check_invariants(&world);
}

/// A project that takes its fork's issues, with three open there, the third
/// depending on the other two; the agent adds a file of its own for each.
async fn three_fork_issues() -> (World, [u64; 3]) {
    let world = World::new(&FORK_ISSUES).await;
    fork_with_issues(&world).await;
    let step =
        |file: &str| json!({ "when": "step", "files": { file: "new\n", "feature.txt": "done\n" } });
    let turns = ["one.txt", "two.txt", "three.txt"].map(step);
    world.scenario(&json!({ "turns": turns }));
    let first = fork_issue(&world, "Add one");
    let second = fork_issue(&world, "Add two");
    let third = Item {
        body: format!("Depends on #{first}\nDepends on #{second}"),
        ..issue("Add three", &["amaru"])
    };
    let third = world.hub.open_issue("bot/app", third).unwrap();
    (world, [first, second, third])
}

/// Three fork issues, the third depending on the other two: its pull request
/// inside the fork targets an integration branch in the fork, a push to a
/// parent reaches it, and nothing of it shows upstream.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_fork_ticket_stacks_on_two_fork_issues() {
    let (mut world, [first, second, third]) = three_fork_issues().await;
    world.start();
    let parent = fork_ticket(&world, first, "AWAITING_REVIEW").await;
    let ticket = fork_ticket(&world, third, "AWAITING_REVIEW").await;
    assert_eq!(ticket["stacked_on"], json!([first, second]), "{ticket:#?}");
    let branch = ticket["branch"].as_str().unwrap();
    let integration = format!("{branch}-base");
    let pr = fork_pull_request(&world, third, &ticket);
    let pull = world.hub.item("bot/app", pr).unwrap().pr.unwrap();
    assert_eq!(pull.base, integration);
    let fork = world.hub.repo_path("bot/app");
    let range = format!("{integration}...{branch}");
    let diff = git(&fork, &["diff", "--name-only", &range]).await;
    assert_eq!(diff, "three.txt", "its own change only");

    let parent = parent["branch"].as_str().unwrap();
    let pushed = world.hub.push("bot/app", parent, &[("more.txt", "more\n")]);
    let pushed = pushed.await.unwrap();
    assert!(until_contains(&world, "bot/app", branch, &pushed).await);
    fork_ticket(&world, third, "AWAITING_REVIEW").await;
    assert!(world.hub.pulls("me/app").is_empty(), "nothing upstream");
    check_invariants(&world);
}

/// GitHub opens the upstream issue but the answer is lost, and the daemon
/// dies before it could save anything; it starts again.
async fn crash_while_opening_the_upstream_issue(world: &mut World, number: u64) {
    let approval = promote_fork(world, number).await;
    world.hub.fail(Fault {
        method: "POST".into(),
        path: "/repos/me/app/issues".into(),
        status: 502,
        after: true,
        times: 1,
    });
    answer_approval(world, &approval, &json!({"approved": true})).await;
    world
        .until("the upstream issue opens", |w| {
            w.hub.item("me/app", 1).is_some()
        })
        .await;
    world.kill().await;
    world.hub.clear_faults();
    world.start();
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn promotes_one_issue_after_a_crash_during_promote() {
    let body = "Adds the feature.";
    let (mut world, number) = fork_issue_world(&[draft_issue(body, "Add the feature")]).await;
    world.start();
    let ticket = fork_ticket(&world, number, "AWAITING_REVIEW").await;
    crash_while_opening_the_upstream_issue(&mut world, number).await;
    let branch = ticket["branch"].as_str().unwrap();
    let upstream = upstream_pull_of(&world, branch, body, 1).await;
    let issue = upstream_issue_of(&world, number, "Add the feature");
    assert_eq!(issue, 1);
    let items = (1..=upstream).filter_map(|n| world.hub.item("me/app", n));
    let issues = items.filter(|i| i.pr.is_none()).count();
    assert_eq!(issues, 1, "one upstream issue");
    merged_fork_issue(&world, number, issue, upstream).await;
}

/// The commits and files an upstream pull request from fork branch `branch`
/// adds to upstream's `main`.
async fn upstream_change(world: &World, branch: &str) -> (String, String) {
    let scratch = world.root().join("scratch");
    let upstream = world.hub.repo_path("me/app").display().to_string();
    let fork = world.hub.repo_path("bot/app").display().to_string();
    git(world.root(), &["clone", "-q", &upstream, "scratch"]).await;
    git(&scratch, &["fetch", "-q", &fork, branch]).await;
    let count = ["rev-list", "--count", "origin/main..FETCH_HEAD"];
    let commits = git(&scratch, &count).await;
    let names = ["diff", "--name-only", "origin/main...FETCH_HEAD"];
    let files = git(&scratch, &names).await;
    (commits, files)
}

/// Fork issue "Extend the feature", which depends on the fork issue `parent`,
/// and both tickets in review: the child's number, and both tickets.
async fn stacked_fork_tickets(world: &mut World, parent: u64) -> (u64, Value, Value) {
    let mut extend = issue("Extend the feature", &["amaru"]);
    extend.body = format!("Depends on #{parent}");
    let child = world.hub.open_issue("bot/app", extend).unwrap();
    world.start();
    let first = fork_ticket(world, parent, "AWAITING_REVIEW").await;
    let second = fork_ticket(world, child, "AWAITING_REVIEW").await;
    let child_pr = fork_pull_request(world, child, &second);
    let item = world.hub.item("bot/app", child_pr).unwrap();
    let base = item.pr.unwrap().base;
    assert_eq!(
        base,
        first["branch"].as_str().unwrap(),
        "on the parent's branch"
    );
    (child, first, second)
}

/// Promote is refused for `ticket` while its parent is not done.
async fn promote_refused(world: &World, ticket: &Value) {
    let path = format!("/api/tickets/{}/promote", ticket["id"]);
    let (status, refused) = call(world, "POST", &path, &json!({})).await;
    assert_ne!(status, 200, "{refused}");
    let said = refused.to_string();
    assert!(said.contains("promote it once that one is done"), "{said}");
}

/// Fork issue #2 depends on fork issue #1: its pull request inside the fork
/// targets #1's branch, and it cannot be promoted before #1 is done. Once #1
/// merged upstream, it goes upstream on `main` with only its own commit.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_stacked_fork_ticket_promotes_after_its_parent_merges() {
    let child_work = json!({ "when": "step", "files": { "child.txt": "child\n" } });
    let first_draft = draft_issue("Adds the feature.", "Add the feature");
    let second_draft = draft_issue("Extends it.", "Extend the feature");
    let (mut world, parent) = fork_issue_world(&[child_work, first_draft, second_draft]).await;
    let (child, first, second) = stacked_fork_tickets(&mut world, parent).await;
    promote_refused(&world, &second).await;
    // The parent goes upstream and merges.
    promote_and_approve(&world, parent).await;
    let branch = first["branch"].as_str().unwrap();
    let upstream = upstream_pull_of(&world, branch, "Adds the feature.", 1).await;
    let issue = upstream_issue_of(&world, parent, "Add the feature");
    merged_fork_issue(&world, parent, issue, upstream).await;
    // Then the child, onto `main` with its own commit only.
    promote_and_approve(&world, child).await;
    let branch = second["branch"].as_str().unwrap();
    let upstream = upstream_pull_of(&world, branch, "Extends it.", upstream + 1).await;
    let pull = world.hub.item("me/app", upstream).unwrap();
    assert_eq!(pull.pr.unwrap().base, "main");
    let (commits, files) = upstream_change(&world, branch).await;
    assert_eq!((commits.as_str(), files.as_str()), ("1", "child.txt"));
    let issue = upstream_issue_of(&world, child, "Extend the feature");
    merged_fork_issue(&world, child, issue, upstream).await;
}

// --- Remote host scenarios ---

/// Hosts take every ticket: the daemon's machine works on none of its own
/// (`max_parallel: 0`), so a scenario does not race the host's first poll
/// — without it the daemon claims and starts the ticket here before the
/// host has said hello.
const HOST_SETUP: Setup = Setup {
    hosts: true,
    daemon: "max_parallel: 0\n",
    ..DEFAULT
};

/// Wait for the daemon's /api/hosts to show `name` as online.
async fn wait_host_online(world: &World, name: &str) {
    for _ in 0..120 {
        let url = format!("http://127.0.0.1:{}/api/hosts", world.port);
        let out = Command::new("curl")
            .args(["-sS", "--noproxy", "*", "--max-time", "2", &url])
            .output()
            .await
            .unwrap();
        let hosts: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        if let Some(arr) = hosts.as_array() {
            let found = arr.iter().any(|h| h["name"] == name && h["online"] == true);
            if found {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!(
        "host {name} never came online\n--- daemon log ---\n{}",
        world.log()
    );
}

/// The server has no worktrees and the host has a worktree under its root.
fn assert_work_on_host(world: &World, host: &str, ticket: &Value) {
    let server_worktrees = world.root().join("state/repos/me/app/worktrees");
    assert!(
        !server_worktrees.exists(),
        "the server should not have worktrees"
    );
    let host_root = world.root().join(format!("host-{host}"));
    assert!(host_root.join("repos").exists(), "the host has repos");
    let wt = ticket["worktree"]
        .as_str()
        .unwrap_or_else(|| panic!("ticket has no worktree: {ticket:#?}"));
    let wt = std::fs::canonicalize(wt).unwrap_or_else(|_| PathBuf::from(wt));
    let root = std::fs::canonicalize(&host_root).unwrap_or(host_root);
    assert!(
        wt.starts_with(&root),
        "worktree {wt:?} is not under the host root {root:?}"
    );
    assert!(wt.exists(), "worktree directory {wt:?} does not exist");
}

/// Scenario 1: an issue becomes a PR, a review is answered, and the PR is
/// merged. The server never creates a worktree and the host does.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_host_takes_an_issue_to_a_merged_pull_request() {
    let mut world = World::new(&HOST_SETUP).await;
    let docs = json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } });
    world.scenario(&json!({ "turns": [docs] }));
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    world.start_host("mac1").await;
    wait_host_online(&world, "mac1").await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(ticket["host"], "mac1");
    assert_work_on_host(&world, "mac1", &ticket);
    let review = Comment {
        state: Some("CHANGES_REQUESTED".to_owned()),
        ..by("me", "Please add documentation")
    };
    world.hub.add_review("me/app", pr, review).unwrap();
    world.answered(pr).await;
    let before = world.wait_for(number, "AWAITING_REVIEW").await;
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(number, "DONE").await;
    assert_worktree_gone(&world, &before).await;
    check_invariants(&world);
}

/// The parents of a ticket on a host conflict: they are merged there, by an
/// agent turn on the host, and the integration branch reaches GitHub through
/// the server, since the host has no token.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_host_merges_conflicting_parents_into_an_integration_branch() {
    let setup = Setup {
        fork: "",
        ..HOST_SETUP
    };
    let mut world = World::new(&setup).await;
    world.hub.grant("me/app", "bot").unwrap();
    let issues = two_clashing_parents_and_a_child(&world);
    world.start();
    world.start_host("mac1").await;
    wait_host_online(&world, "mac1").await;
    merges_conflicting_parents_once(&world, issues).await;
    let ticket = world.wait_for(issues[2], "AWAITING_REVIEW").await;
    assert_eq!(ticket["host"], "mac1");
    assert_work_on_host(&world, "mac1", &ticket);
    let merges = world.root().join("host-mac1/repos/me/app/merges");
    let left = std::fs::read_dir(&merges).map_or(0, Iterator::count);
    assert_eq!(left, 0, "a merge worktree is left on the host");
}

async fn assert_worktree_gone(world: &World, before: &Value) {
    let log = world.log();
    assert!(
        !log.contains("cannot remove the worktree"),
        "removal error in log"
    );
    if let Some(wt) = before["worktree"].as_str() {
        let wt = PathBuf::from(wt);
        for _ in 0..40 {
            if !wt.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        assert!(!wt.exists(), "worktree directory should be gone: {wt:?}");
    }
}

/// Scenario 2: two hosts and two issues. Each ticket is assigned to a
/// different host and both reach a pull request.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn two_hosts_work_two_issues_at_the_same_time() {
    let mut world = World::new(&HOST_SETUP).await;
    let n1 = world
        .hub
        .open_issue("me/app", issue("Feature one", &["amaru"]))
        .unwrap();
    let n2 = world
        .hub
        .open_issue("me/app", issue("Feature two", &["amaru"]))
        .unwrap();
    world.start();
    world.start_host("mac1").await;
    world.start_host("mac2").await;
    wait_host_online(&world, "mac1").await;
    wait_host_online(&world, "mac2").await;
    // Both tickets get assigned and reach a pull request.
    let (t1, t2) = tokio::join!(
        world.wait_for(n1, "AWAITING_REVIEW"),
        world.wait_for(n2, "AWAITING_REVIEW"),
    );
    assert_ne!(t1["host"], t2["host"], "each ticket on its own host");
    assert_eq!(world.hub.pulls("me/app").len(), 2);
    check_invariants(&world);
}

/// The path of `ticket`'s worktree as the Disk page lists it on `host`,
/// with the host available and its free space known.
async fn listed_on_host(world: &World, host: &str, ticket: &Value) -> String {
    let page = world.api_get("/api/worktrees", &[]).await;
    let worktrees = page["worktrees"].as_array().unwrap();
    let entry = (worktrees.iter())
        .find(|w| w["host"] == host && w["ticket"] == ticket["id"])
        .unwrap_or_else(|| panic!("the host's worktree is not listed: {page:#}"));
    assert_eq!(entry["usage"], "active");
    assert!(
        worktrees.iter().all(|w| w["host"] == host),
        "the server has no worktree: {page:#}"
    );
    assert_eq!(page["hosts"][0]["name"], host);
    assert_eq!(page["hosts"][0]["available"], true);
    assert!(page["hosts"][0]["disk"]["free_bytes"].as_u64().unwrap() > 0);
    entry["path"].as_str().unwrap().to_owned()
}

/// Scenario: the Disk page lists the worktree of a ticket on a host, with
/// its size measured on the host and the host's free space.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_hosts_worktree_shows_on_the_disk_page_with_a_size() {
    let mut world = World::new(&HOST_SETUP).await;
    let big = "x".repeat(20_000);
    let files = json!({ "feature.txt": "feature\n", "big.txt": big });
    let turn = json!({ "when": "implement", "files": files });
    world.scenario(&json!({ "turns": [turn] }));
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    world.start_host("mac1").await;
    wait_host_online(&world, "mac1").await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(ticket["host"], "mac1");

    let path = listed_on_host(&world, "mac1", &ticket).await;
    let query = [("path", path.as_str()), ("host", "mac1")];
    let size = world.api_get("/api/worktrees/size", &query).await;
    assert_eq!(size["host"], "mac1", "{size:#}");
    assert!(size["bytes"].as_u64().unwrap() >= 20_000, "{size:#}");

    let pr = opened_from_the_fork(&world, number, &ticket).await;
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(number, "DONE").await;
    assert_worktree_gone(&world, &ticket).await;
    assert!(
        !world.log().contains("(0 B)"),
        "a size logged as 0 B:\n{}",
        world.log()
    );
    check_invariants(&world);
}

fn assert_not_blocked(ticket: &Value) {
    let state = ticket["state"].as_str().unwrap_or("");
    assert_ne!(state, "BLOCKED", "ticket is blocked: {ticket:#?}");
}

async fn signal(child: &Child, sig: &str) {
    let pid = child.id().unwrap().to_string();
    Command::new("kill")
        .args([&format!("-{sig}"), &pid])
        .status()
        .await
        .unwrap();
}

/// Scenario 3: pause a host with SIGSTOP for 30 s (longer than a poll
/// cycle) during the implement turn, then resume with SIGCONT. The same
/// turn finishes: exactly one implement turn, no WAITING_FOR_HOST.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_paused_host_resumes_and_finishes() {
    let mut world = World::new(&HOST_SETUP).await;
    world.scenario(&json!({ "turns": [{"when":"implement","stall": 60}] }));
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    world.start_host("mac1").await;
    wait_host_online(&world, "mac1").await;
    world.wait_for(number, "IMPLEMENTING").await;
    signal(&world.hosts[0], "STOP").await;
    tokio::time::sleep(Duration::from_secs(30)).await;
    signal(&world.hosts[0], "CONT").await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_not_blocked(&ticket);
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement"]);
    assert!(!world.log().contains("WAITING_FOR_HOST"));
    check_invariants(&world);
}

/// Scenario 4: stop the host with SIGTERM during the implement turn and
/// start a new one. SIGTERM (not SIGKILL) is used so the host can kill
/// the agent; a SIGKILL would leave the agent running in the worktree.
/// The .instance file makes the new host take over at once.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_stopped_host_is_replaced_and_the_ticket_goes_on() {
    let mut world = World::new(&HOST_SETUP).await;
    world.scenario(&json!({ "turns": [{"when":"implement","stall": 60}] }));
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    world.start_host("mac1").await;
    wait_host_online(&world, "mac1").await;
    world.wait_for(number, "IMPLEMENTING").await;
    world
        .until("the agent stalls", |w| !w.turns().is_empty())
        .await;
    // SIGTERM lets the host kill its agent cleanly.
    signal(&world.hosts[0], "TERM").await;
    world.hosts.remove(0);
    let start = std::time::Instant::now();
    world.start_host("mac1").await;
    wait_host_online(&world, "mac1").await;
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "the restart took {:?}; .instance should make it instant",
        start.elapsed()
    );
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_not_blocked(&ticket);
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement", "implement"]);
    check_invariants(&world);
}

/// Scenario 5: the daemon starts with hosts enabled and no slot of its own
/// (`max_parallel: 0`, from `HOST_SETUP`), so it is an orchestrator. No
/// work is claimed until a host joins.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn no_work_is_claimed_until_a_host_joins() {
    let mut world = World::new(&HOST_SETUP).await;
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    // No host yet — no ticket is claimed.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        world.tickets().await.is_empty(),
        "no ticket should exist without a host"
    );
    // Now start a host: the ticket is claimed and runs.
    world.start_host("mac1").await;
    wait_host_online(&world, "mac1").await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_not_blocked(&ticket);
    opened_from_the_fork(&world, number, &ticket).await;
    check_invariants(&world);
}

async fn send_guidance(world: &World, id: &Value, text: &str) {
    let status = api(
        world,
        "POST",
        &format!("/api/tickets/{id}/guide"),
        &json!({ "text": text }),
    )
    .await;
    assert!((200..300).contains(&status), "guide returned {status}");
}

/// Whether a process exists: `kill -0` succeeds for a live process.
async fn pid_alive(pid: u64) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .await
        .is_ok_and(|s| s.success())
}

/// Scenario 6: guidance arrives while the implement turn stalls on the
/// host. The first agent is killed and a new turn carries the guidance.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn guidance_during_a_host_turn_restarts_the_agent() {
    let mut world = World::new(&HOST_SETUP).await;
    let stall = json!({"when":"implement","stall": 60});
    let guided = json!({"when":"guidance","files":{"feature.txt":"guided\n"}});
    world.scenario(&json!({ "turns": [stall, guided] }));
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    world.start_host("mac1").await;
    wait_host_online(&world, "mac1").await;
    world
        .until("the agent starts", |w| !w.turns().is_empty())
        .await;
    let ticket = world.wait_for(number, "IMPLEMENTING").await;
    let first_pid = world.turns()[0]["pid"].as_u64().unwrap();
    send_guidance(&world, &ticket["id"], "Please use the new API").await;
    world.until("two turns", |w| w.turns().len() >= 2).await;
    assert!(!pid_alive(first_pid).await, "first agent still alive");
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_not_blocked(&ticket);
    let turns = world.turns();
    let prompt = turns[1]["prompt"].as_str().unwrap_or("");
    assert!(
        prompt.contains("Please use the new API"),
        "guidance not in prompt"
    );
    check_invariants(&world);
}

/// Scenario 7: the host is killed, the daemon restarts, and the PR is merged.
/// The daemon does not know the host, but the ticket still ends as DONE.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_pr_merged_after_a_restart_without_the_host_ends_done() {
    let mut world = World::new(&HOST_SETUP).await;
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    world.start_host("mac1").await;
    wait_host_online(&world, "mac1").await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    // Kill the host, then restart the daemon without it.
    world.hosts[0].kill().await.ok();
    world.hosts.remove(0);
    world.kill().await;
    world.start();
    // Merge the PR: the daemon does not know mac1, but finishes the ticket.
    world.hub.merge("me/app", pr).await.unwrap();
    let done = world.wait_for(number, "DONE").await;
    assert_not_blocked(&done);
    // The worktree is on the host and cannot be removed: the daemon logs
    // the error and moves on. The ticket still ends as DONE.
    check_invariants(&world);
}

/// The plan written on the host is in the implement prompt and the PR body.
fn assert_plan_carried(world: &World, ticket: &Value) {
    let wt = ticket["worktree"].as_str().unwrap();
    let plan_on_host =
        std::fs::read_to_string(PathBuf::from(wt).join(".amaru/plan.md")).unwrap_or_default();
    assert!(
        plan_on_host.contains("Read the code"),
        "plan should be on the host: {plan_on_host}"
    );
    let turns = world.turns();
    let prompt = turns
        .iter()
        .find(|t| t["kind"] == "implement")
        .expect("should have an implement turn")["prompt"]
        .as_str()
        .unwrap_or_default();
    assert!(
        prompt.contains("## The plan"),
        "prompt lacks the plan section"
    );
    assert!(
        prompt.contains("Read the code"),
        "prompt lacks the plan text"
    );
}

/// A planned ticket runs on a host from plan to pull request: the triage
/// and plan turns run, the implement turn's prompt contains the plan text,
/// and the PR body says "Planned: yes".
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_host_ticket_that_plans_carries_the_plan_through() {
    let setup = Setup {
        hosts: true,
        daemon: "max_parallel: 0\n",
        project: "plan: adaptive\neffort:\n  triage: claude\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let plan_text = "## Steps\n\n1. Read the code\n2. Add the feature\n3. Test it";
    world.scenario(&json!({ "turns": [{ "when": "plan", "plan": plan_text }] }));
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    world.start_host("mac1").await;
    wait_host_online(&world, "mac1").await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(ticket["host"], "mac1");
    assert_work_on_host(&world, "mac1", &ticket);
    assert_plan_carried(&world, &ticket);

    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let pulls = world.hub.pulls("me/app");
    let body = &pulls.iter().find(|p| p.number == pr).unwrap().body;
    assert!(body.contains("Planned: yes"), "PR body: {body}");

    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(number, "DONE").await;
    check_invariants(&world);
}
