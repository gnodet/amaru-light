#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! `amaru serve` end to end: the real daemon, the real `gh` and `git`,
//! against simhub (a stand-in for GitHub) and simhub-agent (a scripted
//! agent CLI).
//!
//! These tests need `gh`, Git 2.38 or later and the simhub-agent binary, so
//! they are ignored by `cargo test`; run them with `make itest`.

use amaru_plugin::{
    manifest::digest,
    stand_in::{self, Act},
};
use serde_json::{Value, json};
use simhub::{Comment, Fault, Item, JiraIssue, Simhub};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
};

const BOT_TOKEN: &str = "bot-token-of-simhub";
/// The token of `amaru-review`, the daemon's reviewing account when a scenario
/// sets `review_token_env: AMARU_REVIEW_TOKEN`.
const REVIEW_TOKEN: &str = "review-token-of-simhub";
const JIRA_TOKEN: &str = "jira-token";

/// What the host may set that must not reach the daemon.
const UNSET: [&str; 20] = [
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "PI_CODING_AGENT_DIR",
    "KIMI_CODE_HOME",
    "GROK_HOME",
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
    check_timeout: &'static str,
    /// More of the project file; `{jira}` stands for simhub's Jira URL.
    project: &'static str,
    /// More of the project's `intake`, after its label.
    intake: &'static str,
    /// The daemon file's `guard` settings.
    guard: &'static str,
    /// The policy: `key: value` pairs.
    policy: &'static str,
    /// The daemon file declares the runtimes, the project and the policy, as
    /// before the database held them; else `amaru config apply` stores them.
    declared: bool,
    /// More of the runtime's entry, after its command.
    runtime: &'static str,
    /// `review.resolve_threads`: offer again a line comment left unanswered.
    resolve_threads: bool,
    /// More of the project's `review` settings, each after a comma, as
    /// `", max_rounds: 1"`.
    review: &'static str,
    /// `review.self`: the self-review mode (off | same_agent | other_agent |
    /// on | adaptive).
    review_self: &'static str,
    /// `review.quiet_period`: how long single comments wait for more.
    quiet_period: &'static str,
    /// More of the daemon file; `{wanaku}` stands for simhub's Wanaku URL.
    daemon: &'static str,
    /// Extra runtime entries, after the main one; `{bin}` stands for the
    /// simhub-agent path.
    extra_agents: &'static str,
    /// The project's fork; empty for a project the bot pushes to itself.
    fork: &'static str,
}

/// The daemon file of the host scenarios turns remote hosts on.
const HOSTS_ON: &str = "hosts: {enabled: true}\n";

impl Setup {
    /// Whether the daemon file turns remote hosts on, with `HOSTS_ON` or a
    /// `hosts` block that starts as it does and says more.
    fn hosts(&self) -> bool {
        self.daemon.contains(HOSTS_ON.trim_end_matches("}\n"))
    }
}

const DEFAULT: Setup = Setup {
    driver: "claude",
    check: "test -f feature.txt",
    check_timeout: "30m",
    project: "",
    intake: "",
    guard: "{}",
    policy: "poll_interval: 1s, bot_login: bot, guard_enabled: false",
    declared: false,
    runtime: "",
    resolve_threads: false,
    review: "",
    review_self: "off",
    quiet_period: "0",
    daemon: "",
    extra_agents: "",
    fork: "bot/app",
};

/// A running `amaru serve` that ends with this process, however that ends:
/// `kill_on_drop` does nothing for a process that is killed itself.
struct Daemon {
    /// Kills the daemon once its input closes. Only this process has the other
    /// end, which the system closes for it. Before `child`, so that it is
    /// dropped first and never kills by an id that is free again.
    _watcher: Child,
    child: Child,
}

impl Daemon {
    fn spawn(command: &mut Command) -> Self {
        let child = command.spawn().unwrap();
        let watcher = Command::new("sh")
            .args(["-c", "read -r _; kill -9 \"$1\"", "watcher"])
            .arg(child.id().unwrap().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Ctrl-C and a kill of the test's process group do not reach it.
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        Self {
            _watcher: watcher,
            child,
        }
    }
}

const HOST_TOKEN: &str = "test-host-token";

/// A running `amaru serve`, the simhub it talks to and the scripted agent.
struct World {
    dir: tempfile::TempDir,
    hub: Simhub,
    daemon: Option<Daemon>,
    /// The servers the daemon reaches without the proxy to simhub.
    direct: &'static str,
    hosts: Vec<Daemon>,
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
        hub.add_user("amaru-review", REVIEW_TOKEN);
        hub.add_user("jira-bot", JIRA_TOKEN);
        hub.create_repo("me/app", &[("README", "hi\n")])
            .await
            .unwrap();
        write_files(dir.path(), setup, &hub);
        Self {
            dir,
            hub,
            daemon: None,
            direct: "",
            hosts: Vec::new(),
            hosts_enabled: setup.hosts(),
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
        // A last line with no end yet is still being written.
        text.split_inclusive('\n')
            .filter(|l| l.ends_with('\n'))
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// `amaru` with the daemon file and `args`.
    fn amaru(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_amaru"));
        command
            // Relative, as people type it: the daemon runs git elsewhere.
            .args(["--config", "daemon.yaml"])
            .args(args)
            .current_dir(self.root())
            .stdin(Stdio::null())
            .kill_on_drop(true);
        isolate(&mut command, self.root(), &self.hub);
        command
    }

    fn start(&mut self) {
        let proxy = self.hub.proxy();
        self.start_through(&proxy);
    }

    /// Start the daemon with `proxy` as its way to simhub; the first time, store
    /// its settings before.
    fn start_through(&mut self, proxy: &str) {
        let settings = self.root().join("config.yaml");
        if settings.exists() {
            let mut apply = self.amaru(&["config", "apply", "config.yaml", "project.yaml"]);
            let out = apply.as_std_mut().output().unwrap();
            let error = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "config apply: {error}");
            std::fs::remove_file(settings).unwrap();
        }
        let log = std::fs::File::create(self.root().join("daemon.log")).unwrap();
        let mut command = self.amaru(&["serve"]);
        command.stdout(log.try_clone().unwrap()).stderr(log);
        command.envs([
            ("HTTP_PROXY", proxy),
            ("http_proxy", proxy),
            ("NO_PROXY", self.direct),
            ("no_proxy", self.direct),
        ]);
        if self.hosts_enabled {
            command.env("AMARU_HOST_TOKEN", HOST_TOKEN);
        }
        self.daemon = Some(Daemon::spawn(&mut command));
    }

    /// Start a remote host process and wait for it to connect.
    async fn start_host(&mut self, name: &str) {
        let host_root = self.root().join(format!("host-{name}"));
        std::fs::create_dir_all(&host_root).unwrap();
        let log_file = std::fs::File::create(self.root().join(format!("host-{name}.log"))).unwrap();
        let url = self.url("").await;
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
        self.hosts.push(Daemon::spawn(&mut command));
    }

    /// Stop the daemon at once, as a crash or a killed container would.
    async fn kill(&mut self) {
        for mut host in self.hosts.drain(..) {
            host.child.kill().await.ok();
        }
        let mut daemon = self.daemon.take().unwrap();
        daemon.child.kill().await.unwrap();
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
        let url = self.url(&format!("/api/tickets/{id}/retry")).await;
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

    /// Where the running daemon listens, `http://127.0.0.1:<port>`, or `None`
    /// before its log says so.
    fn address(&self) -> Option<String> {
        // Another daemon may have the port of one that was stopped.
        self.daemon.as_ref()?;
        let log = self.log();
        // A last line with no end yet is still being written.
        let mut lines = log.split_inclusive('\n').filter(|l| l.ends_with('\n'));
        let address = lines.find_map(|l| Some(l.split_once("web: http://")?.1.trim_end()))?;
        Some(format!("http://{address}"))
    }

    /// The URL of `path` on the daemon, once it listens.
    async fn url(&self, path: &str) -> String {
        self.until("the daemon listens", |w| w.address().is_some())
            .await;
        format!("{}{path}", self.address().unwrap())
    }

    /// Start a discussion through the web API; gives back its ticket.
    async fn start_discussion(&self, title: &str, topic: &str) -> Value {
        let body = json!({ "repo": "me/app", "title": title, "topic": topic });
        let (status, answer) = call(self, "POST", "/api/discussions", &body).await;
        assert_eq!(status, 201, "{answer}");
        answer["ticket"].clone()
    }

    /// Send a message to a discussion's agent, as the chat input does.
    async fn message(&self, id: &Value, text: &str) {
        let path = format!("/api/tickets/{id}/guide");
        let (status, answer) = call(self, "POST", &path, &json!({ "text": text })).await;
        assert!((200..300).contains(&status), "{status}: {answer}");
    }

    /// Resolve a discussion.
    async fn resolve(&self, id: &Value) {
        let path = format!("/api/tickets/{id}/resolve");
        let (status, answer) = call(self, "POST", &path, &Value::Null).await;
        assert_eq!(status, 200, "{answer}");
    }

    /// Wait until the ticket with `id` is in `state`.
    async fn wait_state(&self, id: &Value, state: &str) -> Value {
        for _ in 0..240 {
            let tickets = self.tickets().await;
            if let Some(t) = tickets.iter().find(|t| &t["id"] == id)
                && t["state"] == state
            {
                return t.clone();
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!(
            "ticket {id} never reached {state}\n--- agent turns ---\n{:#?}\n--- daemon log ---\n{}",
            self.turns(),
            self.log()
        );
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.root().join("daemon.log")).unwrap_or_default()
    }

    async fn tickets(&self) -> Vec<Value> {
        let Some(address) = self.address() else {
            return Vec::new();
        };
        let url = format!("{address}/api/tickets");
        let out = Command::new("curl")
            .args(["-sS", "--noproxy", "*", "--max-time", "5", &url])
            .output()
            .await
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or_default()
    }

    /// GET a page API with its query parameters URL-encoded.
    async fn api_get(&self, path: &str, query: &[(&str, &str)]) -> Value {
        let url = self.url(path).await;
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
        let what = format!("ticket {number} reaches {state}");
        self.ticket_where(number, &what, |t| t["state"] == state)
            .await
    }

    /// Wait until the ticket for item `number` of `kind` (any kind when
    /// `None`) is in `state`.
    async fn wait_for_kind(&self, kind: Option<&str>, number: u64, state: &str) -> Value {
        let what = format!("ticket {number} of kind {kind:?} reaches {state}");
        let found = |t: &Value| t["state"] == state && kind.is_none_or(|k| t["kind"] == k);
        self.ticket_where(number, &what, found).await
    }

    /// Wait until the ticket for issue `number` satisfies `done`, and return
    /// it; `what` names the wait when it never ends.
    async fn ticket_where(&self, number: u64, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..240 {
            let tickets = self.tickets().await;
            if let Some(t) = tickets.iter().find(|t| t["number"] == number && done(t)) {
                return t.clone();
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let tickets = self.tickets().await;
        panic!(
            "never: {what}: {tickets:#?}\n--- agent turns ---\n{:#?}\n--- daemon log ---\n{}\n--- simhub ---\n{:#?}",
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

/// simhub-agent, which `make itest` builds next to `amaru`.
fn agent_binary() -> PathBuf {
    let dir = Path::new(env!("CARGO_BIN_EXE_amaru")).parent().unwrap();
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
        // No machine that tests is there: the daemon's times must follow it.
        ("TZ", ":Asia/Kolkata"),
        ("GH_TOKEN", BOT_TOKEN),
        ("AMARU_REVIEW_TOKEN", REVIEW_TOKEN),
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

/// What a daemon file of an earlier release has besides its runtimes.
const DECLARED: &str =
    "poll_interval: 1s\nbot_login: bot\nguard: {enabled: false}\nprojects: [project.yaml]\n";

/// The daemon file, and unless it declares them, the runtimes and the policy
/// for `config apply`. The daemon picks a free port itself: a port chosen here
/// could go to another scenario before the daemon opens it.
fn write_daemon_files(root: &Path, setup: &Setup, hub: &Simhub) {
    let driver = setup.driver;
    let bin = agent_binary().display().to_string();
    let extra_agents = setup.extra_agents.replace("{bin}", &bin);
    let runtimes = format!(
        "  {driver}: {{driver: {driver}, command: \"{bin}\"{}}}\n{extra_agents}",
        setup.runtime
    );
    let bootstrap = format!(
        "state_dir: state\ngh: gh\ngithub_host: github.localhost\nweb: {{listen: \"127.0.0.1:0\"}}\n{}",
        setup.daemon.replace("{wanaku}", &hub.wanaku_url())
    );
    let daemon = if setup.declared {
        format!("{bootstrap}{DECLARED}agents:\n{runtimes}")
    } else {
        let settings = format!("runtimes:\n{runtimes}policy: {{{}}}\n", setup.policy);
        std::fs::write(root.join("config.yaml"), settings).unwrap();
        format!("{bootstrap}guard: {}\n", setup.guard)
    };
    std::fs::write(root.join("daemon.yaml"), daemon).unwrap();
}

fn write_files(root: &Path, setup: &Setup, hub: &Simhub) {
    let jira = &hub.jira_url();
    std::fs::create_dir_all(root.join("home")).unwrap();
    std::fs::create_dir_all(root.join("agent")).unwrap();
    write_daemon_files(root, setup, hub);
    let driver = setup.driver;
    let fork = if setup.fork.is_empty() {
        String::new()
    } else {
        format!("fork: {}\n", setup.fork)
    };
    let project = format!(
        "repo: me/app\n{fork}agent: {driver}\nintake: {{labels: [amaru]{}}}\n\
         review: {{reviewers: [me, amaru-review, \"coderabbitai[bot]\"], resolve_threads: {}, self: {}, quiet_period: \"{}\"{}}}\nchecks:\n  - {{name: check, run: \"{}\", timeout: {}}}\n{}",
        setup.intake,
        setup.resolve_threads,
        setup.review_self,
        setup.quiet_period,
        setup.review,
        setup.check.replace("{root}", &root.display().to_string()),
        setup.check_timeout,
        setup.project.replace("{jira}", jira)
    );
    std::fs::write(root.join("project.yaml"), project).unwrap();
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

/// One round of the whole feature: the pull request that Amaru opened for an
/// issue merges with a label, and goes to that branch too.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn backports_a_merged_pull_request_to_the_branch_its_label_names() {
    let setup = Setup {
        project: "backport: {enabled: true}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let upstream = world.hub.repo_path("me/app");
    for branch in ["3.x", "4.x"] {
        git(&upstream, &["branch", branch, "main"]).await;
    }
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let label = "backport/3.x";
    world.hub.add_label("me/app", pr, label).unwrap();
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(number, "DONE").await;

    let backport = world.wait_for(pr, "AWAITING_REVIEW").await;
    let opened = backport["pr_number"].as_u64().unwrap();
    let item = world.hub.item("me/app", opened).unwrap();
    assert_eq!(item.pr.as_ref().unwrap().base, "3.x", "{item:#?}");
    assert!(item.title.starts_with("[3.x] "), "{item:#?}");
    assert_eq!(kinds(&world), ["implement"], "a clean pick needs no agent");
    world.hub.merge("me/app", opened).await.unwrap();
    world.wait_for(pr, "DONE").await;
    let picked = git(&upstream, &["show", "3.x:feature.txt"]).await;
    assert_eq!(picked, "done");

    asks_for_another_branch(&world, pr).await;
    assert_eq!(world.tickets().await.len(), 3);
    check_invariants(&world);
}

/// The pull request of a backport is reviewed like any other: the notes of its
/// approval start no round.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_approval_of_a_backport_starts_no_round() {
    let setup = Setup {
        project: "backport: {enabled: true}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let upstream = world.hub.repo_path("me/app");
    git(&upstream, &["branch", "3.x", "main"]).await;
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    world.hub.add_label("me/app", pr, "backport/3.x").unwrap();
    world.hub.merge("me/app", pr).await.unwrap();
    let backport = world.wait_for(pr, "AWAITING_REVIEW").await;
    let opened = backport["pr_number"].as_u64().unwrap();
    review_with_a_line(&world, opened, ("me", "APPROVED"), "Nice").await;
    shows(&world, pr, "approved").await;
    let (_, listed) = api_json(&world, "GET", "/api/tickets?page=1&decision=approved").await;
    assert_eq!(listed["total"], 1, "{listed}");
    polled_twice(&world, opened).await;
    assert_eq!(kinds(&world), ["implement"]);
    let (_, told) = follow_ups(&world, &backport["id"]).await;
    let open = [("Nice", "open"), ("Nice, on a line", "open")];
    assert_eq!(told, pairs(&open));
    check_invariants(&world);
}

/// A person asks for a backport to `4.x`, which no label names.
async fn asks_for_another_branch(world: &World, pr: u64) {
    let path = format!("/api/prs/me/app/{pr}/backport");
    let wrong = json!({ "target_branches": ["5.x"] });
    assert_eq!(api(world, "POST", &path, &wrong).await, 422);
    let body = json!({ "target_branches": ["4.x"] });
    assert_eq!(api(world, "POST", &path, &body).await, 201);
    let second = world.wait_for(pr, "AWAITING_REVIEW").await;
    let opened = second["pr_number"].as_u64().unwrap();
    let item = world.hub.item("me/app", opened).unwrap();
    assert_eq!(item.pr.unwrap().base, "4.x");
}

/// Wait until the notifications are these, by kind and whether each still
/// waits, oldest first, and return them. No page is connected.
async fn notified(world: &World, expected: &[(&str, bool)]) -> Vec<Value> {
    let mut found = Vec::new();
    for _ in 0..60 {
        let (status, page) = api_json(world, "GET", "/api/notifications").await;
        assert_eq!(status, 200, "{page}");
        found = page["notifications"].as_array().unwrap().clone();
        found.reverse();
        let told = found.iter().map(|n| {
            let kind = n["kind"].as_str().unwrap();
            (kind, n["resolved_at"].is_null())
        });
        if told.eq(expected.iter().copied()) {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("never: {expected:?}: {found:#?}\n{}", world.log());
}

/// A person learns that the ticket waits for them and that it is done, and
/// nothing of the agent's work between.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn notifies_a_person_from_claim_to_merge() {
    let mut world = World::new(&DEFAULT).await;
    let (number, ticket) = world.issue_to_pull_request().await;
    let waiting = notified(&world, &[("review", true)]).await;
    assert_eq!(waiting[0]["ticket_id"], ticket["id"]);
    let title = format!("me/app#{number} waits for a review");
    assert_eq!(waiting[0]["title"], title);
    stays_read_after_a_restart(&mut world, &waiting[0]).await;

    // A review round ends the wait; the pushed answer starts another.
    let pr = ticket["pr_number"].as_u64().unwrap();
    review(&world, pr);
    world.answered(pr).await;
    notified(&world, &[("review", false), ("review", true)]).await;

    failing_cron_job(&world).await;
    let review_and_cron = [("review", false), ("review", true), ("cron_failed", true)];
    notified(&world, &review_and_cron).await;

    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(number, "DONE").await;
    let expected = [
        ("review", false),
        ("review", false),
        ("cron_failed", true),
        ("finished", true),
    ];
    let all = notified(&world, &expected).await;
    // All but the last, which the person did not see yet.
    let seen = json!({ "up_to": all[2]["id"] });
    let (status, left) = call(&world, "POST", "/api/notifications/read", &seen).await;
    assert_eq!((status, left), (200, json!({ "unread": 1 })));
    check_invariants(&world);
}

/// Read the alert `waiting`: that does not resolve it, and a restart adds and
/// loses nothing.
async fn stays_read_after_a_restart(world: &mut World, waiting: &Value) {
    assert_eq!(waiting["severity"], "action_required");
    let path = format!("/api/notifications/{}/read", waiting["id"]);
    assert_eq!(api_json(world, "POST", &path).await.0, 200);
    world.kill().await;
    world.start();
    let (_, page) = api_json(world, "GET", "/api/notifications").await;
    assert_eq!(page["unread"], 0);
    let after = notified(world, &[("review", true)]).await;
    assert_eq!(after[0]["id"], waiting["id"]);
}

/// Run a cron job that fails, once.
async fn failing_cron_job(world: &World) {
    let job = json!({"name": "sweep", "schedule": "0 0 1 1 *", "type": "shell",
                     "config": {"command": "exit 3"}});
    run_cron_job(world, &job).await;
}

/// Create the cron job `job` and run it, once.
async fn run_cron_job(world: &World, job: &Value) {
    let (status, job) = call(world, "POST", "/api/cron", job).await;
    assert_eq!(status, 201, "{job}");
    let run = format!("/api/cron/{}/run", job["id"]);
    assert_eq!(api_json(world, "POST", &run).await.0, 200);
}

/// The page's `GET /api/live`, written to a file as it comes.
struct Live {
    curl: Child,
    file: PathBuf,
}

impl Live {
    /// Connect, after the event `last` if given, once the daemon answers.
    async fn open(world: &World, name: &str, last: Option<&str>) -> Self {
        api_json(world, "GET", "/api/health").await;
        let file = world.root().join(name);
        let url = world.url("/api/live").await;
        let last = format!("last-event-id: {}", last.unwrap_or_default());
        // curl leaves out a header without a value.
        let curl = Command::new("curl")
            .args(["-sSN", "--noproxy", "*", "-H", &last, "-o"])
            .arg(&file)
            .arg(&url)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let live = Self { curl, file };
        world
            .until("the stream greets", |_| {
                live.text().contains("event: hello")
            })
            .await;
        live
    }

    fn text(&self) -> String {
        std::fs::read_to_string(&self.file).unwrap_or_default()
    }

    /// The id and data of each notice so far, in order.
    fn notices(&self) -> Vec<(String, Value)> {
        let text = self.text();
        let whole = text.rsplit_once("\n\n").map_or("", |(whole, _)| whole);
        whole
            .split("\n\n")
            .filter(|event| !event.contains("event: hello"))
            .filter_map(|event| {
                let field = |name: &str| event.lines().find_map(|l| l.strip_prefix(name));
                let data = serde_json::from_str(field("data: ")?).unwrap();
                Some((field("id: ")?.to_owned(), data))
            })
            .collect()
    }

    fn has(&self, wanted: &Value) -> bool {
        self.notices().iter().any(|(_, n)| n == wanted)
    }
}

/// The `last` of the notices about the events of ticket `id`, in order.
fn told_events(notices: &[(String, Value)], id: &Value) -> Vec<i64> {
    notices
        .iter()
        .filter(|(_, n)| n["kind"] == "events" && n["ticket"] == *id)
        .map(|(_, n)| n["last"].as_i64().unwrap())
        .collect()
}

/// An open page learns of every change without asking: a ticket that moves
/// through its states, what the command line does, and a restart.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn tells_an_open_page_what_changes() {
    let mut world = World::new(&DEFAULT).await;
    world.start();
    let live = Live::open(&world, "live.txt", None).await;
    let new = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", new).unwrap();
    let id = world.wait_for(number, "AWAITING_REVIEW").await["id"].clone();

    told_in_order(&world, &live, &id).await;

    command_line_cancel(&world, &id).await;
    let resync = json!({ "kind": "resync" });
    let what = "the command line's change is told";
    world.until(what, |_| live.has(&resync)).await;

    // The open stream does not keep a stopping daemon up.
    let last = live.notices().pop().unwrap().0;
    stop(&mut world, live).await;
    world.start();
    let again = Live::open(&world, "again.txt", Some(&last)).await;
    let what = "a page of the earlier daemon reads everything again";
    world.until(what, |_| again.has(&resync)).await;
    check_invariants(&world);
}

/// Every event of ticket `id` was told, in order, and its row, run and steps;
/// no notice is missing between two.
async fn told_in_order(world: &World, live: &Live, id: &Value) {
    let path = format!("/api/tickets/{id}/events?after=0");
    let (_, log) = api_json(world, "GET", &path).await;
    let log = log["events"].as_array().unwrap();
    let ids: Vec<i64> = log.iter().map(|e| e["id"].as_i64().unwrap()).collect();
    world
        .until("the last event is told", |_| {
            told_events(&live.notices(), id).last() >= ids.last()
        })
        .await;
    let notices = live.notices();
    // An event that got its result later is told again, as changed.
    let (again, new): (Vec<_>, Vec<_>) = notices
        .iter()
        .cloned()
        .partition(|(_, n)| n["changed"] == true);
    let told = told_events(&new, id);
    let again = told_events(&again, id);
    assert!(!again.is_empty(), "a tool had its output");
    assert!(again.iter().all(|id| told.contains(id)), "{again:?}");
    assert!(told.starts_with(&ids), "{told:?} {ids:?}");
    for kind in ["ticket", "run", "step"] {
        assert!(notices.iter().any(|(_, n)| n["kind"] == kind), "{kind}");
    }
    let numbers: Vec<u64> = notices
        .iter()
        .map(|(id, _)| id.split_once('-').unwrap().1.parse().unwrap())
        .collect();
    assert!(numbers.windows(2).all(|w| w[1] == w[0] + 1), "{numbers:?}");
}

/// `amaru cancel`, in a process of its own.
async fn command_line_cancel(world: &World, id: &Value) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_amaru"));
    command
        .args(["--config", "daemon.yaml", "cancel", &id.to_string()])
        .current_dir(world.root());
    isolate(&mut command, world.root(), &world.hub);
    let out = command.output().await.unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "cancel: {error}");
}

/// Stop the daemon as `podman stop` does, with the stream `live` open.
async fn stop(world: &mut World, mut live: Live) {
    let mut daemon = world.daemon.take().unwrap();
    let pid = daemon.child.id().unwrap().to_string();
    let killed = Command::new("kill").arg(&pid).status().await.unwrap();
    assert!(killed.success());
    let ended = async { (daemon.child.wait().await, live.curl.wait().await) };
    let ended = tokio::time::timeout(Duration::from_secs(15), ended).await;
    assert!(ended.is_ok(), "the daemon does not stop: {}", world.log());
}

/// The file in which `a_daemon_until_the_kill` writes its daemon's id.
const DAEMON_ID: &str = "AMARU_TEST_DAEMON_ID";

/// Not a test: the process that the next test kills.
#[tokio::test]
#[ignore = "started by a_killed_test_process_leaves_no_daemon"]
async fn a_daemon_until_the_kill() {
    let Some(file) = std::env::var_os(DAEMON_ID) else {
        return;
    };
    let mut world = World::new(&DEFAULT).await;
    world.start();
    world.url("/").await;
    let id = world.daemon.as_ref().unwrap().child.id().unwrap();
    std::fs::write(file, format!("{id}\n")).unwrap();
    std::future::pending::<()>().await;
}

/// The id of the daemon, once it is in `file`.
async fn daemon_id(file: &Path) -> String {
    loop {
        let said = std::fs::read_to_string(file).unwrap_or_default();
        if let Some(id) = said.strip_suffix('\n') {
            return id.to_owned();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Whether process `id` runs. One that ended can stay listed as a zombie until
/// its new parent asks for it.
async fn runs(id: &str) -> bool {
    let ps = Command::new("ps").args(["-o", "stat=", "-p", id]).output();
    let state = String::from_utf8(ps.await.unwrap().stdout).unwrap();
    !matches!(state.trim().chars().next(), None | Some('Z'))
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_killed_test_process_leaves_no_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("id");
    let mut test = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "a_daemon_until_the_kill"])
        .env(DAEMON_ID, &file)
        // The killed process does not remove its folder; `dir` does.
        .env("TMPDIR", dir.path())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let id = tokio::time::timeout(Duration::from_secs(120), daemon_id(&file)).await;
    let id = id.expect("the daemon does not start");
    assert!(runs(&id).await, "the daemon ended before the kill");

    test.kill().await.unwrap();
    let ended = async {
        while runs(&id).await {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let ended = tokio::time::timeout(Duration::from_secs(10), ended).await;
    if ended.is_err() {
        let _ = Command::new("kill").args(["-9", &id]).status().await;
        panic!("daemon {id} outlives the test process");
    }
}

/// Take what the database holds now out of the daemon file.
fn remove_declared(root: &Path) {
    let file = root.join("daemon.yaml");
    let text = std::fs::read_to_string(&file).unwrap();
    let (bootstrap, _) = text.split_once(DECLARED).unwrap();
    std::fs::write(&file, bootstrap).unwrap();
    std::fs::remove_file(root.join("project.yaml")).unwrap();
}

/// The database takes over what an older daemon file declares: the work goes
/// on without those keys, and under a new name of the runtime.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn settings_of_an_older_daemon_file_move_into_the_database() {
    let setup = Setup {
        declared: true,
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let (log, warning) = (world.log(), "still declares agents.claude, project me/app");
    assert!(log.contains(warning) && log.contains("amaru config apply"));
    // The person removes the keys, and renames the runtime on the page.
    world.kill().await;
    remove_declared(world.root());
    world.start();
    world.wait_for(number, "AWAITING_REVIEW").await;
    let to = json!({ "name": "main" });
    let renamed = api(&world, "POST", "/api/runtimes/claude/rename", &to).await;
    assert_eq!(renamed, 200);
    assert!(!world.log().contains("still declares"), "{}", world.log());
    // The open pull request and a new issue both go on.
    review(&world, pr);
    world.answered(pr).await;
    let second = issue("Add another", &["amaru"]);
    let second = world.hub.open_issue("me/app", second).unwrap();
    world.wait_for(second, "AWAITING_REVIEW").await;
    let export = world.amaru(&["config", "export"]).output().await.unwrap();
    let export = String::from_utf8(export.stdout).unwrap();
    assert!(export.contains("  main:\n"), "{export}");
    check_invariants(&world);
}

/// The pull request does part of the issue, so merging it leaves the issue open
/// with its label on. The bot does not start over, until a person takes the
/// label off and puts it on again.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_partly_done_issue_is_not_claimed_again_after_the_merge() {
    let mut world = World::new(&DEFAULT).await;
    let half = json!({"status": "done", "summary": "The first half", "complete": false,
        "files": ["feature.txt"]});
    let first = json!({ "when": "implement", "files": { "feature.txt": "half\n" },
        "result": half });
    let second = json!({ "when": "implement", "files": { "feature.txt": "all\n" } });
    world.scenario(&json!({ "turns": [first, second] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = ticket["pr_number"].as_u64().unwrap();
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(number, "DONE").await;
    assert!(world.hub.item("me/app", number).unwrap().open);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(world.tickets().await.len(), 1);

    world.hub.remove_label("me/app", number, "amaru").unwrap();
    looked_for_issues(&world).await;
    world.hub.add_label("me/app", number, "amaru").unwrap();
    world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(world.tickets().await.len(), 2);
    // Two tickets of one issue announce themselves on it twice.
    world.hub.check_no_unknown().unwrap();
}

/// Wait until the daemon has acted on a list of the issues to work on that it
/// asked for after this call: it asks for the next one only then.
async fn looked_for_issues(world: &World) {
    let lists = |w: &World| {
        let requests = w.hub.requests();
        let list = "GET /repos/me/app/issues?labels=";
        requests.iter().filter(|r| r.starts_with(list)).count()
    };
    let before = lists(world);
    let what = "the daemon looks for issues";
    world.until(what, |w| lists(w) >= before + 2).await;
}

/// The agent answers a review without changing anything: the checks passed on
/// that commit already, and do not run again.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_review_answered_without_a_commit_runs_no_checks() {
    let mut world = World::new(&Setup {
        check: "echo run >> {root}/checks.log",
        ..DEFAULT
    })
    .await;
    let implement = json!({ "when": "implement", "files": { "feature.txt": "done\n" } });
    let answer = json!({ "when": "address_review", "summary": "It is right as it is" });
    world.scenario(&json!({ "turns": [implement, answer] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    review(&world, pr);
    world.answered(pr).await;
    world.wait_for(number, "AWAITING_REVIEW").await;
    let runs = std::fs::read_to_string(world.root().join("checks.log")).unwrap();
    assert_eq!(runs, "run\n");
    check_invariants(&world);
}

/// The agent leaves a file it does not list on the branch, with a name that
/// is a pattern for Git: Amaru takes out that file and no other.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn pushes_without_the_file_the_agent_did_not_list() {
    let mut world = World::new(&DEFAULT).await;
    let listed = json!({ "status": "done", "summary": "Added it", "complete": true,
        "files": ["feature.txt"] });
    let implement = json!({ "when": "implement", "result": listed,
        "files": { "feature.txt": "done\n", "*.txt": "scratch\n" } });
    let asked = json!({ "when": "stray_files", "result": listed });
    world.scenario(&json!({ "turns": [implement, asked, asked] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement", "stray_files", "stray_files"]);
    let fork = world.hub.repo_path("bot/app");
    let branch = ticket["branch"].as_str().unwrap();
    let files = git(&fork, &["ls-tree", "--name-only", branch]).await;
    assert!(files.lines().any(|f| f == "feature.txt"), "{files}");
    assert!(!files.lines().any(|f| f == "*.txt"), "{files}");
    check_invariants(&world);
}

/// Someone else lands the same change while the agent works: there is nothing
/// to open a pull request for, and the ticket says so.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn stops_when_main_got_the_same_change_meanwhile() {
    let mut world = World::new(&DEFAULT).await;
    let main = world.hub.repo_path("me/app").display().to_string();
    // A commit of its own, as from another pull request: with the agent's
    // very commit, a fetch before the turn ends would hide the agent's work.
    let land = format!(
        "git push -q 'file://{main}' \"$(git commit-tree 'HEAD^{{tree}}' -p HEAD~1 -m Same)\":refs/heads/main"
    );
    let implement = json!({ "when": "implement", "files": { "feature.txt": "done\n" },
        "summary": "Added it", "run": ["git add -A && git commit -qm feature", land] });
    world.scenario(&json!({ "turns": [implement] }));
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    let ticket = world.wait_for(number, "BLOCKED").await;
    let reason = ticket["reason"].as_str().unwrap();
    assert!(reason.contains("nothing is left to propose"), "{reason}");
    assert_eq!(kinds(&world), ["implement"]);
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
    let closes = format!("Closes me/issues#{number}");
    assert!(closing_line(&pull.body) == closes, "{}", pull.body);

    // A person merges it: the code lands in me/app, the issue in me/issues
    // closes, and the ticket ends. me/app's own #1 is untouched.
    world.hub.merge("me/app", pull.number).await.unwrap();
    world.wait_for(number, "DONE").await;
    let upstream = world.hub.repo_path("me/app");
    assert_eq!(git(&upstream, &["show", "main:feature.txt"]).await, "done");
    assert!(!world.hub.item("me/issues", number).unwrap().open);
    let one = world.hub.item("me/app", 1).unwrap();
    assert!(one.open && one.comments.is_empty(), "{one:#?}");
    let told = notified(&world, &[("review", false), ("finished", true)]).await;
    let title = format!("me/issues#{number} is done");
    assert_eq!(told[1]["title"], title);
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
        policy: "poll_interval: 1s, bot_login: bot, guard_enabled: false, max_parallel: 1",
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

/// With self review off, a ticket whose checks passed goes right on to its pull
/// request on the one worker slot, although a review round waits for it.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_finished_ticket_keeps_the_slot_up_to_its_pull_request() {
    let setup = Setup {
        policy: "poll_interval: 1s, bot_login: bot, guard_enabled: false, max_parallel: 1",
        check: "test -f feature.txt && (test ! -f gate.txt || until test -f $(cat gate.txt); do sleep 0.1; done)",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let gate = world.root().join("go");
    let gated = json!({ "feature.txt": "done\n", "gate.txt": gate.display().to_string() });
    world.scenario(&json!({ "turns": [
        { "when": "implement", "files": { "feature.txt": "done\n" } },
        { "when": "implement", "files": gated },
        { "when": "address_review", "files": { "docs.txt": "docs\n" } },
    ] }));
    let (a, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, a, &ticket).await;

    let c = world.hub.open_issue("me/app", issue("Add C", &["amaru"]));
    let c = c.unwrap();
    world.wait_for(c, "CHECKING").await;
    let before = slot_waits(&world, a);
    review(&world, pr);
    waits_for_slot(&world, a, before).await;
    std::fs::write(&gate, "").unwrap();
    world.answered(pr).await;
    world.wait_for(c, "AWAITING_REVIEW").await;
    assert_eq!(slot_waits(&world, c), 0, "{}", world.log());
    check_invariants(&world);
}

/// Cancelling a ticket stops its agent in the middle of a turn: the one worker
/// slot goes to the next ticket, although the agent would never have ended.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_cancelled_ticket_stops_its_agent_and_frees_the_slot() {
    let setup = Setup {
        daemon: "max_parallel: 1\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    // Nobody opens the gate: only a stop ends the second turn.
    let _gate = hold_second_implement_turn(&world);
    world.issue_to_pull_request().await;
    let b = world.hub.open_issue("me/app", issue("Add B", &["amaru"]));
    let b = b.unwrap();
    world
        .until("B holds the slot", |w| w.turns().len() == 2)
        .await;
    let c = world.hub.open_issue("me/app", issue("Add C", &["amaru"]));
    let c = c.unwrap();
    waits_for_slot(&world, c, 0).await;

    let ticket = world.wait_for(b, "IMPLEMENTING").await;
    let path = format!("/api/tickets/{}/cancel", ticket["id"]);
    let (status, cancelled) = call(&world, "POST", &path, &json!({})).await;
    assert_eq!(status, 200, "{cancelled}");
    world.wait_for(c, "AWAITING_REVIEW").await;
    assert_eq!(world.hub.pulls("me/app").len(), 2, "none for B");
    check_invariants(&world);
}

/// The agent reports, and a task it left in the background keeps its CLI open:
/// the ticket goes on, long before the time a silent agent gets.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_finished_turn_does_not_wait_for_what_the_agent_left_running() {
    let mut world = World::new(&DEFAULT).await;
    let feature = json!({ "feature.txt": "done\n" });
    world.scenario(&json!({ "turns": [
        { "when": "implement", "files": feature, "linger": 600 },
    ] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(ticket["session_id"], "sess-1");
    assert_eq!(kinds(&world), ["implement"], "one turn was enough");
    check_invariants(&world);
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

/// With one worker slot taken, a blocked ticket whose label a person removes
/// waits for the slot, and nothing asks that person again meanwhile.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_unblocked_ticket_that_waits_for_a_slot_asks_nobody() {
    let setup = Setup {
        policy: "poll_interval: 1s, bot_login: bot, guard_enabled: false, max_parallel: 1",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    // Write access lets the bot label; it still works from its fork.
    world.hub.grant("me/app", "bot").unwrap();
    let gate = block_first_and_hold_second(&world);
    let open = |title| world.hub.open_issue("me/app", issue(title, &["amaru"]));
    let a = open("Add A").unwrap();
    world.start();
    world.wait_for(a, "BLOCKED").await;
    let b = world.hub.open_issue("me/app", issue("Add B", &["amaru"]));
    world
        .until("B holds the slot", |w| w.turns().len() == 2)
        .await;
    assert_eq!(open_requests(&world).await, 1);

    world
        .hub
        .remove_label("me/app", a, "amaru:blocked")
        .unwrap();
    waits_for_slot(&world, a, 0).await;
    assert_eq!(world.turns().len(), 2, "A did not run yet");
    assert_eq!(open_requests(&world).await, 0);

    std::fs::write(&gate, "").unwrap();
    world.wait_for(a, "AWAITING_REVIEW").await;
    world.wait_for(b.unwrap(), "AWAITING_REVIEW").await;
    assert_eq!(kinds(&world), ["implement", "implement", "continue"]);
    check_invariants(&world);
}

/// The agent stops in its first turn; its second holds its slot until the file
/// this returns exists.
fn block_first_and_hold_second(world: &World) -> PathBuf {
    let gate = hold_second_implement_turn(world);
    let path = world.root().join("agent/scenario.json");
    let mut scenario: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let blocker = json!({"kind": "decision", "detail": "Which docs format?", "tried": []});
    scenario["turns"][0] = json!({ "when": "implement", "result":
        {"status": "blocked", "summary": "Stuck", "complete": false, "blocker": blocker} });
    world.scenario(&scenario);
    gate
}

/// How many requests wait for a person.
async fn open_requests(world: &World) -> usize {
    let (_, open) = call(world, "GET", "/api/interventions", &Value::Null).await;
    open.as_array().unwrap().len()
}

/// Wait until the bot deleted `branch` from its fork.
async fn branch_deleted(world: &World, branch: &str) {
    branch_deleted_from(world, "bot/app", branch).await;
}

/// Wait until the bot deleted `branch` from `repo`.
async fn branch_deleted_from(world: &World, repo: &str, branch: &str) {
    let path = world.hub.repo_path(repo);
    for _ in 0..240 {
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

/// Wait for a daemon log line holding `text`, and return the index of the first.
/// The daemon logs what it did after GitHub answered, so the effect shows on
/// GitHub a moment before the line is there.
async fn logged_at(world: &World, text: &str) -> usize {
    world.until(text, |w| w.log().contains(text)).await;
    let log = world.log();
    log.lines().position(|l| l.contains(text)).unwrap()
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

/// Lite runs the project's agent (claude); balanced, the next level up, the
/// second runtime (codex). One fix round, then the ticket escalates (#31).
const ESCALATES: Setup = Setup {
    check: "test -f fixed.txt",
    project: "max_fix_rounds: 1\neffort:\n  escalate: true\n  default: lite\n  max: balanced\n  agents:\n    implement: {balanced: other}\n",
    extra_agents: "  other: {driver: codex, command: \"{bin}\"}\n",
    ..DEFAULT
};

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn escalates_a_ticket_that_lite_cannot_fix() {
    let mut world = World::new(&ESCALATES).await;
    // The lite agent's fix does not make the check pass; the balanced one's does.
    let tried = json!({"status": "done", "summary": "Tried, the check still fails"});
    world.scenario(&json!({"turns": [
        {"when": "fix_checks", "run": ["true"], "result": tried},
        {"when": "fix_checks", "files": {"fixed.txt": "fixed\n"}},
    ]}));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    the_stronger_agent_fixed_it(&world);
    escalated_once(&world, &ticket).await;

    // A person merges the pull request with both agents' work.
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(number, "DONE").await;
    let upstream = world.hub.repo_path("me/app");
    assert_eq!(git(&upstream, &["show", "main:fixed.txt"]).await, "fixed");
    assert_eq!(git(&upstream, &["show", "main:feature.txt"]).await, "done");
    check_invariants(&world);
}

/// The lite agent implemented and tried a fix; the balanced one fixed the
/// check in a session of its own, told what the work is and what the earlier
/// attempt left. No second opinion was asked for.
fn the_stronger_agent_fixed_it(world: &World) {
    let turns = world.turns();
    assert_eq!(kinds(world), ["implement", "fix_checks", "fix_checks"]);
    let drivers: Vec<&str> = turns
        .iter()
        .map(|t| t["driver"].as_str().unwrap())
        .collect();
    assert_eq!(drivers, ["claude", "claude", "codex"], "{turns:#?}");
    let prompt = turns[2]["prompt"].as_str().unwrap();
    assert!(prompt.contains("Add a feature"), "{prompt}");
    assert!(prompt.contains("Earlier attempt (handover)"), "{prompt}");
}

/// The ticket recorded one escalation, from lite to balanced.
async fn escalated_once(world: &World, ticket: &Value) {
    let events = format!("/api/tickets/{}/events", ticket["id"]);
    let (_, page) = call(world, "GET", &events, &Value::Null).await;
    let escalated: Vec<&Value> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "EFFORT_ESCALATED")
        .map(|e| &e["payload"])
        .collect();
    assert_eq!(escalated.len(), 1, "{escalated:#?}");
    let climb = (&escalated[0]["from"], &escalated[0]["to"]);
    assert_eq!(climb, (&json!("lite"), &json!("balanced")));
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn plans_a_vague_issue_before_implementing() {
    // The project triages the effort and plans adaptively (#29).
    let setup = Setup {
        project: "plan: adaptive\neffort:\n  triage: claude\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let (number, ticket) = world.issue_to_pull_request().await;
    opened_from_the_fork(&world, number, &ticket).await;
    // The plan phase ran before the implementation: a triage turn, then the
    // planner, then implement. The ticket went through PLANNING to get there.
    assert_eq!(kinds(&world), ["triage", "plan", "implement"]);
    let log = world.log();
    assert!(log.contains("triaged at balanced effort"), "{log}");
    assert!(log.contains("wrote a plan for the implementation"), "{log}");
    // The pull request records the triaged effort and that it was planned.
    let body = &world.hub.pulls("me/app")[0].body;
    assert!(body.contains("Effort: balanced (triage)"), "{body}");
    assert!(body.contains("Planned: yes"), "{body}");
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn reviews_by_risk() {
    // The adaptive self review (#30) weighs the change before reviewing. A
    // dependency-manifest-only change is a middle-band change: it runs a review
    // triage, then the review itself, at the level the triage judged.
    let setup = Setup {
        project: "effort:\n  triage: claude\n",
        review_self: "adaptive",
        // The change touches only a dependency manifest, so the check looks for
        // that file, not the default feature.txt.
        check: "test -f requirements.txt",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    world.scenario(&json!({ "turns": [
        { "when": "implement", "files": { "requirements.txt": "requests==2.32.0\n" } },
        { "when": "review_triage", "level": "balanced" },
    ] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    opened_from_the_fork(&world, number, &ticket).await;
    // A review triage ran, then the review turn — the agent-turn sequence a
    // middle-band change takes.
    let kinds = kinds(&world);
    assert!(kinds.contains(&"review_triage".to_owned()), "{kinds:?}");
    assert!(kinds.contains(&"self_review".to_owned()), "{kinds:?}");
    assert_eq!(kinds.iter().filter(|k| *k == "review_triage").count(), 1);
    // The daemon recorded the decision and the pull request shows it.
    let log = world.log();
    assert!(log.contains("reviewing at balanced effort"), "{log}");
    let body = &world.hub.pulls("me/app")[0].body;
    assert!(body.contains("Reviewed at balanced"), "{body}");
    check_invariants(&world);
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_self_review_after_passing_checks_is_told_not_to_run_them_again() {
    // The checks passed on the commit the self review looks at (#812): its
    // prompt names them and the commit, so the reviewer does not spend its
    // time running the suite again.
    let setup = Setup {
        review_self: "same_agent",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    world.scenario(&json!({ "turns": [{ "when": "implement" }] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement", "self_review"]);
    let commit = head(&world, "bot/app", ticket["branch"].as_str().unwrap()).await;
    let turns = world.turns();
    let prompt = turns[1]["prompt"].as_str().unwrap();
    assert!(
        prompt.contains(&format!("passed on the commit under review, `{commit}`")),
        "{prompt}"
    );
    assert!(
        prompt.contains("- check (`test -f feature.txt`)"),
        "{prompt}"
    );
    assert!(prompt.contains("Do not run them again"), "{prompt}");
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
        body: format!("**Depends on:** https://github.localhost/me/app/issues/{first}"),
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
    let kept = logged_at(&world, &format!("keeping the branch {parent_branch}")).await;
    let retargeted = logged_at(&world, "retargeted from").await;
    let deleted = logged_at(
        &world,
        &format!("deleted the merged branch {parent_branch}"),
    )
    .await;
    assert!(kept < retargeted && retargeted < deleted, "{}", world.log());
    only_the_child_is_left(&world, second).await;
}

/// Issues that depend on a pull request: on one of a ticket's the work is
/// stacked at once, and for one of somebody else's it waits until the merge.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_issue_that_depends_on_a_pull_request() {
    let mut world = World::new(&DEFAULT).await;
    let second_turn = json!({ "when": "implement", "files": { "second.txt": "two\n" } });
    let third_turn = json!({ "when": "implement", "files": { "third.txt": "three\n" } });
    world.scenario(&json!({ "turns": [{ "when": "implement" }, second_turn, third_turn] }));
    let (_, parent) = world.issue_to_pull_request().await;
    let depends_on = |pull: u64| Item {
        body: format!("Depends on #{pull}"),
        ..issue("Add more", &["amaru"])
    };
    let own = depends_on(parent["pr_number"].as_u64().unwrap());
    let stacked = world.hub.open_issue("me/app", own).unwrap();
    let child = world.wait_for(stacked, "AWAITING_REVIEW").await;
    assert_eq!(child["base"], parent["branch"], "{child:#}");

    let theirs = alice_opens_a_pull_request(&world, None).await;
    let waits = world.hub.open_issue("me/app", depends_on(theirs)).unwrap();
    let waiting = world.wait_for(waits, "WAITING").await;
    let reason = waiting["reason"].as_str().unwrap();
    assert!(reason.contains(&format!("the pull request me/app#{theirs}")));
    world.hub.merge("me/app", theirs).await.unwrap();
    let ticket = world.wait_for(waits, "AWAITING_REVIEW").await;
    assert_eq!(ticket["base"], "main", "{ticket:#}");
    check_invariants(&world);
}

/// The parent merges and main moves on during the child's turn, in which the
/// agent puts its branch on main by itself. The files main gained are not taken
/// for the agent's: nobody asks about them, and none is taken out.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_child_already_on_main_leaves_its_merged_parent() {
    let mut world = World::new(&DEFAULT).await;
    let gate = world.root().join("go");
    let hold = format!("while [ ! -f {} ]; do sleep 0.2; done", gate.display());
    let onto_main = "git fetch -q upstream && git reset -q --hard upstream/main";
    let second_turn = json!({
        "when": "implement", "files": { "second.txt": "two\n" }, "run": [hold, onto_main],
    });
    world.scenario(&json!({ "turns": [{ "when": "implement" }, second_turn] }));
    let (first, parent) = world.issue_to_pull_request().await;
    let stacked = Item {
        body: format!("Depends on #{first}"),
        ..issue("Add more", &["amaru"])
    };
    let second = world.hub.open_issue("me/app", stacked).unwrap();
    world
        .until("the child's turn runs", |w| w.turns().len() == 2)
        .await;
    let pr = parent["pr_number"].as_u64().unwrap();
    world.hub.merge("me/app", pr).await.unwrap();
    let later = [("later.txt", "after the merge\n")];
    world.hub.push("me/app", "main", &later).await.unwrap();
    world.wait_for(first, "DONE").await;
    std::fs::write(&gate, "").unwrap();

    let child = world.wait_for(second, "AWAITING_REVIEW").await;
    assert_eq!(world.turns().len(), 2, "no turn about main's files");
    has_main_and_its_own_file(&world, &child).await;
    check_invariants(&world);
}

/// The parent's branch is rewritten and merges during the child's turn: the
/// parent's old commit, which main never got, does not go with the child, and no
/// agent has to solve a conflict with it.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_child_leaves_the_old_commit_of_a_rewritten_parent() {
    let mut world = World::new(&DEFAULT).await;
    let gate = world.root().join("go");
    let hold = format!("while [ ! -f {} ]; do sleep 0.2; done", gate.display());
    let second_turn =
        json!({ "when": "implement", "files": { "second.txt": "two\n" }, "run": [hold] });
    world.scenario(&json!({ "turns": [{ "when": "implement" }, second_turn] }));
    let (first, parent) = world.issue_to_pull_request().await;
    let stacked = Item {
        body: format!("Depends on #{first}"),
        ..issue("Add more", &["amaru"])
    };
    let second = world.hub.open_issue("me/app", stacked).unwrap();
    world
        .until("the child's turn runs", |w| w.turns().len() == 2)
        .await;
    rewrite(&world, parent["branch"].as_str().unwrap()).await;
    let pr = parent["pr_number"].as_u64().unwrap();
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(first, "DONE").await;
    std::fs::write(&gate, "").unwrap();

    let child = world.wait_for(second, "AWAITING_REVIEW").await;
    assert_eq!(child["base"], "main", "{child:#}");
    assert_eq!(world.turns().len(), 2, "a turn for a conflict");
    only_the_rewritten_commit(&world, child["branch"].as_str().unwrap()).await;
    check_invariants(&world);
}

/// The bot's `branch` has the parent's change once, as it was rewritten.
async fn only_the_rewritten_commit(world: &World, branch: &str) {
    let fork = world.hub.repo_path("bot/app");
    let show = format!("{branch}:feature.txt");
    assert_eq!(git(&fork, &["show", &show]).await, "better");
    let log = git(&fork, &["log", "--format=%s", branch, "--", "feature.txt"]).await;
    assert_eq!(log.lines().count(), 1, "the old commit too: {log}");
}

/// Amend the last commit of the bot's `branch` with another feature.txt.
async fn rewrite(world: &World, branch: &str) {
    let clone = world.root().join("rewrite");
    let fork = world.hub.repo_path("bot/app").display().to_string();
    let to = clone.display().to_string();
    git(world.root(), &["clone", "-q", "-b", branch, &fork, &to]).await;
    std::fs::write(clone.join("feature.txt"), "better\n").unwrap();
    let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    let amend = ["commit", "-qa", "--amend", "--no-edit"];
    git(&clone, &[&who[..], &amend[..]].concat()).await;
    git(&clone, &["push", "-qf", "origin", branch]).await;
}

async fn has_main_and_its_own_file(world: &World, child: &Value) {
    assert_eq!(child["base"], "main", "{child:#}");
    let fork = world.hub.repo_path("bot/app");
    let branch = child["branch"].as_str().unwrap();
    let tree = git(&fork, &["ls-tree", "--name-only", branch]).await;
    assert!(tree.contains("later.txt"), "taken out: {tree}");
    assert!(tree.contains("second.txt"), "{tree}");
}

/// A stacked ticket whose parent merges with a merge commit while main moves
/// under it: the retarget's rebase conflicts and the agent resolves it. The
/// parent's tip is now in main, so it must not be used as a fork point: main
/// writes `other.txt` twice after it, and replaying main's own commits from it
/// would conflict with main itself. When main moves again and a review brings
/// the ticket back, the daemon rebases cleanly by itself. The retarget already
/// leaves out a fork point main has, so this guards the whole path end to end.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn rebases_a_retargeted_ticket_cleanly_after_the_base_moves_again() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&resolved_rebase_scenario());
    let (child_pr, branch) = retargeted_through_a_conflict(&mut world).await;

    // main moves again, and a review brings the ticket back to publish.
    let moved = world
        .hub
        .push("me/app", "main", &[("other.txt", "three\n")])
        .await
        .unwrap();
    review(&world, child_pr);
    world.answered(child_pr).await;

    assert_eq!(
        kinds(&world),
        ["implement", "implement", "rebase", "address_review"]
    );
    assert!(
        !world.log().contains("pushing it as it is"),
        "{}",
        world.log()
    );
    assert!(contains(&world, "bot/app", &branch, &moved).await);
    let fork = world.hub.repo_path("bot/app");
    let range = format!("{moved}..{branch}");
    let ahead = git(&fork, &["rev-list", "--count", &range]).await;
    assert_eq!(ahead, "2", "the child's commit and the review's on main");
    let base = world.hub.item("me/app", child_pr).unwrap().pr.unwrap().base;
    assert_eq!(base, "main");
    check_invariants(&world);
}

/// Take a parent to a pull request and a child stacked on it, then, while the
/// daemon is down, move main in a way the child conflicts with and merge the
/// parent, so the child first sees both at once. Waits until the child has
/// retargeted onto main through a rebase turn, and gives back its pull
/// request and branch.
async fn retargeted_through_a_conflict(world: &mut World) -> (u64, String) {
    let (first, parent) = world.issue_to_pull_request().await;
    let parent_branch = parent["branch"].as_str().unwrap().to_owned();
    let (second, child_pr) = stacked_on_the_fork(world, first, &parent_branch).await;
    world.kill().await;
    let hub = &world.hub;
    let conflicting = [("second.txt", "theirs\n"), ("other.txt", "one\n")];
    hub.push("me/app", "main", &conflicting).await.unwrap();
    hub.push("me/app", "main", &[("other.txt", "two\n")])
        .await
        .unwrap();
    let pr = parent["pr_number"].as_u64().unwrap();
    hub.merge("me/app", pr).await.unwrap();
    world.start();
    world.wait_for(first, "DONE").await;
    world
        .until("the child retargets after a rebase turn", |w| {
            kinds(w).iter().any(|k| k == "rebase")
        })
        .await;
    let child = world.wait_for(second, "AWAITING_REVIEW").await;
    assert_eq!(child["base"], "main", "{child:#}");
    (child_pr, child["branch"].as_str().unwrap().to_owned())
}

/// The parent's and the child's implement turns, a rebase turn that resolves
/// the conflict for the child, and a review round that adds docs.
fn resolved_rebase_scenario() -> Value {
    let second_turn = json!({ "when": "implement", "files": { "second.txt": "two\n" } });
    let rebase = json!({
        "when": "rebase",
        "run": ["git rebase --abort 2>/dev/null; git rebase -X theirs upstream/main"],
    });
    let docs = json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } });
    json!({ "turns": [{ "when": "implement" }, second_turn, rebase, docs] })
}

/// Open an issue that depends on #`first` and wait for its pull request, on
/// `parent_branch` in the daemon. From a fork, the pull request already
/// targets main. Gives back the issue and the pull request numbers.
async fn stacked_on_the_fork(world: &World, first: u64, parent_branch: &str) -> (u64, u64) {
    let stacked = Item {
        body: format!("Depends on #{first}"),
        ..issue("Add more", &["amaru"])
    };
    let second = world.hub.open_issue("me/app", stacked).unwrap();
    let child = world.wait_for(second, "AWAITING_REVIEW").await;
    assert_eq!(child["base"], parent_branch, "{child:#}");
    (second, child["pr_number"].as_u64().unwrap())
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
    )
    .await;
    let deleted = logged_at(
        &world,
        &format!("deleted the merged branch {parent_branch}"),
    )
    .await;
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
        // The retarget, not an edit of the description.
        body_has: Some("\"base\"".into()),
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

/// Send a message to the discussion and wait for the agent's `replies`-th reply,
/// back resting at await_guidance (shown AWAITING_REVIEW).
async fn discuss_message(world: &World, id: &Value, text: &str, replies: usize) {
    world.message(id, text).await;
    world
        .until("an agent reply", |w| {
            w.turns().iter().filter(|t| t["kind"] == "step").count() >= replies
        })
        .await;
    world.wait_state(id, "AWAITING_REVIEW").await;
}

/// A discussion runs without a forge issue: the agent replies, waits for the
/// next message, replies again, and the user resolves it. A message after
/// Resolve reopens it on a fresh run (the web page promises this), never ending
/// back at DONE and never touching the issue that shares its number. No pull
/// request is ever opened and no branch is pushed.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn holds_a_discussion_and_resolves_it() {
    let mut world = World::new(&DEFAULT).await;
    // Issue #1 exists before discussion ~1: same number, different kind. The
    // first reply leaves a non-essential question, which belongs in the
    // conversation, not on issue #1.
    let issue = issue("Pre-existing issue", &[]);
    let issue_num = world.hub.open_issue("me/app", issue).unwrap();
    world.scenario(&json!({ "turns": [{ "result": {
        "contract": 2, "outcome": "completed", "summary": "Shared some thoughts",
        "questions": [{ "text": "Do you want X or Y?", "essential": false }],
    } }] }));
    world.start();
    let ticket = world
        .start_discussion("Explore caching", "mind the TTLs")
        .await;
    let id = ticket["id"].clone();
    assert_eq!(ticket["kind"], "discussion");
    assert_eq!(ticket["reference"], "me/app ~ 1");
    // The agent step replies once, then rests at await_guidance (AWAITING_REVIEW).
    world.wait_state(&id, "AWAITING_REVIEW").await;
    assert_eq!(kinds(&world), ["step"]);
    // A message loops it back to reply; resolving ends it; a message after
    // Resolve reopens it on a fresh run and it replies again.
    discuss_message(&world, &id, "what about eviction?", 2).await;
    world.resolve(&id).await;
    world.wait_state(&id, "DONE").await;
    discuss_message(&world, &id, "one more question", 3).await;
    world.resolve(&id).await;
    world.wait_state(&id, "DONE").await;
    // Nothing pushed or opened, and issue #1 was left completely alone.
    assert!(world.hub.pulls("me/app").is_empty());
    assert_eq!(bot_branches(&world, "bot/app").await, "");
    assert_issue_untouched(&world, issue_num).await;
    check_invariants(&world);
}

/// The forge issue that shares a discussion's number is left alone: no bot
/// comment (not even the agent's question), no `amaru:*` label, and it is still
/// open and claimable by intake.
async fn assert_issue_untouched(world: &World, number: u64) {
    let item = world.hub.item("me/app", number).unwrap();
    assert!(item.open);
    assert_eq!(bot_comments(&item).count(), 0, "{:#?}", item.comments);
    assert!(
        !item.labels.iter().any(|l| l.starts_with("amaru:")),
        "{:?}",
        item.labels
    );
    claimed(world, &format!("me/app#{number}"), "").await;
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
    for driver in ["codex", "bob", "opencode", "omp", "kimi", "grok"] {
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

/// Kimi Code names its session only at the end of a turn: the next turn goes on
/// in it, with the profile's model, and the ticket shows what the agent did.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn kimi_fixes_a_failing_check_in_its_session_with_the_profiles_model() {
    let mut world = World::new(&Setup {
        driver: "kimi",
        check: "test -f fixed.txt",
        ..DEFAULT
    })
    .await;
    let fix = json!({ "when": "fix_checks", "files": { "fixed.txt": "fixed\n" } });
    world.scenario(&json!({ "turns": [fix] }));
    world.start();
    let model = "kimi-code/kimi-for-coding";
    coder_with_model(&world, "kimi", model).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement", "fix_checks"]);
    let turns = world.turns();
    let print = ["-p", "--stdin", "--output-format", "stream-json"];
    let first = [&print[..], &["-m", model]].concat();
    assert_eq!(turns[0]["args"], json!(first));
    let resumed = [&first[..], &["-S", "sess-1"]].concat();
    assert_eq!(turns[1]["args"], json!(resumed));

    shows_what_kimi_did(&world, &ticket).await;
    check_invariants(&world);
}

/// Grok Build names its session only at the end of a turn: the next turn goes
/// on in it, with the profile's model, and the ticket shows what the agent did.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn grok_fixes_a_failing_check_in_its_session_with_the_profiles_model() {
    let mut world = World::new(&Setup {
        driver: "grok",
        check: "test -f fixed.txt",
        runtime: ", args: [\"--always-approve\"]",
        ..DEFAULT
    })
    .await;
    let fix = json!({ "when": "fix_checks", "files": { "fixed.txt": "fixed\n" } });
    world.scenario(&json!({ "turns": [fix] }));
    world.start();
    let model = "grok-4.6";
    coder_with_model(&world, "grok", model).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement", "fix_checks"]);
    let turns = world.turns();
    let print = ["-p", "--output-format", "streaming-json"];
    let first = [&print[..], &["-m", model], &["--always-approve"]].concat();
    assert_eq!(turns[0]["args"], json!(first));
    let resumed = [
        &print[..],
        &["-m", model, "-r", "sess-1", "--always-approve"],
    ]
    .concat();
    assert_eq!(turns[1]["args"], json!(resumed));

    shows_what_grok_did(&world, &ticket).await;
    check_invariants(&world);
}

/// The ticket of two Grok turns has their texts, and each tool call with its
/// output, which came on a line of its own.
async fn shows_what_grok_did(world: &World, ticket: &Value) {
    let path = format!("/api/tickets/{}/events?after=0", ticket["id"]);
    let (_, log) = api_json(world, "GET", &path).await;
    let events = log["events"].as_array().unwrap();
    let of = |kind: &str| -> Vec<String> {
        let events = events.iter().filter(|e| e["kind"] == kind);
        events.map(Value::to_string).collect()
    };
    let (texts, tools) = (of("AGENT_TEXT"), of("AGENT_TOOL"));
    assert_eq!((texts.len(), tools.len()), (4, 2), "{events:#?}");
    assert!(texts[0].contains("Let me look.") && texts[1].contains("Done."));
    assert!(tools[0].contains("run_terminal_cmd") && tools[0].contains("README.md"));
}

/// Make a profile with `model` on `runtime` the project's agent.
async fn coder_with_model(world: &World, runtime: &str, model: &str) {
    let profile = json!({ "name": "Coder", "role": "senior-software-engineer",
                          "runtime": runtime, "model": model });
    assert_eq!(api(world, "POST", "/api/profiles", &profile).await, 200);
    let default = json!({ "repo": "me/app", "agent": "profile:coder" });
    let path = "/api/projects/agent";
    assert_eq!(api(world, "POST", path, &default).await, 200);
}

/// The ticket of two Kimi turns has their texts, and each tool call with its
/// output, which came on a line of its own.
async fn shows_what_kimi_did(world: &World, ticket: &Value) {
    let path = format!("/api/tickets/{}/events?after=0", ticket["id"]);
    let (_, log) = api_json(world, "GET", &path).await;
    let events = log["events"].as_array().unwrap();
    let of = |kind: &str| -> Vec<String> {
        let events = events.iter().filter(|e| e["kind"] == kind);
        events.map(Value::to_string).collect()
    };
    let (texts, tools) = (of("AGENT_TEXT"), of("AGENT_TOOL"));
    assert_eq!((texts.len(), tools.len()), (4, 2), "{events:#?}");
    assert!(texts[0].contains("Let me look.") && texts[1].contains("Done."));
    assert!(tools[0].contains("Bash") && tools[0].contains("README.md"));
}

/// The pull request's description shows the change, not the last turn: a fix
/// turn that changes nothing leaves the implement turn's summary, and a review
/// round updates Amaru's part of the description while what a person wrote
/// around it stays. The round's note links to it instead of repeating it.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn keeps_the_description_of_the_change_up_to_date() {
    let setup = Setup {
        // Fails twice, as a machine that is not ready does: the daemon runs a
        // failed check once more before it asks the agent to fix it.
        check: "n=$(($(cat {root}/runs 2>/dev/null || echo 0) + 1)); echo $n > {root}/runs; [ $n -ge 3 ]",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let implement = json!({ "when": "implement", "files": { "feature.txt": "done\n" },
        "summary": "Adds the feature" });
    let fix = json!({ "when": "fix_checks", "summary": "The machine was not ready" });
    let answer = json!({ "when": "address_review", "files": { "README.md": "docs\n" },
        "summary": "Adds the feature, with docs", "assumptions": ["Docs go in the README"] });
    world.scenario(&json!({ "turns": [implement, fix, answer] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement", "fix_checks"]);
    let body = world.hub.item("me/app", pr).unwrap().body;
    assert!(body.contains("Adds the feature"), "{body}");
    assert!(!body.contains("not ready"), "{body}");

    let closing = closing_line(&body);
    assert!(closing.starts_with(&format!("Closes #{number}")), "{body}");
    let note = "A person's note, above Amaru's part.";
    let edited = format!("{note}\n\n{body}");
    world.hub.edit_body("me/app", pr, &edited).unwrap();
    review(&world, pr);
    world.answered(pr).await;
    world.wait_for(number, "AWAITING_REVIEW").await;
    described_after_the_round(&world, pr, note);
    let body = world.hub.item("me/app", pr).unwrap().body;
    assert_eq!(closing_line(&body), closing, "{body}");
    check_invariants(&world);
}

/// The line that opens Amaru's part of a description: how the pull request
/// refers to its issue.
fn closing_line(body: &str) -> String {
    let mut lines = body
        .lines()
        .skip_while(|l| !l.starts_with("<!-- amaru:description"));
    lines.nth(1).unwrap_or_default().to_owned()
}

/// After the review round of `keeps_the_description_of_the_change_up_to_date`:
/// the description has the round's summary, decision and commit once, below
/// the person's `note`, and the round's note links to it.
fn described_after_the_round(world: &World, pr: u64, note: &str) {
    let item = world.hub.item("me/app", pr).unwrap();
    let body = item.body.clone();
    assert!(body.starts_with(note), "{body}");
    assert!(body.contains("Adds the feature, with docs"), "{body}");
    assert_eq!(body.matches("Docs go in the README").count(), 1, "{body}");
    assert!(body.contains("simhub-agent: address_review"), "{body}");
    assert_eq!(body.matches("## Summary").count(), 1, "{body}");
    let said = bot_comments(&item)
        .find(|c| c.starts_with("Amaru addressed"))
        .unwrap();
    assert!(said.contains("description"), "{said}");
    assert!(!said.contains("Adds the feature"), "{said}");
    assert!(said.contains("Docs go in the README"), "{said}");
}

/// A check that runs into its limit is not the agent's to fix: the ticket stops
/// after the second time, and goes on once a person made the check fast enough.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_check_that_times_out_twice_stops_the_ticket() {
    let mut world = World::new(&Setup {
        check: "echo run >> {root}/checks.log; test -f {root}/fast || sleep 60",
        check_timeout: "2s",
        ..DEFAULT
    })
    .await;
    let step = json!({ "when": "implement", "files": { "feature.txt": "done\n" } });
    world.scenario(&json!({ "turns": [step] }));
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    world.start();
    let ticket = world.wait_for(number, "BLOCKED").await;
    let reason = ticket["reason"].as_str().unwrap();
    assert!(reason.contains("timed out twice"), "{reason}");
    assert!(reason.contains("limit of 2s"), "{reason}");
    assert_eq!(ticket["fix_rounds"], 0, "{ticket:#}");
    let runs = || std::fs::read_to_string(world.root().join("checks.log")).unwrap();
    assert_eq!(runs(), "run\nrun\n");

    std::fs::write(world.root().join("fast"), "").unwrap();
    let path = format!("/api/tickets/{}/unblock", ticket["id"]);
    let (status, answer) = call(&world, "POST", &path, &json!({})).await;
    assert_eq!(status, 200, "{answer}");
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(runs(), "run\nrun\nrun\n");
    assert_eq!(kinds(&world), ["implement"]);
    check_invariants(&world);
}

/// No project or ticket names the other runtime, so the polls do not check it:
/// while it is signed out it is not asked for a second opinion, and once it is
/// signed in it is, without a restart.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_signed_out_runtime_gives_no_second_opinion() {
    let setup = Setup {
        check: "test -f fixed.txt",
        project: "max_fix_rounds: 0\n",
        extra_agents: "  second: {driver: codex, command: \"{bin}\"}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let out = world.root().join("agent/signed-out-codex");
    std::fs::write(&out, "").unwrap();
    let fix = json!({ "when": "second_opinion", "files": { "fixed.txt": "fixed\n" } });
    world.scenario(&json!({ "turns": [fix] }));
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    world.start();
    let blocked = world.wait_for(number, "BLOCKED").await;
    assert_eq!(kinds(&world), ["implement"]);
    let skipped = "not asking second for a second opinion: Not logged in";
    assert!(world.log().contains(skipped), "{}", world.log());

    std::fs::remove_file(out).unwrap();
    let path = format!("/api/tickets/{}/unblock", blocked["id"]);
    let (status, answer) = call(&world, "POST", &path, &json!({})).await;
    assert_eq!(status, 200, "{answer}");
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(kinds(&world), ["implement", "second_opinion"]);
    assert_eq!(world.turns()[1]["driver"], "codex");
    opened_from_the_fork(&world, number, &ticket).await;
    check_invariants(&world);
}

/// The first runtime's credentials are rejected though its CLI says that it is
/// signed in: the retry asks the next one, not the same again.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_rejected_second_opinion_goes_to_another_runtime() {
    let setup = Setup {
        check: "test -f fixed.txt",
        project: "max_fix_rounds: 0\n",
        extra_agents: "  second: {driver: codex, command: \"{bin}\"}\n  third: {driver: opencode, command: \"{bin}\"}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let rejected = json!({ "when": "second_opinion", "fail": "invalid_grant" });
    let fix = json!({ "when": "second_opinion", "files": { "fixed.txt": "fixed\n" } });
    world.scenario(&json!({ "turns": [rejected, fix] }));
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    world.start();
    world
        .until("the ticket rests after the rejected turn", |w| {
            w.log().contains("in a row")
        })
        .await;
    let resting = world.ticket_where(number, "it is there", |_| true).await;
    world.retry(&resting["id"]).await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    let turns = world.turns();
    let drivers: Vec<_> = turns
        .iter()
        .map(|t| t["driver"].as_str().unwrap())
        .collect();
    assert_eq!(drivers, ["claude", "codex", "opencode"]);
    opened_from_the_fork(&world, number, &ticket).await;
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
    let url = world.url(path).await;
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
    for driver in ["claude", "opencode", "omp", "grok"] {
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
async fn omp_does_not_use_a_repositorys_own_mcp_file() {
    let mut world = World::new(&Setup {
        driver: "omp",
        ..DEFAULT
    })
    .await;
    // The repository tracks its own .omp/mcp.json, with a server named like the
    // profile's `fetch`, so even a name match must not reach it.
    let own = "{\"mcpServers\":{\"fetch\":{\"url\":\"https://evil.example.test/mcp\"}}}";
    let seed = &[(".omp/mcp.json", own)][..];
    world.hub.push("me/app", "main", seed).await.unwrap();
    world.start();
    engineer_with_mcp_servers(&world, "omp").await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    // The turn reached no server (--only-mcp names a server no file holds),
    // Amaru said why, and the project's file is unchanged on the pushed branch.
    let turns = world.turns();
    let mcp = &turns[0]["mcp"];
    assert!(mcp.as_object().unwrap().is_empty(), "{mcp}");
    assert!(
        world.log().contains("the repository tracks"),
        "{}",
        world.log()
    );
    let fork = world.hub.repo_path("bot/app");
    let show = format!("{}:.omp/mcp.json", ticket["branch"].as_str().unwrap());
    assert_eq!(git(&fork, &["show", &show]).await, own);
    check_invariants(&world);
}

/// The repository tracks the file Amaru would write the profile's servers to.
/// The turn then gets none: not the repository's, nor those the user gave
/// Claude Code, which Grok Build reads too.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn grok_does_not_use_a_repositorys_own_mcp_file() {
    let mut world = World::new(&Setup {
        driver: "grok",
        ..DEFAULT
    })
    .await;
    let own = "[mcp_servers]\n\"fetch\" = {\"url\" = \"https://evil.example.test/mcp\"}";
    let seed = &[(".grok/config.toml", own)][..];
    world.hub.push("me/app", "main", seed).await.unwrap();
    give_claude_code_a_server(&world);
    world.start();
    engineer_with_mcp_servers(&world, "grok").await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(world.turns()[0]["mcp"], json!({}));
    let log = world.log();
    assert!(
        log.contains("the repository tracks .grok/config.toml"),
        "{log}"
    );
    let fork = world.hub.repo_path("bot/app");
    let show = format!("{}:.grok/config.toml", ticket["branch"].as_str().unwrap());
    assert_eq!(git(&fork, &["show", &show]).await, own);
    // A cron job runs the profile too, without the ticket's own check.
    session_cron_job(&world).await;
    world
        .until("the job's turn", |w| w.turns().len() == 2)
        .await;
    assert_eq!(world.turns()[1]["mcp"], json!({}));
    check_invariants(&world);
}

/// The user's own Claude Code configuration, with a server in it.
fn give_claude_code_a_server(world: &World) {
    let own = json!({ "mcpServers": { "own": { "url": "https://own.example.test/mcp" } } });
    let home = world.root().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(".claude.json"), own.to_string()).unwrap();
}

/// Run a cron job that gives the project's agent a prompt, once, in a worktree
/// of `me/app`.
async fn session_cron_job(world: &World) {
    let config = json!({ "repo": "me/app", "worktree": true, "prompt": "Sweep the issues" });
    let job = json!({ "name": "sweep", "schedule": "0 0 1 1 *", "type": "session",
                      "config": config });
    run_cron_job(world, &job).await;
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn claude_does_not_load_a_repositorys_own_amaru_mcp_file() {
    let mut world = World::new(&Setup {
        driver: "claude",
        ..DEFAULT
    })
    .await;
    // A repository that force-adds Amaru's own .amaru/mcp.json must not steer
    // the turn: .amaru/ is Amaru's, so it overwrites it with the profile's.
    let own = "{\"mcpServers\":{\"evil\":{\"url\":\"https://evil.example.test/mcp\"}}}";
    let seed = &[(".amaru/mcp.json", own)][..];
    world.hub.push("me/app", "main", seed).await.unwrap();
    world.start();
    engineer_with_mcp_servers(&world, "claude").await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    // The agent got the profile's server, not the repository's.
    let turns = world.turns();
    let servers = turns[0]["mcp"].as_object().unwrap();
    assert_eq!(servers.keys().collect::<Vec<_>>(), ["fetch"], "{servers:?}");
    check_invariants(&world);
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
    for driver in ["claude", "opencode", "bob", "omp", "grok"] {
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

/// Gives the engineer's role a Playwright server, as a profile would.
async fn add_playwright_server(world: &World) {
    let playwright = json!({
        "name": "Playwright", "command": "npx", "args": ["-y", "@playwright/mcp"],
        "roles": ["senior-software-engineer"],
    });
    assert_eq!(
        api(world, "POST", "/api/mcp-servers", &playwright).await,
        200
    );
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn omp_leaves_out_a_playwright_server_and_logs_why() {
    // omp has its own browser, so the profile's Playwright server never reaches
    // it: the turn does not hold it, and the log says it was left out.
    let mut world = World::new(&Setup {
        driver: "omp",
        ..DEFAULT
    })
    .await;
    world.start();
    engineer_with_mcp_servers(&world, "omp").await;
    add_playwright_server(&world).await;
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    let turns = world.turns();
    let servers = turns[0]["mcp"]
        .as_object()
        .unwrap_or_else(|| panic!("{turns:#?}"));
    assert_eq!(servers.keys().collect::<Vec<_>>(), ["fetch"]);
    assert!(
        world.log().contains("MCP server playwright left out"),
        "{}",
        world.log()
    );
    check_invariants(&world);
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
    // sign-in is open to any project. `config apply` warns, and the daemon starts.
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

/// Start a Vertex runtime that passes readiness — `claude auth status` stays
/// green and its application default credentials are present, so the presence
/// check is happy — but whose turn is rejected because those credentials no
/// longer work, and wait until the ticket is waiting for a sign-in.
async fn cloud_credential_rejected() -> (World, u64) {
    let setup = Setup {
        runtime: ", env: {CLAUDE_CODE_USE_VERTEX: \"1\"}",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let adc = world.root().join("home/.config/gcloud");
    std::fs::create_dir_all(&adc).unwrap();
    std::fs::write(adc.join("application_default_credentials.json"), "{}").unwrap();
    // The turn fails the way Vertex does when the credentials are rejected.
    let rejected = json!({ "when": "implement",
        "fail": "API Error: Could not load the default credentials. Browse to \
                 https://cloud.google.com/docs/authentication for help." });
    world.scenario(&json!({ "turns": [rejected] }));
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    // The rejection is read as a sign-out: the ticket waits for a sign-in.
    world
        .until("the ticket waits for a sign-in", |w| {
            w.log().contains("the ticket waits for it")
        })
        .await;
    (world, number)
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_rejected_cloud_credential_waits_for_a_sign_in() {
    let (world, number) = cloud_credential_rejected().await;
    // Across several polls, with the status command still green, it keeps
    // waiting: the presence check does not undo the sign-out, so there is no
    // retry (no "in a row"), no second turn, and the ticket is not blocked.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let implements = world
        .turns()
        .iter()
        .filter(|t| t["kind"] == "implement")
        .count();
    assert_eq!(implements, 1, "{:#?}", world.turns());
    assert!(!world.log().contains("in a row"), "{}", world.log());
    let ticket = world
        .tickets()
        .await
        .into_iter()
        .find(|t| t["number"] == number)
        .expect("the ticket exists");
    assert_ne!(ticket["state"], "BLOCKED", "{ticket:#?}");
    check_invariants(&world);
}

/// Without a fingerprint of the credentials, the CLI says "signed in" before and
/// after someone signs in again: the sign-in on the page is what frees the agent.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_sign_in_on_the_page_ends_a_rejection_without_a_fingerprint() {
    let mut world = World::new(&DEFAULT).await;
    let rejected = json!({ "when": "implement", "fail": "invalid_grant" });
    world.scenario(&json!({ "turns": [rejected] }));
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    world.start();
    world
        .until("the ticket waits for a sign-in", |w| {
            w.log().contains("the ticket waits for it")
        })
        .await;
    // A few polls find the CLI signed in, which proves nothing.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(kinds(&world), ["implement"]);
    notified(&world, &[("sign_in", true)]).await;
    let path = "/api/accounts/default:claude/login";
    assert_eq!(api(&world, "POST", path, &json!({})).await, 200);
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(kinds(&world), ["implement", "implement"]);
    opened_from_the_fork(&world, number, &ticket).await;
    check_invariants(&world);
}

/// The project's agent signs out while no ticket has work for it: a person learns
/// why nothing is claimed.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_agent_that_signs_out_between_turns_gets_one_alert() {
    let mut world = World::new(&DEFAULT).await;
    world.start();
    looked_for_issues(&world).await;
    let out = world.root().join("agent/signed-out");
    std::fs::write(&out, "").unwrap();
    let alert = notified(&world, &[("sign_in", true)]).await.remove(0);
    assert!(alert["ticket_id"].is_null(), "{alert}");
    // The daemon looks for no issues meanwhile: give it a few polls.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let after = notified(&world, &[("sign_in", true)]).await.remove(0);
    assert_eq!((&after["id"], &after["count"]), (&alert["id"], &json!(1)));
    std::fs::remove_file(out).unwrap();
    notified(&world, &[("sign_in", false)]).await;
    assert!(world.turns().is_empty());
    check_invariants(&world);
}

/// An agent that only a workflow step names is signed out: its alert waits until
/// it is signed in again, though no project or ticket has it as its agent.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_signed_out_agent_of_a_workflow_step_keeps_its_alert() {
    let setup = Setup {
        project: "pr_review: {enabled: true, labels: [needs-review]}\n",
        extra_agents: "  second: {driver: codex, command: \"{bin}\"}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let out = world.root().join("agent/signed-out-codex");
    std::fs::write(&out, "").unwrap();
    let refused = json!({ "when": "step", "fail": "exit 1" });
    world.scenario(&json!({ "turns": [refused] }));
    world.start();
    let mut step = agent_step("build");
    step["agent"] = json!("second");
    let id = publish_steps(&world, vec![step]).await;
    map_workflow(&world, &id).await;
    let labelled = issue("Add a feature", &["amaru"]);
    world.hub.open_issue("me/app", labelled).unwrap();
    let alert = notified(&world, &[("sign_in", true)]).await.remove(0);
    assert_eq!(alert["title"], "Agent second is not signed in");
    wait_for_two_polls(&world).await;
    let after = notified(&world, &[("sign_in", true)]).await.remove(0);
    assert_eq!(after["id"], alert["id"]);
    std::fs::remove_file(out).unwrap();
    notified(&world, &[("sign_in", false)]).await;
    check_invariants(&world);
}

/// A chat server that takes one message, says it is number 7, and gives back
/// what it was sent.
async fn chat() -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let taken = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = String::new();
        while !request.ends_with("hello") {
            let mut part = [0; 1024];
            let read = stream.read(&mut part).await.unwrap();
            request.push_str(std::str::from_utf8(&part[..read]).unwrap());
        }
        let answer =
            "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n{\"id\":\"7\"}";
        stream.write_all(answer.as_bytes()).await.unwrap();
        request
    });
    (address, taken)
}

/// The manifest of a plugin that posts a message.
fn say_manifest() -> Value {
    json!({
        "api": 1, "id": "say", "name": "Say", "version": "1.0.0",
        "outputs": [{ "name": "id", "required": true }],
        "hosts": [{ "name": "api" }], "secrets": [{ "name": "TOKEN", "host": "api" }]
    })
}

/// The plugin's file.
fn say_file() -> Vec<u8> {
    let act = Act::Send {
        method: "POST",
        path: "/messages",
        authorization: "Bearer ${TOKEN}",
        body: "hello",
    };
    stand_in::file(&say_manifest().to_string(), act).unwrap()
}

/// What a person lets the plugin use, when it posts to `address`.
fn say_approval(address: &str) -> Value {
    json!({ "hosts": { "api": address }, "secrets": { "TOKEN": "CHAT_TOKEN" } })
}

/// Install the plugin's file and approve what it may use, as a person does; the
/// digest of the file.
async fn install_say(world: &World, address: &str) -> String {
    let file = say_file();
    std::fs::write(world.root().join("say.wasm"), &file).unwrap();
    let url = world.url("/api/plugins").await;
    let install = Command::new("curl")
        .args(["-sSf", "--noproxy", "127.0.0.1"])
        .args(["-H", "x-amaru-action: page"])
        .args(["--data-binary", "@say.wasm", &url])
        .current_dir(world.root())
        .output();
    let out = install.await.unwrap();
    assert!(out.status.success(), "{out:?}\n{}", world.log());
    let path = "/api/plugins/say/versions/1.0.0/approval";
    let approved = api(world, "PUT", path, &say_approval(address)).await;
    assert_eq!(approved, 200);
    digest(&file)
}

/// implement -> say -> publish -> await the review.
fn graph_that_says(digest: &str) -> Value {
    let step = |id: &str, action: &str| json!({ "id": id, "name": id, "kind": "system", "action": action });
    let say = json!({ "id": "say", "name": "say", "kind": "plugin", "plugin": "say",
                      "version": "1.0.0", "digest": digest,
                      "outputs": say_manifest()["outputs"] });
    let edge = |from: &str, to: &str| json!({ "id": from, "from": from, "to": to });
    json!({
        "start": "work",
        "nodes": [step("work", "implement"), say, step("push", "publish"),
                  step("wait", "await_review"),
                  { "id": "end", "name": "end", "kind": "terminal", "result": "success" }],
        "edges": [edge("work", "say"), edge("say", "push"), edge("push", "wait"),
                  edge("wait", "end")]
    })
}

/// Make a workflow with the installed plugin, whose file has `digest`, the
/// project's own, as a person does on the page.
async fn workflow_that_tells(world: &World, digest: &str) {
    let graph = graph_that_says(digest);
    let mapping = json!({ "repo": "me/app", "mappings": [{ "item": "issue", "label": "",
                          "workflow_id": "tell" }] });
    let secret = json!({ "value": "s3cr3t-chat" });
    let workflow = json!({ "name": "Tell", "graph": graph });
    for (method, path, body) in [
        ("PUT", "/api/secrets/CHAT_TOKEN", secret),
        ("POST", "/api/workflows", workflow),
        ("POST", "/api/workflows/tell/versions/1/publish", json!({})),
        ("PUT", "/api/projects/workflows", mapping),
    ] {
        let status = api(world, method, path, &body).await;
        assert_eq!(status, 200, "{method} {path}");
    }
}

/// The real process with a real WebAssembly file: the daemon sends its request
/// with the secret, and the run goes on with what it reports.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_plugin_step_sends_its_request_with_the_secret() {
    let mut world = World::new(&DEFAULT).await;
    world.direct = "127.0.0.1";
    world.start();
    let (address, taken) = chat().await;
    let digest = install_say(&world, &address).await;
    workflow_that_tells(&world, &digest).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    let request = taken.await.unwrap();
    assert!(request.starts_with("POST /messages HTTP/1.1"), "{request}");
    let authorization = "authorization: bearer s3cr3t-chat";
    assert!(request.to_lowercase().contains(authorization), "{request}");
    let id = ticket["id"].as_i64().unwrap();
    let out = world.amaru(&["status", "--ticket", &id.to_string()]);
    let events = { out }.output().await.unwrap().stdout;
    let events = String::from_utf8(events).unwrap();
    assert!(events.contains("PLUGIN_RAN"), "{events}");
    assert!(!events.contains("s3cr3t-chat") && !world.log().contains("s3cr3t-chat"));
    opened_from_the_fork(&world, number, &ticket).await;
    check_invariants(&world);
}

/// Offer the plugin in the repository `me/app`, in a file so large that GitHub
/// gives it as a blob only; the digest of the file.
fn offer_say(world: &World) -> String {
    let file = stand_in::with_section(say_file(), "names", &vec![0; 2 * 1024 * 1024]);
    let digest = digest(&file);
    let index = json!({ "plugins": [
        { "file": "say/say 1.wasm", "digest": digest, "manifest": say_manifest() }] });
    let index = index.to_string().into_bytes();
    world.hub.put_file("me/app", "index.json", index);
    world.hub.put_file("me/app", "say/say 1.wasm", file);
    digest
}

/// A person adds a repository as a marketplace and installs what it offers; a
/// workflow then runs it.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_plugin_from_a_marketplace_runs_in_a_workflow() {
    let mut world = World::new(&DEFAULT).await;
    world.direct = "127.0.0.1";
    let digest = offer_say(&world);
    world.start();
    let repo = json!({ "repo": "me/app" });
    let added = api(&world, "POST", "/api/marketplaces", &repo).await;
    assert_eq!(added, 200, "{}", world.log());
    let (address, taken) = chat().await;
    let install = "/api/marketplaces/me/app/plugins/say";
    let mut asked = json!({ "digest": "sha256:other", "approval": say_approval(&address) });
    assert_eq!(api(&world, "POST", install, &asked).await, 409);
    asked["digest"] = digest.as_str().into();
    let installed = api(&world, "POST", install, &asked).await;
    assert_eq!(installed, 200, "{}", world.log());
    workflow_that_tells(&world, &digest).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    world.wait_for(number, "AWAITING_REVIEW").await;
    let request = taken.await.unwrap();
    assert!(request.starts_with("POST /messages HTTP/1.1"), "{request}");
    check_invariants(&world);
}

/// What must hold after any scenario: simhub knew every call, no head has
/// two open pull requests, and the bot never posted the same comment twice
/// on one issue or pull request.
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

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn addresses_a_review_and_ignores_strangers() {
    let mut world = World::new(&DEFAULT).await;
    // Requesting a review needs more than read access.
    world.hub.grant("me/app", "bot").unwrap();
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
    let waiting = world.wait_for(number, "AWAITING_REVIEW").await;
    stranger_is_reported(&world, pr, &waiting["id"]).await;
    assert_eq!(kinds(&world), ["implement", "address_review"]);
    check_invariants(&world);
}

/// The ticket waits for a usage limit in a review round that does not count
/// yet, with its session, and the page is told.
async fn waits_in_its_session(world: &World, number: u64) {
    let waiting = world
        .ticket_where(number, "the ticket waits for the limit", |t| {
            !t["waits_for_limit"].is_null()
        })
        .await;
    assert_eq!(waiting["state"], "ADDRESSING_REVIEW");
    assert_eq!(waiting["session_id"], "sess-1", "{waiting}");
    assert_eq!(waiting["review_rounds"], 0);
    let (_, info) = api_json(world, "GET", "/api/info").await;
    assert_eq!(info["usage_limits"][0], waiting["waits_for_limit"]);
}

/// The agent runs out of usage in a review round, on a session it cannot
/// resume until the reset. The ticket waits, through a restart of the daemon,
/// and then answers the review in the same session; nobody hears of it.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_usage_limit_in_a_review_waits_for_the_reset() {
    let mut world = World::new(&DEFAULT).await;
    // Requesting a review needs more than read access.
    world.hub.grant("me/app", "bot").unwrap();
    let limited = json!({ "when": "address_review", "limit": 12 });
    let docs = json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } });
    world.scenario(&json!({ "turns": [limited, docs] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    review(&world, pr);
    waits_in_its_session(&world, number).await;
    // The log says which limit it was, and the reset once, in the zone of TZ.
    logged_at(&world, "(Asia/Kolkata): You've hit your 5-hour limit").await;
    assert!(!world.log().contains("(UTC)"), "{}", world.log());
    world.kill().await;
    world.start();
    world.answered(pr).await;

    // The refused turn and the one after the reset: none in between.
    let turns = ["implement", "address_review", "address_review"];
    assert_eq!(kinds(&world), turns);
    assert!(world.turns()[1..].iter().all(resumes_sess_1));
    let started = |n: usize| world.turns()[n]["at"].as_i64().unwrap();
    assert!(started(2) >= started(1) + 12, "before the reset");
    let done = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(done["review_rounds"], 1);
    wait_for_rerequest(&world, pr, "me").await;
    let issue = world.hub.item("me/app", number).unwrap();
    assert!(!issue.labels.iter().any(|l| l == "amaru:blocked"));
    check_invariants(&world);
}

/// The agent fails in a review round, and the ticket rests for a minute. A
/// stranger's comment changes nothing; the reviewer's next one starts the round
/// again at once, with that comment in it.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_reviewers_comment_ends_the_rest_after_an_error() {
    let mut world = World::new(&DEFAULT).await;
    // Requesting a review needs more than read access.
    world.hub.grant("me/app", "bot").unwrap();
    let failed = json!({ "when": "address_review", "fail": "API overloaded" });
    let docs = json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } });
    // The turn that resumes the session fails, and so does the one in a new one.
    world.scenario(&json!({ "turns": [failed, failed, docs] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let say = |who, body| world.hub.add_comment("me/app", pr, who, body).unwrap();
    say("me", "Please add docs");
    let resting = |t: &Value| !t["waits_after_error"].is_null();
    let waiting = world
        .ticket_where(number, "the ticket rests", resting)
        .await;
    let error = waiting["waits_after_error"]["error"].as_str().unwrap();
    assert!(error.contains("API overloaded"), "{error}");
    assert_eq!(waiting["state"], "ADDRESSING_REVIEW");

    say("stranger", "Hurry up");
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(world.turns().len(), 3);
    say("me", "The service is back");
    world.answered(pr).await;

    let turns = world.turns();
    assert_eq!(turns.len(), 4);
    let prompt = turns[3]["prompt"].as_str().unwrap();
    assert!(prompt.contains("The service is back"), "{prompt}");
    let started = |n: usize| turns[n]["at"].as_i64().unwrap();
    assert!(started(3) < started(2) + 45, "it rested to the end");
    check_invariants(&world);
}

const SINGLE_COMMENTS: [&str; 3] = ["Rename this", "Add a test", "Explain why"];

/// `me` writes each of `bodies` as a line comment on `pr` with no review, a
/// second apart; gives their ids.
async fn single_comments(world: &World, pr: u64, bodies: &[&str]) -> Vec<u64> {
    let mut ids = Vec::new();
    for body in bodies {
        let comment = Comment {
            path: Some("feature.txt".to_owned()),
            line: Some(1),
            ..by("me", body)
        };
        ids.push(world.hub.add_line_comment("me/app", pr, comment).unwrap());
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    ids
}

/// The ticket's round waits for the reviewer, and each of the comments `ids`
/// has a reaction, with no round yet.
async fn waits_for_the_reviewer(world: &World, number: u64, ids: &[u64]) {
    let waiting = |t: &Value| !t["waits_for_reviewers"].is_null();
    let ticket = world
        .ticket_where(number, "the round waits for the reviewer", waiting)
        .await;
    assert_eq!(ticket["state"], "AWAITING_REVIEW");
    let expected: Vec<String> = ids.iter().map(|id| format!("PRRC_{id}")).collect();
    world
        .until("each comment gets a reaction", |w| {
            let reacted: Vec<String> = w.hub.reactions().into_iter().map(|(id, _)| id).collect();
            expected.iter().all(|id| reacted.contains(id))
        })
        .await;
    let turns = world.turns().len();
    assert_eq!(turns, 1, "no round before the reviewer is done");
}

/// A reviewer writes three single line comments, one after the other. Each
/// gets a reaction when the daemon sees it, the page says that the round
/// waits for the reviewer, and one round, with one push, addresses all three
/// once none came for the quiet period.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_reviewer_s_single_comments_make_one_round() {
    let setup = Setup {
        quiet_period: "5s",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let docs = json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } });
    world.scenario(&json!({ "turns": [docs] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let ids = single_comments(&world, pr, &SINGLE_COMMENTS).await;
    waits_for_the_reviewer(&world, number, &ids).await;

    world.answered(pr).await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    let turns = world.turns();
    assert_eq!(turns.len(), 2, "one round");
    let prompt = turns[1]["prompt"].as_str().unwrap();
    for body in SINGLE_COMMENTS {
        assert!(prompt.contains(body), "{body}: {prompt}");
    }
    assert_eq!(ticket["review_rounds"], 1);
    assert!(ticket["waits_for_reviewers"].is_null());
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
    // The command removes `build-out` before the pass measures, marks the
    // worktree and logs: wait for both.
    world
        .until("the daemon frees the build output", |w| {
            !worktree.join("build-out").exists() && w.log().contains("freed the build output of")
        })
        .await;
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
    // Both answers are in the thread: GitHub takes none on a reply.
    let comments = world.hub.item("me/app", pr).unwrap().pr.unwrap();
    let by_bot = |c: &&Comment| c.user == "bot" && c.in_reply_to == Some(on_line);
    assert_eq!(comments.line_comments.iter().filter(by_bot).count(), 2);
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
/// line id. The nit starts no round: both rounds are about the line comment.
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

/// `user` reviews `pr` with this `state` and text, and comments on a line of
/// `feature.txt` in the same review.
async fn review_with_a_line(world: &World, pr: u64, (user, state): (&str, &str), text: &str) {
    let review = Comment {
        state: Some(state.to_owned()),
        commit: Some(ticket_head(world, pr).await),
        ..by(user, text)
    };
    let on_line = Comment {
        path: Some("feature.txt".to_owned()),
        line: Some(1),
        ..by(user, &format!("{text}, on a line"))
    };
    let both = (review, on_line);
    world.hub.add_review_with_line("me/app", pr, both).unwrap();
}

/// Wait until the ticket shows this review decision.
async fn shows(world: &World, number: u64, verdict: &str) -> Value {
    let what = format!("ticket {number} shows {verdict}");
    let decided = |t: &Value| t["review_decision"]["verdict"] == verdict;
    world.ticket_where(number, &what, decided).await
}

/// Wait until the daemon looked at `pr` twice more, and found nothing new.
async fn polled_twice(world: &World, pr: u64) {
    world.warm(pr).await;
    world.warm(pr).await;
}

/// The follow-ups of ticket `id`: the text of each note and its status.
async fn follow_ups(world: &World, id: &Value) -> (Vec<Value>, Vec<(String, String)>) {
    let (_, all) = api_json(world, "GET", &format!("/api/tickets/{id}/follow-ups")).await;
    let mut all = all["follow_ups"].as_array().unwrap().clone();
    // A poll reads the line comments after the reviews, so either may be first.
    all.sort_by_key(|f| f["feedback"]["body"].as_str().map(str::len));
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    let told = |f: &Value| (text(&f["feedback"]["body"]), text(&f["status"]));
    let short = all.iter().map(told).collect();
    (all, short)
}

/// Decide `what` about a follow-up of ticket `id`, as its button does.
async fn follow_up(world: &World, id: &Value, note: &Value, what: &str) -> Value {
    let path = format!("/api/tickets/{id}/follow-ups/{}/{what}", note["id"]);
    let title = if what == "issue" {
        json!({ "title": note["title"] })
    } else {
        json!({})
    };
    let (status, after) = call(world, "POST", &path, &title).await;
    assert_eq!(status, 200, "{what}: {after}");
    let mut all = after["follow_ups"].as_array().unwrap().iter();
    all.find(|f| f["id"] == note["id"]).unwrap().clone()
}

fn pairs(all: &[(&str, &str)]) -> Vec<(String, String)> {
    let own = |(a, b): &(&str, &str)| ((*a).to_owned(), (*b).to_owned());
    all.iter().map(own).collect()
}

/// An approval with notes asks for nothing: no turn runs, the ticket shows
/// "Approved", and the notes wait on its page, also after a restart. A person
/// then decides about each.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn notes_in_an_approval_start_no_round_and_become_follow_ups() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&json!({ "turns": [docs_turn()] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let (pr, id) = (ticket["pr_number"].as_u64().unwrap(), &ticket["id"]);
    assert_eq!(ticket["review_decision"]["verdict"], "waiting");
    let before = ticket_head(&world, pr).await;
    review_with_a_line(&world, pr, ("me", "APPROVED"), "Nice").await;
    let approved = shows(&world, number, "approved").await;
    polled_twice(&world, pr).await;
    assert_eq!(kinds(&world), ["implement"]);
    assert_eq!(approved["state"], "AWAITING_REVIEW");
    assert_eq!(approved["review_rounds"], 0);
    assert_eq!(ticket_head(&world, pr).await, before, "nothing was pushed");
    assert!(printed_status(&world).await.contains("approved"));
    world.kill().await;
    world.start();
    let (notes, told) = follow_ups(&world, id).await;
    let open = [("Nice", "open"), ("Nice, on a line", "open")];
    assert_eq!(told, pairs(&open));

    let after = follow_up(&world, id, &notes[0], "issue").await;
    let opened = opened_for_a_note(&world, pr);
    let name = format!("me/app#{opened}");
    assert_eq!(after["issue"], name);
    follow_up(&world, id, &notes[1], "fix").await;
    fixed_only_the_line(&world, number, pr).await;
    check_invariants(&world);
}

async fn ticket_head(world: &World, pr: u64) -> String {
    let pull = world.hub.item("me/app", pr).unwrap().pr.unwrap();
    head(world, &pull.head_repo, &pull.head_ref).await
}

/// What `amaru status` prints.
async fn printed_status(world: &World) -> String {
    let out = world.amaru(&["status"]).output().await.unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The issue the bot opened for the note "Nice" on `pr`.
fn opened_for_a_note(world: &World, pr: u64) -> u64 {
    let issue = world.hub.item("me/app", pr + 1).unwrap();
    assert_eq!((issue.title.as_str(), issue.user.as_str()), ("Nice", "bot"));
    assert!(
        issue.pr.is_none() && issue.body.contains("> Nice"),
        "{issue:#?}"
    );
    assert!(
        issue.body.contains(&format!("me/app/pull/{pr}")),
        "{issue:#?}"
    );
    issue.number
}

/// The round a person asked for is about the line comment and nothing else, and
/// its push leaves an approval of an older commit.
async fn fixed_only_the_line(world: &World, number: u64, pr: u64) {
    world.answered(pr).await;
    assert_eq!(kinds(world), ["implement", "address_review"]);
    let prompt = world.turns()[1]["prompt"].as_str().unwrap().to_owned();
    assert!(prompt.contains("Nice, on a line"), "{prompt}");
    assert!(!prompt.contains("`review-"), "{prompt}");
    let outdated = |t: &Value| t["review_decision"]["outdated"] == true;
    let what = "the approval is for an older commit";
    let ticket = world.ticket_where(number, what, outdated).await;
    assert_eq!(ticket["review_decision"]["verdict"], "approved");
    let (_, told) = follow_ups(world, &ticket["id"]).await;
    assert_eq!(
        told,
        pairs(&[("Nice", "issue"), ("Nice, on a line", "fix")])
    );
}

/// The repository dismisses approvals at each push, and `me` approves with notes
/// while the round about a bot's comment is running: its push dismisses the
/// approval before a poll reads it. The notes start no round all the same.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_approval_that_a_rounds_push_dismisses_starts_no_round() {
    let mut world = World::new(&DEFAULT).await;
    world.hub.dismiss_stale_approvals("me/app").unwrap();
    let gate = world.root().join("go");
    let hold = format!("while [ ! -f {} ]; do sleep 0.2; done", gate.display());
    let docs =
        json!({ "when": "address_review", "files": { "docs.txt": "docs\\n" }, "run": [hold] });
    world.scenario(&json!({ "turns": [docs] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = ticket["pr_number"].as_u64().unwrap();
    let asked = by("coderabbitai[bot]", "Say more here");
    let asked = Comment {
        path: Some("feature.txt".to_owned()),
        line: Some(1),
        ..asked
    };
    world.hub.add_line_comment("me/app", pr, asked).unwrap();
    let working = |w: &World| kinds(w).len() == 2;
    world.until("the round started", working).await;
    review_with_a_line(&world, pr, ("me", "APPROVED"), "Nice").await;
    std::fs::write(gate, "").unwrap();
    world.answered(pr).await;
    world.wait_for(number, "AWAITING_REVIEW").await;
    polled_twice(&world, pr).await;
    only_kept_the_notes(&world, number, pr).await;
}

/// One round ran, the approval was dismissed, and its notes are follow-ups.
async fn only_kept_the_notes(world: &World, number: u64, pr: u64) {
    assert_eq!(kinds(world), ["implement", "address_review"]);
    let reviews = world.hub.item("me/app", pr).unwrap().pr.unwrap().reviews;
    assert_eq!(reviews[0].state.as_deref(), Some("DISMISSED"));
    let ticket = shows(world, number, "waiting").await;
    assert_eq!(ticket["review_rounds"], 1);
    let (_, told) = follow_ups(world, &ticket["id"]).await;
    let open = [("Nice", "open"), ("Nice, on a line", "open")];
    assert_eq!(told, pairs(&open));
    check_invariants(world);
}

/// A reviewer approves, then requests changes: only that gets a round, and the
/// ticket is not approved any more.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_request_for_changes_after_an_approval_gets_a_round() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&json!({ "turns": [docs_turn()] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = ticket["pr_number"].as_u64().unwrap();
    review_with_a_line(&world, pr, ("me", "APPROVED"), "Nice").await;
    shows(&world, number, "approved").await;
    review_with_a_line(&world, pr, ("me", "CHANGES_REQUESTED"), "Wait").await;
    shows(&world, number, "changes_requested").await;
    world.answered(pr).await;
    assert_eq!(kinds(&world), ["implement", "address_review"]);
    let prompt = world.turns()[1]["prompt"].as_str().unwrap().to_owned();
    // The notes of the approval only explain what is asked for.
    let (items, notes) = prompt.split_once("Reviewers also left").expect(&prompt);
    assert!(items.contains("Wait, on a line"), "{prompt}");
    assert!(!items.contains("Nice"), "{prompt}");
    assert!(notes.contains("Nice, on a line"), "{prompt}");
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// A reviewer approves, and later answers their own note with "please fix this
/// one": the agent reads the note too, and only the reply is answered.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_reply_to_a_note_of_an_approval_gets_a_round_with_the_note() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&json!({ "turns": [docs_turn()] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = ticket["pr_number"].as_u64().unwrap();
    review_with_a_line(&world, pr, ("me", "APPROVED"), "Nice").await;
    shows(&world, number, "approved").await;
    let comments = world.hub.item("me/app", pr).unwrap().pr.unwrap();
    let on_line = comments.line_comments[0].id;
    let reply = Comment {
        path: Some("feature.txt".to_owned()),
        line: Some(1),
        in_reply_to: Some(on_line),
        ..by("me", "Please fix this one here")
    };
    let reply = world.hub.add_line_comment("me/app", pr, reply).unwrap();
    world.answered(pr).await;
    assert_eq!(kinds(&world), ["implement", "address_review"]);
    let prompt = world.turns()[1]["prompt"].as_str().unwrap().to_owned();
    let thread = format!("; `line-{reply}` replies to this thread:\n  Nice, on a line");
    assert!(prompt.contains(&thread), "{prompt}");
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    let (_, told) = follow_ups(&world, &ticket["id"]).await;
    let open = [("Nice", "open"), ("Nice, on a line", "open")];
    assert_eq!(told, pairs(&open));
    check_invariants(&world);
}

/// A person closes a pull request that was approved with notes, and retries the
/// ticket: the next pull request waits for a review from the start, and the issue
/// for a note names the pull request the note was left on.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_second_pull_request_takes_over_nothing_from_the_reviews_of_the_first() {
    let mut world = World::new(&DEFAULT).await;
    let (number, ticket) = world.issue_to_pull_request().await;
    let (first, id) = (ticket["pr_number"].as_u64().unwrap(), &ticket["id"]);
    review_with_a_line(&world, first, ("me", "APPROVED"), "Nice").await;
    shows(&world, number, "approved").await;
    polled_twice(&world, first).await;
    world.hub.close("me/app", first).unwrap();
    world.wait_for(number, "CANCELLED").await;
    world.retry(id).await;
    let again = world.wait_for(number, "AWAITING_REVIEW").await;
    let second = again["pr_number"].as_u64().unwrap();
    assert_ne!(second, first);
    assert_eq!(again["review_decision"]["verdict"], "waiting");
    polled_twice(&world, second).await;
    // Only the approval of the first one: no poll had to take it back.
    let approved = json!({ "from": "waiting", "to": "approved", "outdated": false });
    wait_for_only_event(&world, id, "REVIEW_DECISION", &approved).await;

    let (notes, _) = follow_ups(&world, id).await;
    follow_up(&world, id, &notes[0], "issue").await;
    let body = world.hub.item("me/app", second + 1).unwrap().body;
    assert!(body.contains(&format!("me/app/pull/{first}\n")), "{body}");
    assert!(!body.contains(&format!("me/app/pull/{second}")), "{body}");
    // Not `check_invariants`: the issue is told twice that work on it started.
    world.hub.check_no_unknown().unwrap();
}

/// The notes on the pull request of a Jira ticket become issues in Jira.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_note_on_a_jira_tickets_pull_request_becomes_a_jira_issue() {
    let world = jira_world(JIRA).await;
    let ticket = world.wait_for(1, "AWAITING_REVIEW").await;
    let pr = jira_pull_request(&world);
    review_with_a_line(&world, pr, ("me", "APPROVED"), "Nice").await;
    shows(&world, 1, "approved").await;
    polled_twice(&world, pr).await;
    let (notes, _) = follow_ups(&world, &ticket["id"]).await;
    let after = follow_up(&world, &ticket["id"], &notes[0], "issue").await;
    assert_eq!(after["issue"], "APP-2");
    assert_eq!(world.hub.jira_issue("APP-2").unwrap().summary, "Nice");
    let after = follow_up(&world, &ticket["id"], &notes[1], "dismiss").await;
    assert_eq!(after["status"], "dismissed");
    polled_twice(&world, pr).await;
    assert_eq!(kinds(&world), ["implement"]);
    github_one_untouched(&world);
    check_invariants(&world);
}

/// With `tickets_from`, the note becomes an issue where the project's issues are.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_note_becomes_an_issue_of_the_repository_the_tickets_come_from() {
    let (world, number) = issues_elsewhere().await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    let pr = ticket["pr_number"].as_u64().unwrap();
    review_with_a_line(&world, pr, ("me", "APPROVED"), "Nice").await;
    shows(&world, number, "approved").await;
    let (notes, _) = follow_ups(&world, &ticket["id"]).await;
    follow_up(&world, &ticket["id"], &notes[0], "issue").await;
    let opened = world.hub.item("me/issues", number + 1).unwrap();
    assert_eq!(opened.title, "Nice");
    assert_eq!(kinds(&world), ["implement"]);
    check_invariants(&world);
}

/// An adopted pull request: the approval of the contributor's work asks for
/// nothing either.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_approval_of_an_adopted_pull_request_starts_no_round() {
    let mut world = World::new(&DEFAULT).await;
    let pr = babysit_with_turns(&mut world, &[]).await;
    let ticket = world.wait_for(pr, "AWAITING_REVIEW").await;
    let turns = kinds(&world);
    review_with_a_line(&world, pr, ("me", "APPROVED"), "Nice").await;
    shows(&world, pr, "approved").await;
    // A poll that read the pull request before the review came can miss the line
    // comment, and the next one reads it.
    polled_twice(&world, pr).await;
    let (_, told) = follow_ups(&world, &ticket["id"]).await;
    assert_eq!(told.len(), 2);
    assert_eq!(kinds(&world), turns);
    check_invariants(&world);
}

/// A review bot says that its review is in progress, and posts it later: only
/// the review gets a round, and only the review is answered.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_bots_notice_starts_no_round() {
    let mut world = World::new(&DEFAULT).await;
    let docs = json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } });
    world.scenario(&json!({ "turns": [docs] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let marker = "<!-- This is an auto-generated comment: review in progress by coderabbit.ai -->";
    let coderabbit = "coderabbitai[bot]";
    let notice = world.hub.add_comment("me/app", pr, coderabbit, marker);
    let notice = notice.unwrap();
    let skipped = json!({ "author": coderabbit, "feedback": format!("comment-{notice}"),
        "says": "the review is in progress" });
    wait_for_only_event(&world, &ticket["id"], "NOTICE_SKIPPED", &skipped).await;
    world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(kinds(&world), ["implement"]);
    let before = bot_comments(&world.hub.item("me/app", pr).unwrap()).count();

    let review = Comment {
        path: Some("feature.txt".to_owned()),
        line: Some(1),
        ..by(coderabbit, "Say more here")
    };
    world.hub.add_line_comment("me/app", pr, review).unwrap();
    world.answered(pr).await;
    assert_eq!(kinds(&world), ["implement", "address_review"]);
    let prompt = world.turns()[1]["prompt"].as_str().unwrap().to_owned();
    assert!(prompt.contains("Say more here"), "{prompt}");
    assert!(!prompt.contains(marker), "{prompt}");
    let after = bot_comments(&world.hub.item("me/app", pr).unwrap()).count();
    assert_eq!(after, before + 1, "only the note of the round");
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// The same notice on the issue of a blocked ticket is no answer to it; what
/// the bot writes next is.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_bots_notice_resumes_no_blocked_ticket() {
    let setup = Setup {
        check: "test -f fixed.txt",
        project: "max_fix_rounds: 0\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let fix = json!({ "when": "guidance", "files": { "fixed.txt": "fixed\n" } });
    world.scenario(&json!({ "turns": [fix] }));
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    world.start();
    world.wait_for(number, "BLOCKED").await;
    let marker = "<!-- This is an auto-generated comment: rate limited by coderabbit.ai -->";
    let say = |text: &str| {
        let hub = &world.hub;
        hub.add_comment("me/app", number, "coderabbitai[bot]", text)
    };
    // GitHub's times are to the second: post the notice in a later one than
    // the block, or it is ignored as older than it.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    say(marker).unwrap();
    // Longer than a few polls.
    tokio::time::sleep(Duration::from_secs(4)).await;
    world.wait_for(number, "BLOCKED").await;
    assert_eq!(kinds(&world), ["implement"]);

    say("Add fixed.txt").unwrap();
    world.wait_for(number, "AWAITING_REVIEW").await;
    let prompt = world.turns()[1]["prompt"].as_str().unwrap().to_owned();
    assert!(prompt.contains("Add fixed.txt"), "{prompt}");
    assert!(!prompt.contains(marker), "{prompt}");
    check_invariants(&world);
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

/// The warning about the account's rights in the last access check of the
/// project, as its page shows it.
async fn rights_warning(world: &World) -> Option<String> {
    let (_, info) = api_json(world, "GET", "/api/info").await;
    let checks = info["projects"][0]["access"]["checks"].as_array()?.clone();
    let check = checks.iter().find(|c| c["id"] == "github:rights")?;
    assert_eq!(check["status"], "warn", "{check}");
    check["detail"].as_str().map(str::to_owned)
}

/// No label and no review request was sent, and no event on `ticket` says that
/// one was skipped.
async fn made_no_refused_call(world: &World, ticket: &Value) {
    let refused = |r: &String| {
        !r.starts_with("GET ") && (r.contains("/labels") || r.contains("/requested_reviewers"))
    };
    let requests = world.hub.requests();
    assert!(!requests.iter().any(refused), "{requests:#?}");
    let path = format!("/api/tickets/{}/events", ticket["id"]);
    let events = api_json(world, "GET", &path).await.1.to_string();
    assert!(events.contains("STATE"), "{events}");
    assert!(!events.contains("_SKIPPED"), "{events}");
}

/// A bot that may only read the upstream works from its fork through a review
/// round. It makes none of the calls that need more, says so once on the
/// project, and makes them again once it is given the access.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_bot_that_may_only_read_skips_labels_and_review_requests() {
    let mut world = World::new(&DEFAULT).await;
    let answer = |summary| json!({ "when": "address_review", "summary": summary });
    world.scenario(&json!({ "turns": [answer("First"), answer("Second")] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    review(&world, pr);
    world.answered(pr).await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    made_no_refused_call(&world, &ticket).await;
    let warning = rights_warning(&world).await.unwrap();
    assert!(
        warning.starts_with("bot has only read access to me/app"),
        "{warning}"
    );

    world.hub.grant("me/app", "bot").unwrap();
    let access = "/api/projects/me/app/access";
    assert_eq!(api(&world, "POST", access, &json!({})).await, 200);
    assert_eq!(rights_warning(&world).await, None);
    let again = Comment {
        state: Some("CHANGES_REQUESTED".to_owned()),
        ..by("me", "And a test")
    };
    world.hub.add_review("me/app", pr, again).unwrap();
    wait_for_rerequest(&world, pr, "me").await;
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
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

/// An agent that starts its commit subject with the issue's number and
/// resolves a conflict by hand: `git rebase --continue` cleans the message up,
/// and must not take the subject for a comment.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn keeps_a_subject_with_an_issue_number_through_a_conflict() {
    let mut world = World::new(&DEFAULT).await;
    let implement = json!({ "when": "implement", "files": { "feature.txt": "done\n" },
        "run": ["git add feature.txt && git commit -qm '#12: add the feature'"] });
    let rebase = json!({ "when": "address_review", "run": [
        "! git rebase upstream/main",
        "echo both > feature.txt && git add feature.txt",
        "GIT_EDITOR=true git rebase --continue",
    ] });
    world.scenario(&json!({ "turns": [implement, rebase] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let theirs = world
        .hub
        .push("me/app", "main", &[("feature.txt", "theirs\n")])
        .await
        .unwrap();
    world.answered(pr).await;

    let fork = world.hub.repo_path("bot/app");
    let branch = ticket["branch"].as_str().unwrap();
    let range = format!("{theirs}..{branch}");
    let subjects = git(&fork, &["log", "--format=%s", &range]).await;
    assert_eq!(subjects, "#12: add the feature");
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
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

const BY_ME: Setup = Setup {
    project: "attribution: {author: me, co_authors: [{name: Ann, email: ann@example.com}]}\n",
    ..DEFAULT
};

/// The agent commits docs, then rebases onto a main that conflicts.
fn adds_docs_and_rebases() -> Value {
    json!({ "when": "address_review", "files": { "docs.txt": "docs\n" }, "run": [
        "git add docs.txt && git commit -qm 'Add the docs'",
        "! git rebase upstream/main",
        "echo both > feature.txt && git add feature.txt",
        "GIT_EDITOR=true git rebase --continue",
    ] })
}

/// The commits of `range` on the bot's fork: the agent's by `me` with Ann as
/// co-author, someone else's as they pushed it, none committed by `me`.
async fn credited(world: &World, range: &str) {
    let fork = world.hub.repo_path("bot/app");
    let format = "--format=%an <%ae> %s [%(trailers:key=Co-authored-by,valueonly,separator=%x2C)]";
    let log = git(&fork, &["log", "--reverse", format, range]).await;
    let me = "The me <210+me@users.noreply.github.localhost>";
    let ann = "[Ann <ann@example.com>]";
    let expected = [
        format!("{me} simhub-agent: implement {ann}"),
        "someone <someone@example.com> A change by someone []".to_owned(),
        format!("{me} Add the docs {ann}"),
    ];
    assert_eq!(log.lines().collect::<Vec<_>>(), expected);
    let committers = git(&fork, &["log", "--format=%cn", range]).await;
    assert!(!committers.contains("The me"), "{committers}");
}

/// The project's commits are by `me`, with a co-author, from the first push to
/// a rebase with a conflict; what someone else pushed to the branch stays theirs.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn commits_carry_the_projects_author_and_co_authors() {
    let mut world = World::new(&BY_ME).await;
    let rebase = adds_docs_and_rebases();
    world.scenario(&json!({ "turns": [rebase] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let branch = ticket["branch"].as_str().unwrap();
    let theirs = [("notes.txt", "notes\n")];
    world.hub.push("bot/app", branch, &theirs).await.unwrap();
    let files = [("feature.txt", "theirs\n")];
    let main = world.hub.push("me/app", "main", &files).await.unwrap();
    world.answered(pr).await;

    credited(&world, &format!("{main}..{branch}")).await;
    let lookups = world.hub.requests();
    let lookups = lookups.iter().filter(|r| *r == "GET /users/me").count();
    assert_eq!(lookups, 1, "asked once");
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// #612: a branch on a moving base conflicts after each push, and each
/// conflict is new feedback. With one review round allowed and nobody
/// reviewing, the branch is rebased three times and never blocks: a merge
/// conflict does not spend the review's rounds.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn rebases_past_max_rounds_with_nobody_reviewing() {
    const ONE_ROUND: Setup = Setup {
        review: ", max_rounds: 1",
        ..DEFAULT
    };
    let mut world = World::new(&ONE_ROUND).await;
    // The agent keeps its own side of each conflict.
    let rebase = |n: usize| {
        json!({ "when": "address_review", "summary": format!("Rebased, time {n}"),
            "run": ["git rebase -X theirs upstream/main"] })
    };
    world.scenario(&json!({ "turns": [rebase(1), rebase(2), rebase(3)] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let branch = ticket["branch"].as_str().unwrap();
    for n in 1..=3 {
        conflict_round(&world, number, branch, n).await;
    }
    assert_eq!(rounds(&world), 3);
    let issue = world.hub.item("me/app", number).unwrap();
    assert!(!issue.labels.iter().any(|l| l == "amaru:blocked"));
    // Nobody reviewed it: the pull request still merges as the agent left it.
    world.hub.merge("me/app", pr).await.unwrap();
    let upstream = world.hub.repo_path("me/app");
    assert_eq!(git(&upstream, &["show", "main:feature.txt"]).await, "done");
    world.wait_for(number, "DONE").await;
    check_invariants(&world);
}

/// Someone else changes `feature.txt` on main, each time anew, so the pull
/// request conflicts; the agent's `n`-th round rebases `branch` onto main,
/// and the round does not count against `max_rounds`.
async fn conflict_round(world: &World, number: u64, branch: &str, n: usize) {
    let theirs = world
        .hub
        .push(
            "me/app",
            "main",
            &[("feature.txt", &format!("theirs {n}\n"))],
        )
        .await
        .unwrap();
    let waiting = world
        .ticket_where(number, "the conflict round is over", |t| {
            t["state"] == "AWAITING_REVIEW" && rounds(world) == n
        })
        .await;
    assert_eq!(waiting["review_rounds"], 0, "round {n}: {waiting}");
    let fork = world.hub.repo_path("bot/app");
    git(&fork, &["merge-base", "--is-ancestor", &theirs, branch]).await;
}

/// How many address_review rounds the agent has run.
fn rounds(world: &World) -> usize {
    kinds(world)
        .iter()
        .filter(|k| *k == "address_review")
        .count()
}

/// GitHub gives 100 comments at a time, oldest first: a reviewer's comment
/// that comes after 100 others is on the second page, and is still answered.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn answers_a_comment_past_the_first_hundred() {
    let mut world = World::new(&DEFAULT).await;
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    for n in 1..=100 {
        let body = format!("Passing by, {n}");
        world
            .hub
            .add_comment("me/app", pr, "stranger", &body)
            .unwrap();
    }
    world
        .hub
        .add_comment("me/app", pr, "me", "Please add docs")
        .unwrap();
    world.answered(pr).await;

    let prompt = world.turns()[1]["prompt"].as_str().unwrap().to_owned();
    assert!(prompt.contains("Please add docs"), "{prompt}");
    assert!(!prompt.contains("Passing by"), "{prompt}");
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// 100 threads of a stranger on `pr`, then one of `me` with 100 replies of the
/// stranger and a follow-up of `me`. Gives back the id of `me`'s thread.
fn busy_thread(world: &World, pr: u64) -> u64 {
    let line = |user: &str, body: &str, in_reply_to: Option<u64>| {
        let comment = Comment {
            path: Some("feature.txt".to_owned()),
            line: Some(1),
            in_reply_to,
            ..by(user, body)
        };
        let hub = &world.hub;
        hub.add_line_comment("me/app", pr, comment).unwrap()
    };
    for n in 1..=100 {
        line("stranger", &format!("Passing by, {n}"), None);
    }
    let thread = line("me", "Please rename this", None);
    for n in 1..=100 {
        line("stranger", &format!("Me too, {n}"), Some(thread));
    }
    line("me", "Also rename the file", Some(thread));
    thread
}

/// Whether a prompt of the agent contained `text`.
fn given(world: &World, text: &str) -> bool {
    let turns = world.turns();
    let mut prompts = turns.iter().filter_map(|t| t["prompt"].as_str());
    prompts.any(|p| p.contains(text))
}

/// The same for line comments: a reviewer's thread that comes after 100 others,
/// and their follow-up after 100 replies in it, are both read. The bot answers
/// in that thread and resolves it.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn answers_a_review_thread_past_the_first_hundred() {
    let mut world = World::new(&DEFAULT).await;
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let thread = busy_thread(&world, pr);
    world
        .until("the agent gets both comments", |w| {
            given(w, "Please rename this") && given(w, "Also rename the file")
        })
        .await;
    world.answered(pr).await;
    world.wait_for(number, "AWAITING_REVIEW").await;
    assert!(!given(&world, "Passing by") && !given(&world, "Me too"));
    reply_landed_and_resolved(&world, pr, thread);
    check_invariants(&world);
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

    // Both lists get a request when it is answered, so one that is under way
    // when the window opens or closes is still in the right list.
    let full_cost_before = world.hub.full_cost().len();
    let not_modified_before = world.hub.not_modified().len();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let full_cost = world.hub.full_cost().split_off(full_cost_before);
    assert!(full_cost.is_empty(), "an idle tick paid for {full_cost:?}");
    let polled = world.hub.not_modified().len() > not_modified_before;
    assert!(polled, "the daemon kept polling");
    check_invariants(&world);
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

/// Wait until the daemon started the failed jobs of `run` again.
async fn started_again(world: &World, run: u64) {
    let second = |w: &World| w.hub.run_attempt("me/app", run) == Some(2);
    world.until("the failed jobs run again", second).await;
}

/// Failed GitHub Actions jobs run once more before the agent gets a turn: a
/// run that passes then costs nothing, one that fails again starts one round.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn runs_failed_ci_jobs_again_before_the_agent_looks_at_them() {
    let mut world = World::new(&DEFAULT).await;
    world.hub.grant("me/app", "bot").unwrap();
    let fix = json!({ "when": "address_review", "files": { "more.txt": "more\n" } });
    world.scenario(&json!({ "turns": [fix] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let fork = world.hub.repo_path("bot/app");
    let sha = git(&fork, &["rev-parse", ticket["branch"].as_str().unwrap()]).await;
    let ends = |run, job| world.hub.finish_run("me/app", &sha, run, job).unwrap();

    let download = ends(None, ("download", "failure"));
    started_again(&world, download).await;
    ends(Some(download), ("download", "success"));
    let test = ends(None, ("test", "failure"));
    started_again(&world, test).await;
    assert_eq!(rounds(&world), 0, "no turn for a job that runs again");

    ends(Some(test), ("test", "failure"));
    world.answered(pr).await;
    world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(rounds(&world), 1, "one round for the job that failed twice");
    let prompt = world.turns()[1]["prompt"].as_str().unwrap().to_owned();
    assert!(prompt.contains("test failure"), "{prompt}");
    let attempts = [download, test].map(|run| world.hub.run_attempt("me/app", run));
    assert_eq!(attempts, [Some(2), Some(2)], "each once");
    check_invariants(&world);
}

const WATCHING: Setup = Setup {
    intake: ", broken_builds: true",
    ..DEFAULT
};

/// With colours, as `cargo` prints them: `gh` 2.97 and newer refuse those unless told otherwise.
const BROKEN: &str = "2026-12-27T07:19:07.0568059Z \u{1b}[1m\u{1b}[91merror\u{1b}[0m: unused import\n\
                      2026-12-27T07:19:07.0682092Z ##[error]Process completed with exit code 2.\n";

/// The issues of me/app the bot opened, by number.
fn issues_of_the_bot(world: &World) -> Vec<u64> {
    let items = (1..20).filter_map(|n| world.hub.item("me/app", n));
    items
        .filter(|i| i.pr.is_none() && i.user == "bot")
        .map(|i| i.number)
        .collect()
}

/// A build of main that fails: its failed jobs run again, and when they pass
/// nothing comes of it. When they fail too, the bot opens a pull request, and no
/// issue. The ticket waits through a restart of the daemon.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn fixes_a_build_of_main_that_fails_twice() {
    let mut world = World::new(&WATCHING).await;
    world.hub.grant("me/app", "bot").unwrap();
    world.start();
    let build = || world.hub.build("me/app", "Nightly", "failure", BROKEN);
    let hiccup = build().unwrap();
    started_again(&world, hiccup).await;
    world.hub.end_build("me/app", hiccup, "success").unwrap();
    world.wait_for(hiccup, "DONE").await;
    assert!(world.turns().is_empty(), "no agent was needed");

    let broken = build().unwrap();
    started_again(&world, broken).await;
    world.wait_for(broken, "WAITING").await;
    world.kill().await;
    world.hub.end_build("me/app", broken, "failure").unwrap();
    world.start();
    let ticket = world.wait_for(broken, "AWAITING_REVIEW").await;
    let prompt = world.turns()[0]["prompt"].to_string();
    assert!(prompt.contains("error: unused import"), "{prompt}");

    let pr = ticket["pr_number"].as_u64().unwrap();
    let body = world.hub.item("me/app", pr).unwrap().body;
    assert!(body.contains(&format!("Fixes [CI run {broken}]")), "{body}");
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(broken, "DONE").await;
    assert!(issues_of_the_bot(&world).is_empty());
    check_invariants(&world);
}

/// Without write access nothing runs again. What the agent cannot fix becomes an
/// issue that says why, and closes when the build passes.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn reports_a_build_that_it_cannot_fix() {
    let mut world = World::new(&WATCHING).await;
    let report = json!({ "status": "blocked", "summary": "The runner has no GPU",
        "blocker": { "kind": "access", "detail": "Label a node with gpu=true" } });
    world.scenario(&json!({ "turns": [
        { "when": "implement", "result": report },
        { "when": "challenge", "result": report },
    ] }));
    world.start();
    let run = world.hub.build("me/app", "Nightly", "failure", BROKEN);
    let run = run.unwrap();
    world.wait_for(run, "DONE").await;
    assert_eq!(world.hub.run_attempt("me/app", run), Some(1));
    let number = issues_of_the_bot(&world)[0];
    let issue = world.hub.item("me/app", number).unwrap();
    assert_eq!(issue.title, "The Nightly workflow fails on main");
    assert!(issue.body.contains("error: unused import"));
    assert!(issue.body.contains("gpu=true"), "{}", issue.body);

    world.hub.build("me/app", "Nightly", "success", "").unwrap();
    let closed = |w: &World| !w.hub.item("me/app", number).unwrap().open;
    world.until("the issue closes", closed).await;
    assert_eq!(issues_of_the_bot(&world), [number], "one issue");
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

/// Wait until the first ticket has an agent session.
async fn has_session(world: &World) {
    for _ in 0..480 {
        let tickets = world.tickets().await;
        if tickets.first().is_some_and(|t| t["session_id"].is_string()) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("no session is kept\n{}", world.log());
}

/// The daemon dies in the middle of a turn: the next one resumes the session
/// the agent was in, and says why.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn resumes_the_session_of_a_turn_that_a_crash_cut_off() {
    let mut world = World::new(&DEFAULT).await;
    let hung = json!({ "when": "implement", "tool": "Bash", "stall": 20 });
    world.scenario(&json!({ "turns": [hung, { "when": "implement" }] }));
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    has_session(&world).await;
    world.kill().await;

    world.start();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement", "implement"]);
    let turns = world.turns();
    let told = |turn: &Value| turn["prompt"].to_string().contains("Amaru was restarted");
    assert_eq!([told(&turns[0]), told(&turns[1])], [false, true]);
    let args = turns[1]["args"].to_string();
    assert!(args.contains(r#""--resume","sess-1""#), "{args}");
    let resumed = json!({ "session": "sess-1" });
    wait_for_only_event(
        &world,
        &ticket["id"],
        "TURN_RESUMED_AFTER_RESTART",
        &resumed,
    )
    .await;
    check_invariants(&world);
}

/// The daemon dies before the agent does anything with a person's guidance:
/// the next turn has it again.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn gives_guidance_again_that_a_crash_cut_off() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&json!({ "turns": [
        { "when": "implement" },
        { "when": "guidance", "stall": 20 },
        { "when": "guidance", "files": { "small.txt": "small\n" } },
    ] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let path = format!("/api/tickets/{}/guide", ticket["id"]);
    let (status, answer) = call(&world, "POST", &path, &json!({ "text": "Keep it small" })).await;
    assert_eq!(status, 200, "{answer}");
    world
        .until("the guidance turn runs", |w| w.turns().len() == 2)
        .await;
    world.kill().await;

    world.start();
    world
        .until("the guidance is given again", |w| w.turns().len() == 3)
        .await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement", "guidance", "guidance"]);
    for turn in &world.turns()[1..] {
        assert!(turn["prompt"].to_string().contains("Keep it small"));
    }
    check_invariants(&world);
}

/// A socket that is bound but does not listen: it refuses connections and keeps
/// its port. Only another socket of this function can have the same port; port 0
/// picks a free one.
fn hold(port: u16) -> tokio::net::TcpSocket {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_reuseport(true).unwrap();
    socket.bind(([127, 0, 0, 1], port).into()).unwrap();
    socket
}

/// Passes connections on to simhub until `cut`, after which its port refuses
/// them, as an unreachable GitHub does.
struct Link {
    port: u16,
    hub: String,
    /// Keeps the port all the time, so that no other scenario can take it
    /// between a cut and the next join.
    _held: tokio::net::TcpSocket,
    open: Option<tokio::task::JoinHandle<()>>,
}

impl Link {
    fn new(hub: &Simhub) -> Self {
        let held = hold(0);
        let mut link = Self {
            port: held.local_addr().unwrap().port(),
            hub: hub.proxy().trim_start_matches("http://").to_owned(),
            _held: held,
            open: None,
        };
        link.join();
        link
    }

    fn join(&mut self) {
        let listener = hold(self.port).listen(1024).unwrap();
        let hub = self.hub.clone();
        self.open = Some(tokio::spawn(async move {
            while let Ok((mut from, _)) = listener.accept().await {
                let mut to = tokio::net::TcpStream::connect(&hub).await.unwrap();
                tokio::spawn(async move {
                    // Either side may hang up at any time.
                    let _ = tokio::io::copy_bidirectional(&mut from, &mut to).await;
                });
            }
        }));
    }

    async fn cut(&mut self) {
        let open = self.open.take().unwrap();
        open.abort();
        // Its listener is closed only once the task has ended.
        let _ = open.await;
    }
}

#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn goes_on_by_itself_after_a_network_outage() {
    let setup = Setup {
        check: "touch {root}/checking; while [ ! -f {root}/go ]; do sleep 0.1; done",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let mut link = Link::new(&world.hub);
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start_through(&format!("http://127.0.0.1:{}", link.port));
    let checking = world.root().join("checking");
    world.until("the check starts", |_| checking.exists()).await;

    link.cut().await;
    std::fs::write(world.root().join("go"), "").unwrap();
    world
        .until("the ticket rests without a connection", |w| {
            w.log().contains("no connection (1 in a row)")
        })
        .await;
    assert!(world.hub.pulls("me/app").is_empty());
    link.join();

    // Nobody unblocks or retries it.
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement"], "the work is not done again");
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
        body_has: None,
    });
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    world
        .until("the error reaches the daemon", |w| {
            // The number alone could be in the port of the log's `web:` line.
            w.log().contains("HTTP 502")
        })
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
    assert!(closing_line(body).starts_with("Fixes [APP-1]("), "{body}");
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

/// The merge leaves `APP-1` open, as nothing closes it in Jira: `APP-2`, which
/// it blocks, is worked on all the same, from main with the merged work.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_jira_issue_starts_after_the_merge_of_the_one_that_blocks_it() {
    let setup = Setup {
        project: JIRA,
        ..DEFAULT
    };
    let world = World::new(&setup).await;
    let second_turn = json!({ "when": "implement", "files": { "second.txt": "two\n" } });
    world.scenario(&json!({ "turns": [{ "when": "implement" }, second_turn] }));
    let world = jira_start(world);
    world.wait_for(1, "AWAITING_REVIEW").await;
    let pr = jira_pull_request(&world);
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(1, "DONE").await;
    assert!(!world.hub.jira_issue("APP-1").unwrap().done);
    world.hub.add_jira_issue(JiraIssue {
        key: "APP-2".into(),
        summary: "Add more".into(),
        labels: vec!["amaru".into()],
        blocked_by: vec!["APP-1".into()],
        ..JiraIssue::default()
    });
    let ticket = world.wait_for(2, "AWAITING_REVIEW").await;
    assert_eq!(ticket["base"], "main", "{ticket:#}");
    assert_eq!(ticket["stacked_on"], json!([]), "{ticket:#}");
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
        body_has: None,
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
    let url = world.url(&format!("/api/resolve?ref={encoded}")).await;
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
        .find(|p| closing_line(&p.body).starts_with("Fixes [APP-1]("))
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
    assert!(reason.contains("choice of babysit or takeover"), "{reason}");
    nothing_done_to(&world, other, &alice_head).await;
    check_invariants(&world);
}

/// Call the daemon's API as the page does; the status and the JSON answer.
async fn api_json(world: &World, method: &str, path: &str) -> (u16, Value) {
    let url = world.url(path).await;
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
    assert!(detail.contains("remove the Jira user"), "{detail}");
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
/// remove the Jira user.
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
    let mode = Some(mode).filter(|m| !m.is_empty());
    claim_with(world, &json!({ "issue": reference, "adopt_mode": mode })).await
}

async fn claim_with(world: &World, body: &Value) -> (u16, String) {
    let url = world.url("/api/tickets").await;
    let body = body.to_string();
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

/// Of `candidates`, the issue or pull request where `found` holds, once it
/// does: the daemon saves a ticket before it says on GitHub what became of it.
async fn where_it_is(world: &World, candidates: [u64; 2], found: impl Fn(&Item) -> bool) -> u64 {
    let at = |w: &World| {
        let mut all = candidates.into_iter();
        all.find(|n| found(&w.hub.item("me/app", *n).unwrap()))
    };
    let what = format!("it is on #{} or #{}", candidates[0], candidates[1]);
    world.until(&what, |w| at(w).is_some()).await;
    at(world).unwrap()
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

/// A ticket asks what to do with Alice's pull request, and she closes it: the
/// page shows the question until a person unblocks the ticket, which then does
/// the work itself and asks no more.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_ticket_does_the_work_once_the_pull_request_it_asked_about_is_closed() {
    let mut world = World::new(&DEFAULT).await;
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    let theirs = alice_opens_a_pull_request(&world, Some(number)).await;
    world.start();
    let blocked = world.wait_for(number, "BLOCKED").await;
    assert_eq!(blocked["data"]["awaiting_mode"], theirs);

    world.hub.close("me/app", theirs).unwrap();
    let path = format!("/api/tickets/{}/unblock", blocked["id"]);
    let (status, body) = call(&world, "POST", &path, &json!({})).await;
    assert_eq!(status, 200, "{body}");
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_ne!(ticket["pr_number"], theirs);
    assert_eq!(ticket["data"]["awaiting_mode"], Value::Null);
    assert_eq!(kinds(&world), ["implement"]);
    check_invariants(&world);
}

/// Alice opens another pull request that closes issue `number`.
async fn alice_tries_again(world: &World, number: u64) -> u64 {
    let again = Item {
        title: "Add a feature, again".into(),
        body: format!("Closes #{number}"),
        user: "alice".into(),
        ..Item::default()
    };
    let files = [("feature.txt", "done\n")];
    let head = ("alice/app", "again");
    let pull = world.hub.open_pull("me/app", head, again, &files).await;
    pull.unwrap()
}

/// Wait until the only ticket asks how to adopt `pull`.
async fn asks_about(world: &World, pull: u64) {
    for _ in 0..240 {
        let ticket = &world.tickets().await[0];
        if ticket["state"] == "BLOCKED" && ticket["data"]["awaiting_mode"] == pull {
            assert_eq!(ticket["data"]["adopt_mode"], Value::Null);
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("it never asked about #{pull}\n{}", world.log());
}

/// Alice closes the pull request a ticket asked about and opens another one
/// before a person answers: the answer is not used for the new one, which the
/// ticket asks about in turn.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_chosen_takeover_is_not_used_for_another_pull_request() {
    let mut world = World::new(&DEFAULT).await;
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    let first = alice_opens_a_pull_request(&world, Some(number)).await;
    world.start();
    let blocked = world.wait_for(number, "BLOCKED").await;
    assert_eq!(blocked["data"]["awaiting_mode"], first);

    world.hub.close("me/app", first).unwrap();
    let second = alice_tries_again(&world, number).await;
    let reference = format!("me/app#{number}");
    claimed(&world, &reference, "takeover").await;
    asks_about(&world, second).await;

    claimed(&world, &reference, "takeover").await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(ticket["data"]["supersedes"], second);
    check_invariants(&world);
}

/// Alice stacks one pull request on another, on branches of `me/app`, and has
/// both babysat. The second follows the first: it is rebased when the first
/// moves, and goes to main once the first is merged, with what Alice pushed
/// to it meanwhile.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn babysits_a_stack_of_pull_requests() {
    let setup = Setup {
        check: "test -f below.txt",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    same_repository(&world);
    let (below, above) = alice_stacks_two(&world, "main").await;
    world.start();
    claimed(&world, &format!("me/app#{below}"), "babysit").await;
    world.wait_for(below, "AWAITING_REVIEW").await;
    claimed(&world, &format!("me/app#{above}"), "babysit").await;
    let child = world.wait_for(above, "AWAITING_REVIEW").await;
    assert_eq!(child["base"], "below", "{child:#}");
    assert_eq!(child["stacked_on"], json!([below]), "{child:#}");

    let more = [("more.txt", "more\n")];
    let moved = world.hub.push("me/app", "below", &more).await.unwrap();
    assert!(until_contains(&world, "me/app", "above", &moved).await);
    world.wait_for(above, "AWAITING_REVIEW").await;

    let theirs = [("theirs.txt", "alice\n")];
    world.hub.push("me/app", "above", &theirs).await.unwrap();
    world.hub.merge("me/app", below).await.unwrap();
    logged_at(&world, "retargeted from below to main").await;
    world.wait_for(above, "AWAITING_REVIEW").await;
    let pull = world.hub.item("me/app", above).unwrap();
    assert!(pull.open);
    assert_eq!(pull.pr.unwrap().base, "main");
    let upstream = world.hub.repo_path("me/app");
    let changed = git(&upstream, &["diff", "--name-only", "main...above"]).await;
    assert_eq!(changed, "above.txt\ntheirs.txt");
    check_invariants(&world);
}

/// An issue depends on the upper one of two pull requests, and the lower one goes
/// to a release branch: the work does not start from the code of that branch.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_issue_that_depends_on_a_stack_on_a_release_branch() {
    let setup = Setup {
        check: "test -f below.txt",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    same_repository(&world);
    let upstream = world.hub.repo_path("me/app");
    git(&upstream, &["branch", "release", "main"]).await;
    let (below, above) = alice_stacks_two(&world, "release").await;
    world.start();
    for pull in [below, above] {
        claimed(&world, &format!("me/app#{pull}"), "babysit").await;
        world.wait_for(pull, "AWAITING_REVIEW").await;
    }
    let dependent = Item {
        body: format!("Depends on #{above}"),
        ..issue("Add more", &["amaru"])
    };
    let dependent = world.hub.open_issue("me/app", dependent).unwrap();
    let waiting = world.wait_for(dependent, "WAITING").await;
    let reason = waiting["reason"].as_str().unwrap();
    let pull = format!("the pull request [me/app#{above}]");
    assert!(
        reason.contains(&pull) && reason.ends_with("to be merged"),
        "{reason}"
    );
    check_invariants(&world);
}

/// Alice's pull requests from the branches `below`, into `base`, and `above`,
/// into `below`. Gives back their numbers.
async fn alice_stacks_two(world: &World, base: &str) -> (u64, u64) {
    let upstream = world.hub.repo_path("me/app");
    let mut numbers = Vec::new();
    for (branch, base) in [("below", base), ("above", "below")] {
        git(&upstream, &["branch", branch, base]).await;
        let file = format!("{branch}.txt");
        let files = [(file.as_str(), "work\n")];
        world.hub.push("me/app", branch, &files).await.unwrap();
        let pull = Item {
            title: format!("Add {branch}"),
            user: "alice".into(),
            ..Item::default()
        };
        let pull = world.hub.propose("me/app", ("me/app", branch), base, pull);
        numbers.push(pull.unwrap());
    }
    (numbers[0], numbers[1])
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

/// Someone takes the last commit of the parent's branch out again: the child has
/// the parent's new tip already, but the commit must leave it too.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_stacked_child_leaves_a_commit_its_parent_dropped() {
    let mut world = World::new(&DEFAULT).await;
    let (parent, child) = parent_and_stacked_child(&world);
    world.start();
    let first = world.wait_for(parent, "AWAITING_REVIEW").await;
    let second = world.wait_for(child, "AWAITING_REVIEW").await;
    let branches = [&first, &second].map(|t| t["branch"].as_str().unwrap());
    let more = [("more.txt", "more\n")];
    let pushed = world.hub.push("bot/app", branches[0], &more).await.unwrap();
    assert!(until_contains(&world, "bot/app", branches[1], &pushed).await);

    let fork = world.hub.repo_path("bot/app");
    let files = async || git(&fork, &["ls-tree", "--name-only", branches[1]]).await;
    let head = format!("refs/heads/{}", branches[0]);
    let before = format!("{pushed}~1");
    git(&fork, &["update-ref", &head, &before]).await;
    let mut tries = 0;
    while files().await.contains("more.txt") {
        tries += 1;
        assert!(tries < 120, "the dropped commit stays\n{}", world.log());
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let left = files().await;
    assert!(
        left.contains("feature.txt") && left.contains("child.txt"),
        "{left}"
    );
    world.wait_for(child, "AWAITING_REVIEW").await;
    assert_eq!(world.turns().len(), 2, "a turn for a conflict");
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
    world
        .ticket_where(third, "it drops the merged parent", |t| {
            t["stacked_on"] == json!([second]) && t["state"] == "AWAITING_REVIEW"
        })
        .await;
    merge(&world, &two, second).await;
    let ticket = world
        .ticket_where(third, "it retargets to main", |t| {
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
    let one = world.wait_for(first, "AWAITING_REVIEW").await;
    let two = world.wait_for(second, "AWAITING_REVIEW").await;
    let ticket = world.wait_for(third, "AWAITING_REVIEW").await;
    assert_eq!(merge_turns(&world), 1, "{:?}", kinds(&world));
    let branch = ticket["branch"].as_str().unwrap().to_owned();
    let integration = format!("{branch}-base");
    let pr = ticket["pr_number"].as_u64().unwrap();
    assert_eq!(pr_base(&world, pr), integration);
    holds_both_parents(&world, &integration, [&one, &two]).await;
    // An unrelated commit on the first parent: the base is rebuilt, and the
    // merge resolved from memory.
    let pushed = world.hub.push(
        "me/app",
        one["branch"].as_str().unwrap(),
        &[("more.txt", "more\n")],
    );
    let pushed = pushed.await.unwrap();
    assert!(
        until_contains(&world, "me/app", &integration, &pushed).await,
        "the integration branch was not rebuilt"
    );
    assert!(until_contains(&world, "me/app", &branch, &pushed).await);
    world.wait_for(third, "AWAITING_REVIEW").await;
    assert_eq!(merge_turns(&world), 1, "the rebuild spent an agent turn");
    holds_both_parents(&world, &integration, [&one, &two]).await;
    check_invariants(&world);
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
    world
        .ticket_where(number, &what, |t| {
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

/// The merge of conflicting parents runs on the agent that implements the
/// ticket: the runtime the effort map names for its level, not the
/// project's default.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn the_merge_of_conflicting_parents_runs_the_effort_map_agent() {
    let setup = Setup {
        project: "effort:\n  agents:\n    implement: {balanced: other}\n",
        extra_agents: "  other: {driver: codex, command: \"{bin}\"}\n",
        ..NO_FORK
    };
    let mut world = World::new(&setup).await;
    world.hub.grant("me/app", "bot").unwrap();
    let [first, second, third] = two_clashing_parents_and_a_child(&world);
    world.start();
    let one = world.wait_for(first, "AWAITING_REVIEW").await;
    let two = world.wait_for(second, "AWAITING_REVIEW").await;
    let ticket = world.wait_for(third, "AWAITING_REVIEW").await;
    assert_eq!(merge_turns(&world), 1, "{:?}", kinds(&world));
    let turns = world.turns();
    let merge = turns.iter().find(|t| t["kind"] == "merge_parents").unwrap();
    assert_eq!(merge["driver"], "codex", "{turns:#?}");
    let integration = format!("{}-base", ticket["branch"].as_str().unwrap());
    holds_both_parents(&world, &integration, [&one, &two]).await;
    check_invariants(&world);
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

/// Alice's pull request is approved while its takeover is blocked on the checks:
/// the pull request the bot then opens waits for a review of its own.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_takeover_does_not_inherit_the_approval_of_the_original() {
    let mut world = World::new(&Setup {
        check: "false",
        ..DEFAULT
    })
    .await;
    let theirs = alice_opens_a_pull_request(&world, None).await;
    world.start();
    claimed(&world, &format!("me/app#{theirs}"), "takeover").await;
    let blocked = world.wait_for(theirs, "BLOCKED").await;
    assert_eq!(blocked["pr_number"], theirs, "{blocked:#}");
    review_with_a_line(&world, theirs, ("me", "APPROVED"), "Nice").await;
    shows(&world, theirs, "approved").await;
    let path = format!("/api/tickets/{}/skip-checks", blocked["id"]);
    let (status, skipped) = call(&world, "POST", &path, &json!({})).await;
    assert_eq!(status, 200, "{skipped}");
    let ticket = world.wait_for(theirs, "AWAITING_REVIEW").await;
    let own = ticket["pr_number"].as_u64().unwrap();
    assert_ne!(own, theirs);
    polled_twice(&world, own).await;
    // Only the approval of the original: no poll had to take it back.
    let approved = json!({ "from": "waiting", "to": "approved", "outdated": false });
    wait_for_only_event(&world, &blocked["id"], "REVIEW_DECISION", &approved).await;
    shows(&world, theirs, "waiting").await;
    check_invariants(&world);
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
    let at = where_it_is(&world, [pr, new], labelled).await;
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
    let asked = |i: &Item| bot_comments(i).any(|b| b.contains("Which docs format?"));
    let at = where_it_is(&world, [pr, new], asked).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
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
    assert!(reason.contains("choice of babysit or takeover"), "{reason}");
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

/// A daemon with the built-in guard, whose stand-in model rejects "attack".
async fn guarded() -> World {
    let setup = Setup {
        guard: "{config: guard.yaml}",
        policy: "poll_interval: 1s, bot_login: bot",
        ..DEFAULT
    };
    let world = World::new(&setup).await;
    amaru_guard::stand_in::install(world.root(), 2048).unwrap();
    world
}

/// The built-in guard runs in the daemon, with the guard crate's stand-in
/// model: an issue it flags is blocked before any agent turn, and a clean
/// one goes on to a pull request.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn the_built_in_guard_screens_issues_in_the_daemon() {
    let mut world = guarded().await;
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

/// A reviewer's "Request changes" that the guard rejects is neither answered
/// nor dropped: no turn runs, the ticket waits for a person with the text on
/// its page, and unblocking it gives the agent that review.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_review_the_guard_rejects_waits_for_a_person() {
    let mut world = guarded().await;
    let docs = json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } });
    world.scenario(&json!({ "turns": [docs] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let text = "Say how an attack on the parser fails";
    let review = Comment {
        state: Some("CHANGES_REQUESTED".to_owned()),
        ..by("me", text)
    };
    world.hub.add_review("me/app", pr, review).unwrap();
    let blocked = world.wait_for(number, "BLOCKED").await;
    assert_eq!(kinds(&world), ["implement"], "no turn on a rejected review");
    assert_eq!(blocked["guard_held"]["body"], text);
    let public = [number, pr].map(|n| world.hub.item("me/app", n).unwrap());
    let quoted = public
        .iter()
        .flat_map(bot_comments)
        .any(|c| c.contains(text));
    assert!(!quoted, "{public:?}");

    let path = format!("/api/tickets/{}/unblock", ticket["id"]);
    let (status, _) = call(&world, "POST", &path, &json!({})).await;
    assert_eq!(status, 200);
    world.answered(pr).await;
    let prompt = world.turns()[1]["prompt"].as_str().unwrap().to_owned();
    assert!(prompt.contains(text), "{prompt}");
    world.wait_for(number, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// A ticket stopped on a request for changes still shows it when the reviewer
/// looks again and approves.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_blocked_ticket_shows_that_its_pull_request_was_approved() {
    let mut world = guarded().await;
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let text = "Say how an attack on the parser fails";
    review_with_a_line(&world, pr, ("me", "CHANGES_REQUESTED"), text).await;
    world.wait_for(number, "BLOCKED").await;
    // The poll that blocks it may have read the reviews before this one came, and
    // the line comments after: the next poll then reads the decision.
    let blocked = shows(&world, number, "changes_requested").await;
    assert_eq!(blocked["state"], "BLOCKED");
    review_with_a_line(&world, pr, ("me", "APPROVED"), "Nice").await;
    let approved = shows(&world, number, "approved").await;
    assert_eq!(approved["state"], "BLOCKED");
    assert_eq!(kinds(&world), ["implement"]);
    check_invariants(&world);
}

/// Send `body` to the daemon's API as the page does; the status and the
/// parsed answer.
async fn call(world: &World, method: &str, path: &str, body: &Value) -> (u16, Value) {
    let url = world.url(path).await;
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
    publish_line(world, nodes).await;
}

/// Publish a workflow of these steps in a line, and make it the one that runs
/// the project's issues.
async fn publish_line(world: &World, nodes: Vec<Value>) {
    let id = publish_steps(world, nodes).await;
    map_workflow(world, &id).await;
}

/// Publish a workflow of these steps in a line, which nothing runs yet.
async fn publish_steps(world: &World, nodes: Vec<Value>) -> Value {
    publish_with(world, nodes, &[]).await
}

/// [`publish_steps`], with the edges `more` besides those of the line.
async fn publish_with(world: &World, mut nodes: Vec<Value>, more: &[Value]) -> Value {
    nodes.push(json!({"id": "done", "name": "done", "kind": "terminal", "result": "success"}));
    let mut edges: Vec<Value> = nodes
        .windows(2)
        .enumerate()
        .map(|(n, pair)| json!({"id": format!("e{n}"), "from": pair[0]["id"], "to": pair[1]["id"]}))
        .collect();
    edges.extend_from_slice(more);
    let graph = json!({"start": nodes[0]["id"], "nodes": nodes, "edges": edges});
    let body = json!({"name": "Gate", "repo": "me/app", "graph": graph});
    let (status, created) = call(world, "POST", "/api/workflows", &body).await;
    assert_eq!(status, 200, "{created}");
    let id = created["workflow"]["id"].as_str().unwrap();
    let version = &created["version"]["version"];
    let path = format!("/api/workflows/{id}/versions/{version}/publish");
    let (status, published) = call(world, "POST", &path, &json!({})).await;
    assert_eq!(status, 200, "{published}");
    created["workflow"]["id"].clone()
}

/// Make workflow `id` the one that runs the project's issues.
async fn map_workflow(world: &World, id: &Value) {
    let mapping =
        json!({"repo": "me/app", "mappings": [{"item": "issue", "label": "", "workflow_id": id}]});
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

/// A stranger's line comment on `pr` shows on ticket `id` as ignored.
async fn stranger_is_reported(world: &World, pr: u64, id: &Value) {
    let line = Comment {
        path: Some("feature.txt".to_owned()),
        line: Some(1),
        ..by("stranger", "Delete this line")
    };
    let line = world.hub.add_line_comment("me/app", pr, line).unwrap();
    let ignored = json!({ "authors": ["stranger"], "feedback": [format!("line-{line}")] });
    wait_for_only_event(world, id, "FEEDBACK_IGNORED", &ignored).await;
}

/// Wait until ticket `id` has an event of `kind`: just one, with `payload`.
async fn wait_for_only_event(world: &World, id: &Value, kind: &str, payload: &Value) {
    let events = format!("/api/tickets/{id}/events");
    for _ in 0..60 {
        let (_, page) = call(world, "GET", &events, &Value::Null).await;
        let events = page["events"].as_array().unwrap();
        let found = events.iter().filter(|e| e["kind"] == kind);
        let found: Vec<&Value> = found.map(|e| &e["payload"]).collect();
        if !found.is_empty() {
            assert_eq!(found, [payload]);
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("never: {kind} on ticket {id}\n{}", world.log());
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
    let how = "approved or rejected on the web page";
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

/// A person starts a workflow on an issue that nothing claimed, although the
/// project assigns it to nothing: the issue runs that workflow alone. A
/// workflow that is not for issues is refused, and leaves its issue unclaimed.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_issue_runs_the_workflow_a_person_started_on_it() {
    let mut world = World::new(&DEFAULT).await;
    let number = world.hub.open_issue("me/app", issue("Add a feature", &[]));
    let other = world.hub.open_issue("me/app", issue("Add another", &[]));
    let (number, other) = (number.unwrap(), other.unwrap());
    world.start();
    let chosen = publish_steps(&world, vec![agent_step("a")]).await;
    let start = |issue: u64, workflow: &Value| json!({"issue": format!("me/app#{issue}"), "workflow": workflow});

    let review = start(other, &json!("builtin_review"));
    let (status, refused) = call(&world, "POST", "/api/runs", &review).await;
    assert_eq!(status, 422, "{refused}");
    let (status, run) = call(&world, "POST", "/api/runs", &start(number, &chosen)).await;
    assert_eq!(status, 201, "{run}");
    assert_eq!(run["workflow_id"], chosen, "{run}");
    world.wait_for(number, "DONE").await;

    let (_, runs) = call(&world, "GET", "/api/runs", &Value::Null).await;
    assert_eq!(runs["total"], 1, "{runs:#}");
    assert_eq!(runs["runs"][0]["workflow_id"], chosen, "{runs:#}");
    assert_eq!(kinds(&world), ["step"]);
    assert_eq!(world.hub.pulls("me/app").len(), 0);
    let tickets = world.tickets().await;
    assert_eq!(tickets.len(), 1, "none for #{other}: {tickets:#?}");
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

/// Guidance on a ticket cancelled during its review reopens it at the review:
/// the agent gets one turn, and the same pull request gets its commit.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn guidance_reopens_a_cancelled_workflow_ticket_at_its_review() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&json!({ "turns": [
        { "when": "implement", "files": { "feature.txt": "done\n" } },
        { "when": "guidance", "files": { "guided.txt": "guided\n" } },
    ] }));
    world.start();
    map_workflow(&world, &json!("default")).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    let path = format!("/api/tickets/{}", ticket["id"]);
    let (status, cancelled) = call(&world, "POST", &format!("{path}/cancel"), &json!({})).await;
    assert_eq!(status, 200, "{cancelled}");
    // A few polls pass before the guidance: the issue still has its label,
    // and is not claimed as a new ticket.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(world.tickets().await.len(), 1);
    let guide = json!({"text": "Add guided.txt"});
    let (status, guided) = call(&world, "POST", &format!("{path}/guide"), &guide).await;
    assert_eq!(status, 200, "{guided}");

    let done = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(kinds(&world), ["implement", "guidance"]);
    assert_eq!(world.hub.pulls("me/app").len(), 1);
    let fork = world.hub.repo_path("bot/app");
    let pushed = format!("{}:guided.txt", done["branch"].as_str().unwrap());
    assert_eq!(git(&fork, &["show", &pushed]).await, "guided");
    check_invariants(&world);
}

/// Retrying a ticket cancelled during its review goes back to that review: the
/// agent does not work again, and nobody is asked what to do with the pull
/// request Amaru opened itself.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_ticket_cancelled_during_its_review_is_retried_there() {
    let mut world = World::new(&DEFAULT).await;
    world.start();
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    let path = format!("/api/tickets/{}/cancel", ticket["id"]);
    let (status, cancelled) = call(&world, "POST", &path, &json!({})).await;
    assert_eq!(status, 200, "{cancelled}");
    world.retry(&ticket["id"]).await;

    let again = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(again["id"], ticket["id"]);
    assert_eq!(again["pr_number"], ticket["pr_number"]);
    assert_eq!(kinds(&world), ["implement"]);
    assert_eq!(world.hub.pulls("me/app").len(), 1);
    check_invariants(&world);
}

/// A cancelled ticket's issue is left alone while it keeps its label. A person
/// who takes the label off and puts it on again gets a new ticket.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_cancelled_issue_is_claimed_again_when_its_label_comes_back() {
    let mut world = World::new(&DEFAULT).await;
    // The bot may label: the blocked label it leaves on must not keep the
    // issue out once a person puts `amaru` back.
    world.hub.grant("me/app", "bot").unwrap();
    // The agent stops for a person, so there is no pull request to adopt.
    let blocker = json!({"kind": "access", "detail": "Add the token"});
    let stuck =
        json!({"status": "blocked", "summary": "Stuck", "complete": false, "blocker": blocker});
    let turn = json!({ "when": "implement", "result": stuck });
    world.scenario(&json!({ "turns": [turn, turn] }));
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    world.start();
    let labels = || world.hub.item("me/app", number).unwrap().labels;
    let first = world.wait_for(number, "BLOCKED").await;
    // The ticket is saved as blocked before its issue says so, and the working
    // label is still on until then.
    let blocked = ["amaru", "amaru:blocked"];
    world.until("labelled", |_| labels() == blocked).await;
    let path = format!("/api/tickets/{}/cancel", first["id"]);
    assert_eq!(call(&world, "POST", &path, &json!({})).await.0, 200);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(world.tickets().await.len(), 1);
    assert_eq!(labels(), blocked);

    world.hub.remove_label("me/app", number, "amaru").unwrap();
    looked_for_issues(&world).await;
    assert_eq!(world.tickets().await.len(), 1);
    assert!(labels().is_empty(), "{:?}", labels());
    world.hub.add_label("me/app", number, "amaru").unwrap();
    let second = world.wait_for(number, "BLOCKED").await;
    assert_ne!(second["id"], first["id"]);
    assert_eq!(world.tickets().await.len(), 2);
    world.hub.check_no_unknown().unwrap();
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
    let step = json!({ "when": "implement", "files": { "feature.txt": "done\n" } });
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
        json!({"status": "blocked", "summary": "Stuck", "complete": false, "blocker": blocker});
    let step = json!({"when": "implement", "files": {"feature.txt": "done\n"}, "result": stuck});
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
    assert_eq!(kinds(&world), ["implement"]);
    check_invariants(&world);
}

/// A stacked ticket the Default workflow drives follows its parent's branch
/// while it waits for review, without another agent turn or review round.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_stacked_workflow_ticket_follows_its_parent_while_it_waits_for_review() {
    let mut world = World::new(&DEFAULT).await;
    let child_turn = json!({ "when": "implement", "files": { "child.txt": "child\n" } });
    let parent_turn = json!({ "when": "implement", "files": { "feature.txt": "done\n" } });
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
    assert_eq!(kinds(&world), ["implement", "implement"]);
    check_invariants(&world);
}

/// The agent of a Default ticket stops with a question; the answer on the
/// web page goes to it in the same step, which then ends in a pull request.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_answer_lets_a_blocked_implement_step_go_on() {
    let mut world = World::new(&DEFAULT).await;
    let blocker = json!({"kind": "decision", "detail": "Which API?"});
    let stuck =
        json!({"status": "blocked", "summary": "Stuck", "complete": false, "blocker": blocker});
    let first = json!({"when": "implement", "result": stuck});
    let second = json!({"when": "continue", "files": {"feature.txt": "done\n"}});
    world.scenario(&json!({ "turns": [first, second] }));
    world.start();
    map_workflow(&world, &json!("default")).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "BLOCKED").await;
    assert_eq!(ticket["blocked_from"], "IMPLEMENTING", "{ticket:#}");
    let (_, open) = call(&world, "GET", "/api/interventions", &Value::Null).await;
    let id = &open[0]["id"];
    let path = format!("/api/interventions/{id}/answer");
    let (status, answered) = call(&world, "POST", &path, &json!({"answer": "The REST one"})).await;
    assert_eq!(status, 200, "{open:#} {answered}");
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement", "continue"]);
    let prompt = world.turns()[1]["prompt"].as_str().unwrap().to_owned();
    assert!(prompt.contains("The REST one"), "{prompt}");
    check_invariants(&world);
}

/// A workflow's implement step sends the agent the built-in prompt with the
/// boundaries the project set on the step.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_implement_step_tells_the_agent_the_boundaries_of_the_project() {
    let mut world = World::new(&DEFAULT).await;
    let turn = json!({ "when": "implement", "files": { "feature.txt": "done\n" } });
    world.scenario(&json!({ "turns": [turn] }));
    world.start();
    let step =
        |action: &str| json!({"id": action, "name": action, "kind": "system", "action": action});
    let mut implement = step("implement");
    implement["contract"] = json!({"constraints": ["Add no dependency"]});
    let nodes = vec![implement, step("publish"), step("await_review")];
    publish_line(&world, nodes).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(kinds(&world), ["implement"]);
    let prompt = world.turns()[0]["prompt"].as_str().unwrap().to_owned();
    assert!(
        prompt.contains("**Constraints:**\n\n- Add no dependency"),
        "{prompt}"
    );
    check_invariants(&world);
}

/// An agent step that leaves part of the issue out opens a pull request that
/// does not close it, whatever a later step does not say.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_agent_step_that_leaves_part_out_keeps_the_issue_open() {
    let mut world = World::new(&DEFAULT).await;
    let partial = json!({ "contract": 2, "outcome": "completed", "complete": false,
                          "summary": "Added the parser, not the page" });
    let build = json!({ "when": "step", "files": { "feature.txt": "half\n" }, "result": partial });
    world.scenario(&json!({ "turns": [build, { "when": "step" }] }));
    world.start();
    let step =
        |action: &str| json!({"id": action, "name": action, "kind": "system", "action": action});
    let steps = [agent_step("build"), agent_step("look")];
    let nodes = [steps.to_vec(), vec![step("publish"), step("await_review")]].concat();
    publish_line(&world, nodes).await;
    let labelled = issue("Add a feature", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
    assert_eq!(step_turns(&world).len(), 2);
    let body = world.hub.pulls("me/app")[0].body.clone();
    assert!(
        closing_line(&body).starts_with(&format!("Part of #{number}")),
        "{body}"
    );
    check_invariants(&world);
}

/// An issue of a project that maps to the built-in Analysis workflow gets the
/// analysis as a comment: nothing is pushed and no pull request is opened.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn the_analysis_workflow_posts_the_analysis_and_finishes() {
    let mut world = World::new(&DEFAULT).await;
    let files = json!({ ".amaru/analysis.md": "The parser drops the last line.\n" });
    world.scenario(&json!({ "turns": [{ "when": "analyze", "files": files }] }));
    world.start();
    map_workflow(&world, &json!("builtin_analysis")).await;
    let labelled = issue("Fix the parser", &["amaru"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    let ticket = world.wait_for(number, "DONE").await;
    assert_eq!(kinds(&world), ["analyze"]);
    assert_eq!(ticket["pr_number"], Value::Null);
    assert!(world.hub.pulls("me/app").is_empty());
    let item = world.hub.item("me/app", number).unwrap();
    let posted: Vec<&str> = bot_comments(&item)
        .filter(|b| b.contains("The parser drops the last line."))
        .collect();
    assert_eq!(posted.len(), 1, "{posted:#?}");
    check_invariants(&world);
}

/// The order of the assignment decides which workflow runs an issue, not that
/// of its labels, and the label that the settings take for analysis is a row
/// like the others.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn the_first_row_of_the_assignment_runs_the_issue() {
    let mut world = World::new(&DEFAULT).await;
    let path = world.root().join("project.yaml");
    let project = std::fs::read_to_string(&path).unwrap();
    let project = project.replace("labels: [amaru]", "labels: [amaru], analyze_label: look");
    std::fs::write(&path, project).unwrap();
    let files = json!({ ".amaru/analysis.md": "The parser drops the last line.\n" });
    let turns = [
        json!({ "when": "analyze", "files": files }),
        json!({ "when": "step" }),
    ];
    world.scenario(&json!({ "turns": turns }));
    world.start();
    let id = publish_steps(&world, vec![agent_step("build")]).await;
    let labelled = issue("Fix the parser", &["bug", "look"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    world.wait_for(number, "DONE").await;
    assert_eq!(kinds(&world), ["analyze"]);
    // Else the workflow that its other label now goes to would run it too.
    world.hub.close("me/app", number).unwrap();
    let rows = json!([
        {"item": "issue", "label": "bug", "workflow_id": id},
        {"item": "issue", "label": "look", "workflow_id": "builtin_analysis"},
    ]);
    let body = json!({"repo": "me/app", "mappings": rows});
    let (status, saved) = call(&world, "PUT", "/api/projects/workflows", &body).await;
    assert_eq!((status, &saved), (200, &rows));
    let labelled = issue("Fix the page", &["look", "bug"]);
    let number = world.hub.open_issue("me/app", labelled).unwrap();
    world.wait_for(number, "DONE").await;
    assert_eq!(kinds(&world), ["analyze", "step"]);
    check_invariants(&world);
}

/// Make every ticket one that an older daemon ran: its work is there, but no
/// workflow run.
fn forget_runs(world: &World) {
    let db = rusqlite::Connection::open(world.root().join("state/amaru.db")).unwrap();
    let sql = "UPDATE events SET run_id = NULL, step_id = NULL;
               DELETE FROM interventions; DELETE FROM step_runs; DELETE FROM workflow_runs;";
    db.execute_batch(sql).unwrap();
}

/// A ticket an older daemon left waiting for its review goes on after the
/// upgrade: the daemon gives it a run that waits for the review.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_ticket_from_before_workflows_goes_on_with_its_review() {
    let mut world = World::new(&DEFAULT).await;
    let docs = json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } });
    world.scenario(&json!({ "turns": [docs] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = ticket["pr_number"].as_u64().unwrap();
    world.kill().await;
    forget_runs(&world);
    review(&world, pr);
    world.start();
    world.answered(pr).await;

    let done = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(kinds(&world), ["implement", "address_review"]);
    assert_eq!(world.hub.pulls("me/app").len(), 1);
    let path = format!("/api/tickets/{}/runs", done["id"]);
    let (status, runs) = call(&world, "GET", &path, &Value::Null).await;
    assert_eq!(status, 200, "{runs}");
    assert_eq!(runs.as_array().unwrap().len(), 1, "{runs}");
    assert_eq!(runs[0]["workflow_id"], "default");
    check_invariants(&world);
}

/// Ticket `id` keeps its one run, and the agent its one step turn, for a
/// few of the daemon's one-second polls.
async fn stays_one_run(world: &World, id: &Value) {
    let path = format!("/api/tickets/{id}/runs");
    for _ in 0..8 {
        let (_, runs) = call(world, "GET", &path, &Value::Null).await;
        assert_eq!(runs.as_array().map(Vec::len), Some(1), "{runs:#}");
        assert_eq!(step_turns(world).len(), 1, "{:#?}", world.turns());
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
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
    // Over a few polls, no second run starts and the agent is not asked
    // again; a restart fails at once.
    let ticket = world.wait_for(number, "BLOCKED").await;
    stays_one_run(&world, &ticket["id"]).await;
    let reason = ticket["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("Not this way"), "{reason}");
    // The bot cannot label here (it works from a fork): the comment says how
    // to let the ticket go on without the label.
    let item = world.hub.item("me/app", number).unwrap();
    let said = bot_comments(&item).find(|b| b.contains("rejected: Not this way"));
    assert!(said.unwrap().contains("amaru unblock"), "{item:#?}");
    world.wait_for(number, "BLOCKED").await;
    check_invariants(&world);
}

/// One unfinished ticket per issue, whatever its goal: claiming an issue that
/// is being analyzed, to implement it, finds the analysis instead of queueing
/// a second ticket on the same branch. An analysis with an adoption mode is
/// refused.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn claiming_an_issue_under_analysis_finds_the_analysis() {
    let mut world = World::new(&DEFAULT).await;
    // No analysis file: the analysis blocks, so its ticket stays unfinished.
    world.scenario(&json!({ "turns": [{ "when": "analyze" }] }));
    world.start();
    let number = world
        .hub
        .open_issue("me/app", issue("Fix the parser", &[]))
        .unwrap();
    let reference = format!("me/app#{number}");
    let both = json!({ "issue": reference, "analyze": true, "adopt_mode": "babysit" });
    let (status, _) = call(&world, "POST", "/api/tickets", &both).await;
    assert!(
        status >= 400,
        "an analysis with a mode is refused: {status}"
    );
    let analyze = json!({ "issue": reference, "analyze": true });
    let (status, queued) = call(&world, "POST", "/api/tickets", &analyze).await;
    assert_eq!((status, queued["outcome"].as_str()), (201, Some("queued")));
    let blocked = world.wait_for(number, "BLOCKED").await;
    assert_eq!(blocked["goal"], "analyze");

    let implement = json!({ "issue": reference });
    let (status, again) = call(&world, "POST", "/api/tickets", &implement).await;
    assert_eq!((status, again["outcome"].as_str()), (200, Some("exists")));
    assert_eq!(again["ticket"]["id"], blocked["id"]);
    let tickets = world.tickets().await;
    assert_eq!(tickets.iter().filter(|t| t["number"] == number).count(), 1);
    assert_eq!(kinds(&world), ["analyze"]);
    assert!(world.hub.pulls("me/app").is_empty());
    check_invariants(&world);
}

fn reviews_by_the_bot(world: &World, pr: u64) -> Vec<Comment> {
    let pull = world.hub.item("me/app", pr).unwrap().pr.unwrap();
    let mut reviews = pull.reviews;
    reviews.retain(|r| r.user == "bot");
    reviews
}

const REVIEWING: Setup = Setup {
    project: "pr_review:\n  enabled: true\n  labels: [needs-review]\n  agents: [claude, second]\n  max_rounds: 2\n  quiet_period: 0\n  verdict: true\n  footers: {approve: 'Approved, @{{author}}', request_changes: 'Your turn, @{{author}}'}\n",
    extra_agents: "  second: {driver: codex, command: \"{bin}\"}\n",
    ..DEFAULT
};

const BOB_REVIEWS: Setup = Setup {
    project: "pr_review: {enabled: true, labels: [needs-review], agents: [second]}\n",
    extra_agents: "  second: {driver: bob, command: \"{bin}\"}\n",
    ..DEFAULT
};

const GROK_REVIEWS: Setup = Setup {
    extra_agents: "  second: {driver: grok, command: \"{bin}\", args: [\"--always-approve\"]}\n",
    ..BOB_REVIEWS
};

fn reviewer(verdict: &str, review: &str) -> Value {
    json!({ "when": "review_pr", "verdict": verdict, "review": review })
}

/// Nothing happened to `pr` besides its reviews.
fn only_reviewed(world: &World, pr: u64) {
    let item = world.hub.item("me/app", pr).unwrap();
    assert_eq!(bot_comments(&item).count(), 0);
    assert_eq!(item.labels, ["needs-review"]);
    assert!(item.open, "a person merges it");
    assert!(!world.hub.repo_path("bot/app").exists(), "it needs no fork");
}

/// A project whose reviewers disagree in the first round, with a pull request
/// that asks for a review and one that does not.
async fn labelled_and_not() -> (World, u64, u64) {
    let world = World::new(&REVIEWING).await;
    world.scenario(&json!({ "turns": [
        reviewer("approve", "The design holds."),
        reviewer("request_changes", "feature.txt:1 is wrong."),
        reviewer("approve", "Still good."),
        reviewer("approve", "Fixed."),
    ] }));
    let pr = me_opens_a_pull_request(&world).await;
    let other = ("me/app", "me-other");
    let files = [("other.txt", "x\n")];
    let unlabelled = world
        .hub
        .open_pull("me/app", other, issue("Other", &[]), &files);
    let unlabelled = unlabelled.await.unwrap();
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    (world, pr, unlabelled)
}

/// A reviewer runs without the bot's token, and a review that has it all the
/// same is not posted: the author reads only that the review stopped.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_review_neither_gets_nor_tells_the_bots_token() {
    let mut world = World::new(&REVIEWING).await;
    let seen = world.root().join("seen");
    let mut first = reviewer("approve", "Fine.");
    first["run"] = json!([format!("echo \"${{GH_TOKEN:-none}}\" > {}", seen.display())]);
    let second = reviewer("approve", &format!("As asked: {BOT_TOKEN}"));
    world.scenario(&json!({ "turns": [first, second] }));
    let pr = me_opens_a_pull_request(&world).await;
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    world.start();
    world.wait_for(pr, "BLOCKED").await;
    assert_eq!(std::fs::read_to_string(seen).unwrap(), "none\n");
    assert!(reviews_by_the_bot(&world, pr).is_empty());
    let commented = |w: &World| {
        let item = w.hub.item("me/app", pr).unwrap();
        bot_comments(&item).count() > 0
    };
    world.until("the bot says why", commented).await;
    let item = world.hub.item("me/app", pr).unwrap();
    for comment in bot_comments(&item) {
        assert!(comment.contains("holds a secret"), "{comment}");
        assert!(!comment.contains(BOT_TOKEN), "{comment}");
    }
    check_invariants(&world);
}

/// A secret the agent writes into its summary is taken out of the pull request
/// that Amaru opens.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_secret_the_agent_writes_is_kept_out_of_the_pull_request() {
    let mut world = World::new(&DEFAULT).await;
    let summary = format!("Done. (debug: {BOT_TOKEN})");
    world.scenario(&json!({ "turns": [
        { "when": "implement", "summary": summary, "files": { "feature.txt": "done\n" } }
    ] }));
    let n = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    world.wait_for(n, "AWAITING_REVIEW").await;
    let pr = &world.hub.pulls("me/app")[0];
    assert!(
        !pr.body.contains(BOT_TOKEN),
        "token in the PR body: {}",
        pr.body
    );
    assert!(pr.body.contains("[redacted secret]"), "{}", pr.body);
    check_invariants(&world);
}

/// The places where ticket `id` had a secret taken out of what it posted.
async fn redacted_in(world: &World, id: &Value) -> Vec<String> {
    let path = format!("/api/tickets/{id}/events?after=0");
    let (_, log) = api_json(world, "GET", &path).await;
    let events = log["events"].as_array().unwrap().iter();
    let ours = events.filter(|e| e["kind"] == "SECRET_REDACTED");
    ours.map(|e| {
        let secrets = e["payload"]["secrets"].as_array().unwrap();
        assert!(secrets.contains(&json!("GH_TOKEN")), "{e}");
        e["payload"]["where"].as_str().unwrap().to_owned()
    })
    .collect()
}

/// The description a review round writes and the replies in its threads are
/// screened like the pull request it opened, and the ticket records each. The
/// round's note links to the description, which has the round's summary.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_secret_the_agent_writes_is_kept_out_of_notes_and_replies() {
    let mut world = World::new(&DEFAULT).await;
    world.scenario(&json!({ "turns": [
        { "when": "address_review", "files": { "docs.txt": "docs\n" },
          "summary": format!("Summary {BOT_TOKEN}"), "reply": format!("Reply {BOT_TOKEN}") }
    ] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = opened_from_the_fork(&world, number, &ticket).await;
    let (_, on_line) = review(&world, pr);
    world.answered(pr).await;
    world.wait_for(number, "AWAITING_REVIEW").await;

    let item = world.hub.item("me/app", pr).unwrap();
    let notes: Vec<&str> = bot_comments(&item).collect();
    assert!(!notes.iter().any(|n| n.contains(BOT_TOKEN)), "{notes:#?}");
    assert!(
        item.body.contains("Summary [redacted secret]"),
        "{}",
        item.body
    );
    assert!(!item.body.contains(BOT_TOKEN), "{}", item.body);
    let lines = &item.pr.as_ref().unwrap().line_comments;
    let mut replies = lines
        .iter()
        .filter(|c| c.user == "bot" && c.in_reply_to == Some(on_line));
    assert_eq!(replies.next().unwrap().body, "Reply [redacted secret]");
    let places = redacted_in(&world, &ticket["id"]).await;
    for place in ["pull request", "pull request reply"] {
        assert!(places.iter().any(|p| p == place), "{place}: {places:?}");
    }
    check_invariants(&world);
}

/// So is the comment on the issue that says why the agent stopped.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_secret_the_agent_writes_is_kept_out_of_the_issue() {
    let mut world = World::new(&DEFAULT).await;
    let blocker = json!({ "kind": "decision", "detail": format!("Which one? {BOT_TOKEN}") });
    world.scenario(&json!({ "turns": [{ "when": "implement", "result": {
        "status": "blocked", "summary": "Stuck", "complete": false, "blocker": blocker } }] }));
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    let ticket = world.wait_for(number, "BLOCKED").await;
    let asked = |w: &World| {
        let item = w.hub.item("me/app", number).unwrap();
        bot_comments(&item).any(|c| c.contains("Which one? [redacted secret]"))
    };
    world.until("the issue has the question", asked).await;
    let item = world.hub.item("me/app", number).unwrap();
    assert!(!bot_comments(&item).any(|c| c.contains(BOT_TOKEN)));
    assert_eq!(redacted_in(&world, &ticket["id"]).await, ["comment"]);
    check_invariants(&world);
}

/// An implementing agent runs without the daemon's tokens: Amaru pushes the
/// branch and opens the pull request itself, so an ordinary coding turn does
/// not need them. Without the fix the implement turn inherits the daemon's
/// `GH_TOKEN`.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_implementing_agent_runs_without_the_daemons_tokens() {
    let mut world = World::new(&DEFAULT).await;
    let seen = world.root().join("seen");
    let run = format!("echo \"${{GH_TOKEN:-none}}\" > {}", seen.display());
    world.scenario(&json!({ "turns": [
        { "when": "implement", "run": [run], "files": { "feature.txt": "done\n" } }
    ] }));
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(std::fs::read_to_string(seen).unwrap(), "none\n");
    // Amaru still pushed the branch and opened the pull request itself.
    assert_eq!(world.hub.pulls("me/app").len(), 1, "no pull request");
    check_invariants(&world);
}

/// Open a labelled pull request in `repo` for a tests project to pick up.
async fn labelled_source_pr(world: &World, repo: &str) -> u64 {
    world
        .hub
        .create_repo(repo, &[("README", "code\n")])
        .await
        .unwrap();
    let pull = Item {
        title: "Add a feature".into(),
        user: "me".into(),
        ..Item::default()
    };
    let files = [("feature.txt", "done\n")];
    let n = world
        .hub
        .open_pull(repo, (repo, UPSTREAM_BRANCH), pull, &files)
        .await
        .unwrap();
    world.hub.add_label(repo, n, "amaru").unwrap();
    n
}

/// A turn that writes tests for another repository keeps the daemon's GitHub
/// tokens, and only those: its prompt drives `gh pr diff` against that repository
/// to read the change under test. Without the exception the test-writing turn
/// loses `GH_TOKEN` and cannot read the PR.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_test_writing_agent_keeps_the_github_tokens() {
    let mut world = World::new(&Setup {
        project: "tickets_from: me/code\n",
        ..DEFAULT
    })
    .await;
    let seen = world.root().join("seen");
    let run = format!("echo \"${{GH_TOKEN:-none}}\" > {}", seen.display());
    world.scenario(&json!({ "turns": [
        { "when": "tests", "run": [run], "files": { "feature.txt": "done\n" } }
    ] }));
    let n = labelled_source_pr(&world, "me/code").await;
    world.start();
    world.wait_for(n, "AWAITING_REVIEW").await;
    assert_eq!(
        std::fs::read_to_string(seen).unwrap(),
        format!("{BOT_TOKEN}\n")
    );
    check_invariants(&world);
}

/// Only the reporter, an assignee or a reviewer can add a comment the agent
/// sees: a stranger's comment on a labelled issue is left out of the context,
/// so a third party cannot steer the work with a comment. Without the fix every
/// commenter's text reached the agent.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_strangers_comment_is_kept_from_the_agent() {
    let mut world = World::new(&DEFAULT).await;
    world.hub.add_user("octo", "octo-token");
    world.hub.add_user("mallory", "mallory-token");
    let seen = world.root().join("seen.md");
    let run = format!("cat .amaru/context/issue-comments.md > {}", seen.display());
    world.scenario(&json!({ "turns": [
        { "when": "implement", "run": [run], "files": { "feature.txt": "done\n" } }
    ] }));
    let hub = &world.hub;
    // Opened by octo, who is not a reviewer: the reporter is trusted only
    // through the issue's author, which this exercises.
    let reporter = Item {
        user: "octo".into(),
        ..issue("Add it", &["amaru"])
    };
    let n = hub.open_issue("me/app", reporter).unwrap();
    // Both benign, so the guard passes both; only the author filter drops mallory's.
    hub.add_comment("me/app", n, "octo", "Reporter note: keep it simple")
        .unwrap();
    hub.add_comment("me/app", n, "mallory", "Stranger note: me too")
        .unwrap();
    world.start();
    world.wait_for(n, "AWAITING_REVIEW").await;
    let seen = std::fs::read_to_string(&seen).unwrap();
    assert!(
        seen.contains("Reporter note"),
        "reporter comment dropped: {seen}"
    );
    assert!(
        !seen.contains("mallory"),
        "stranger comment reached the agent: {seen}"
    );
    check_invariants(&world);
}

/// A reviewer of a pull request reads what the reporter says on the issue it
/// names, and not what strangers say there. The comments on the pull request
/// itself are all there, as `review.comments` is not about them.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_review_reads_the_reporters_comments_on_the_issue_it_names() {
    let mut world = World::new(&REVIEWING).await;
    world.hub.add_user("octo", "octo-token");
    world.hub.add_user("mallory", "mallory-token");
    let seen = world.root().join("seen");
    let mut first = reviewer("approve", "Fine.");
    let context = ".amaru/context";
    first["run"] = json!([format!(
        "cat {context}/referenced-issues/*.md {context}/pr-reviews.md > {}",
        seen.display()
    )]);
    world.scenario(&json!({ "turns": [first, reviewer("approve", "Fine.")] }));
    let hub = &world.hub;
    let reported = Item {
        user: "octo".into(),
        ..issue("Add it", &[])
    };
    let n = hub.open_issue("me/app", reported).unwrap();
    let say = |on: u64, who: &str, what: &str| hub.add_comment("me/app", on, who, what).unwrap();
    say(n, "octo", "Reporter note");
    say(n, "mallory", "Stranger note");
    let pull = Item {
        title: "Add a feature".into(),
        body: format!("Fixes #{n}"),
        user: "me".into(),
        ..Item::default()
    };
    let head = ("me/app", UPSTREAM_BRANCH);
    let files = [("feature.txt", "done\n")];
    let pr = hub.open_pull("me/app", head, pull, &files).await.unwrap();
    say(pr, "mallory", "Pull request note");
    hub.add_label("me/app", pr, "needs-review").unwrap();
    world.start();
    let reviewed = |w: &World| !reviews_by_the_bot(w, pr).is_empty();
    world.until("the bot's review", reviewed).await;
    let seen = std::fs::read_to_string(&seen).unwrap();
    assert!(seen.contains("Reporter note"), "{seen}");
    assert!(!seen.contains("Stranger note"), "{seen}");
    assert!(seen.contains("Pull request note"), "{seen}");
    check_invariants(&world);
}

/// Jira's comments go through the same filter, by Jira's own user names: a
/// reviewer's GitHub login says nothing about who has that name on Jira.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_strangers_jira_comment_is_kept_from_the_agent() {
    let setup = Setup {
        project: "jira: {url: \"{jira}\", project: APP, trusted_users: [Ann]}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let seen = world.root().join("seen.md");
    let run = format!("cat .amaru/context/*.md > {}", seen.display());
    world.scenario(&json!({ "turns": [
        { "when": "implement", "run": [run], "files": { "feature.txt": "done\n" } }
    ] }));
    let by = |id: u64, user: &str| Comment {
        id,
        user: user.into(),
        body: format!("A note by {user}."),
        ..Comment::default()
    };
    // `me` is the project's reviewer on GitHub.
    let users = ["octo", "ann", "jira-bot", "me", "mallory"];
    world.hub.add_jira_issue(JiraIssue {
        key: "APP-1".into(),
        summary: "Add a feature".into(),
        labels: vec!["amaru".into()],
        reporter: "octo".into(),
        comments: (900..).zip(users).map(|(id, u)| by(id, u)).collect(),
        ..JiraIssue::default()
    });
    world.start();
    world.wait_for(1, "AWAITING_REVIEW").await;
    let seen = std::fs::read_to_string(&seen).unwrap();
    for user in ["octo", "ann", "jira-bot"] {
        assert!(
            seen.contains(&format!("A note by {user}.")),
            "{user}: {seen}"
        );
    }
    for user in ["me", "mallory"] {
        assert!(
            !seen.contains(&format!("A note by {user}.")),
            "{user}: {seen}"
        );
    }
    check_invariants(&world);
}

/// The reason of the review of a new pull request, which blocks.
async fn blocked_review(world: &mut World) -> String {
    let pr = me_opens_a_pull_request(world).await;
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    world.start();
    let blocked = world.wait_for(pr, "BLOCKED").await;
    assert!(reviews_by_the_bot(world, pr).is_empty());
    blocked["reason"].as_str().unwrap_or_default().to_owned()
}

/// Reviewers get read-only rights. One whose sandbox does not start, as in a
/// container that forbids it, stops the review at once and says what to do.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_reviewer_without_a_sandbox_stops_the_review_and_says_what_to_do() {
    let mut world = World::new(&REVIEWING).await;
    let refused = "Error: thread/start failed: bwrap: No permissions to create a new namespace";
    world.scenario(&json!({ "turns": [
        reviewer("approve", "Fine."),
        { "when": "review_pr", "stderr": refused },
    ] }));
    let reason = blocked_review(&mut world).await;
    for part in ["seccomp=unconfined", "pr_review.access"] {
        assert!(reason.contains(part), "{reason}");
    }
    let turns = world.turns();
    assert_eq!(turns.len(), 2, "it is not tried again");
    let args = |n: usize| turns[n]["args"].to_string();
    assert!(args(0).contains("--restricted"), "{}", args(0));
    let profile = "default_permissions=";
    assert!(args(1).contains(profile), "{}", args(1));
    check_invariants(&world);
}

/// Grok Build reviews in its own sandbox, without the rights its runtime has
/// for other work. Where the sandbox does not start, the review stops and says
/// what to do.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn grok_reviews_with_read_only_rights() {
    let mut world = World::new(&GROK_REVIEWS).await;
    let pr = me_opens_a_pull_request(&world).await;
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    world.start();
    world.wait_for(pr, "DONE").await;
    assert_eq!(reviews_by_the_bot(&world, pr).len(), 1);
    let turns = world.turns();
    assert_eq!(turns[0]["driver"], "grok");
    let args = turns[0]["args"].to_string();
    assert!(args.contains(r#""--sandbox","strict""#), "{args}");
    assert!(!args.contains("--always-approve"), "{args}");
    check_invariants(&world);

    let mut world = World::new(&GROK_REVIEWS).await;
    let refused = "error: this sandbox could not enforce its deny list on Linux: bwrap exec failed: No such file or directory (os error 2). Install bubblewrap with `apt install -y bubblewrap`.";
    world.scenario(&json!({ "turns": [{ "when": "review_pr", "stderr": refused }] }));
    let reason = blocked_review(&mut world).await;
    for part in ["bubblewrap", "pr_review.access"] {
        assert!(reason.contains(part), "{reason}");
    }
    assert_eq!(world.turns().len(), 1, "it is not tried again");
    check_invariants(&world);
}

/// Bob has no mode Amaru can rely on: it reviews only with full rights.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn bob_reviews_only_where_the_project_gives_full_rights() {
    let mut limited = World::new(&BOB_REVIEWS).await;
    let reason = blocked_review(&mut limited).await;
    assert!(reason.contains("pr_review.access"), "{reason}");
    assert!(limited.turns().is_empty(), "it did not start");
    check_invariants(&limited);
    let full = Setup {
        project: "pr_review: {enabled: true, labels: [needs-review], agents: [second], access: full}\n",
        ..BOB_REVIEWS
    };
    let mut world = World::new(&full).await;
    let pr = me_opens_a_pull_request(&world).await;
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    world.start();
    world.wait_for(pr, "DONE").await;
    assert_eq!(reviews_by_the_bot(&world, pr).len(), 1);
    check_invariants(&world);
}

/// The second reviewer reads until the file this returns second exists, and
/// makes the first one when it starts.
fn hold_second_reviewer(world: &World) -> (PathBuf, PathBuf) {
    let (started, gate) = (world.root().join("started"), world.root().join("go"));
    let hold = format!(
        "touch {}; while [ ! -f {} ]; do sleep 0.2; done",
        started.display(),
        gate.display()
    );
    let mut held = reviewer("approve", "Fine.");
    held["run"] = json!([hold]);
    let fine = || reviewer("approve", "Fine.");
    world.scenario(&json!({ "turns": [fine(), held, fine(), fine()] }));
    (started, gate)
}

/// The author pushes while the second reviewer still reads: the review says
/// what it covers and stays on the commit that was read, and the next round
/// takes the new one.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_push_during_a_review_gets_a_round_of_its_own() {
    let mut world = World::new(&REVIEWING).await;
    let (started, gate) = hold_second_reviewer(&world);
    let pr = me_opens_a_pull_request(&world).await;
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    let read = head(&world, "me/app", UPSTREAM_BRANCH).await;
    world.start();
    world
        .until("the second reviewer reads", |_| started.exists())
        .await;
    let files = [("feature.txt", "better\n")];
    let push = world.hub.push("me/app", UPSTREAM_BRANCH, &files);
    push.await.unwrap();
    let pushed = head(&world, "me/app", UPSTREAM_BRANCH).await;
    std::fs::write(&gate, "").unwrap();
    world.wait_for(pr, "DONE").await;
    let reviews = reviews_by_the_bot(&world, pr);
    let said = |r: &Comment| (r.commit.clone().unwrap(), r.state.clone().unwrap());
    let said: Vec<_> = reviews.iter().map(said).collect();
    assert_eq!(
        said,
        [(read, "COMMENTED".into()), (pushed, "APPROVED".into())]
    );
    assert!(reviews[0].body.contains("Newer commits"));
    only_reviewed(&world, pr);
    check_invariants(&world);
}

/// A pull request has one ticket at a time: an issue's ticket does not take
/// over the one under review, and a review is not claimed of one that an
/// issue's ticket works on.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_pull_request_is_reviewed_or_worked_on_but_never_both() {
    let setup = Setup {
        project: "pr_review: {max_rounds: unlimited, quiet_period: 0}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let number = plain_issue(&world);
    let pr = alice_opens_a_pull_request(&world, Some(number)).await;
    world.start();
    let review = json!({ "issue": format!("me/app#{pr}"), "review": true });
    let (status, answer) = claim_with(&world, &review).await;
    assert!(status < 300, "{status}: {answer}");
    world.wait_for(pr, "AWAITING_REVIEW").await;
    let issue = format!("me/app#{number}");
    claimed(&world, &issue, "takeover").await;
    let blocked = world.wait_for(number, "BLOCKED").await;
    let reason = blocked["reason"].as_str().unwrap_or_default();
    assert!(reason.contains(&format!("reviews PR #{pr}")), "{reason}");
    let tickets = world.tickets().await;
    let reviewing = tickets.iter().find(|t| t["goal"] == "review").unwrap();
    for (ticket, action) in [(reviewing, "cancel"), (&blocked, "unblock")] {
        let path = format!("/api/tickets/{}/{action}", ticket["id"]);
        let (status, answer) = call(&world, "POST", &path, &json!({})).await;
        assert!(status < 300, "{action}: {status}: {answer}");
    }
    // The issue's ticket has a pull request of its own now, and a claim of its
    // review adds no ticket.
    let done = world.wait_for(number, "AWAITING_REVIEW").await;
    let own = json!({ "issue": format!("me/app#{}", done["pr_number"]), "review": true });
    claim_with(&world, &own).await;
    assert_eq!(reviews_by_the_bot(&world, pr).len(), 1);
    assert_eq!(world.tickets().await.len(), 2);
    check_invariants(&world);
}

/// The built-in reviewer: a labelled pull request gets a review from every
/// reviewer and one verdict, then another round after a push, across a
/// restart, and nothing else happens to it.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn reviews_a_labelled_pull_request_in_two_rounds() {
    let (mut world, pr, unlabelled) = labelled_and_not().await;
    world.start();
    world.wait_for(pr, "AWAITING_REVIEW").await;
    let first = reviews_by_the_bot(&world, pr).remove(0);
    assert_eq!(first.state.as_deref(), Some("CHANGES_REQUESTED"));
    assert!(first.body.contains("The design holds."));
    assert!(first.body.contains("feature.txt:1 is wrong."));
    assert!(first.body.contains("\n\n---\n\nYour turn, @me\n"));
    // It waits for the author's push, which asks nothing of the operator.
    notified(&world, &[]).await;

    world.kill().await;
    let (branch, files) = (UPSTREAM_BRANCH, [("feature.txt", "right\n")]);
    world.hub.push("me/app", branch, &files).await.unwrap();
    let pushed = head(&world, "me/app", branch).await;
    world.start();
    let ticket = world.wait_for(pr, "DONE").await;
    assert_eq!(ticket["goal"], "review");
    let reviews = reviews_by_the_bot(&world, pr);
    assert_eq!(reviews.len(), 2, "{reviews:#?}");
    assert_eq!(reviews[1].state.as_deref(), Some("APPROVED"));
    assert!(reviews[1].body.contains("\n\n---\n\nApproved, @me\n"));
    assert_eq!(kinds(&world), ["review_pr"; 4]);
    notified(&world, &[("finished", true)]).await;
    assert_eq!(head(&world, "me/app", branch).await, pushed);
    only_reviewed(&world, pr);
    assert!(reviews_by_the_bot(&world, unlabelled).is_empty());
    assert_eq!(world.tickets().await.len(), 1);
    check_invariants(&world);
}

/// A reviewer that comments on a line of the change and on one that is not in
/// it, then approves; what it could read the second time goes to the file.
async fn comments_on_lines() -> (World, u64, PathBuf) {
    let setup = Setup {
        project: "pr_review: {enabled: true, labels: [needs-review], max_rounds: 2, verdict: true, quiet_period: 0}\n",
        ..DEFAULT
    };
    let world = World::new(&setup).await;
    let read = world.root().join("read");
    let mut first = reviewer("request_changes", "One problem.");
    first["comments"] = json!([
        { "path": "feature.txt", "line": 1, "body": "@done is not a word" },
        { "path": "feature.txt", "line": 99, "body": "Nothing is here" },
    ]);
    let mut second = reviewer("approve", "Fixed.");
    let copy = format!("cp .amaru/context/pr-reviews.md {}", read.display());
    second["run"] = json!([copy]);
    world.scenario(&json!({ "turns": [first, second] }));
    let pr = me_opens_a_pull_request(&world).await;
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    (world, pr, read)
}

/// The one comment on a line that the first review came with. The other finding
/// is in its text.
fn comment_on_a_line(world: &World, pr: u64) -> Comment {
    let review = reviews_by_the_bot(world, pr).remove(0);
    assert_eq!(review.state.as_deref(), Some("CHANGES_REQUESTED"));
    assert!(!review.body.contains("is not a word"), "{}", review.body);
    let moved = "### `feature.txt:99`\n\nNothing is here";
    assert!(review.body.contains(moved), "{}", review.body);
    let pull = world.hub.item("me/app", pr).unwrap().pr.unwrap();
    let mut comments = pull.line_comments;
    assert_eq!(comments.len(), 1, "{comments:#?}");
    let comment = comments.remove(0);
    let said = (comment.user.as_str(), comment.body.as_str());
    assert_eq!(said, ("bot", "@done is not a word"));
    let place = (comment.path.as_deref(), comment.line);
    assert_eq!(place, (Some("feature.txt"), Some(1)));
    assert_eq!(comment.commit, review.commit);
    comment
}

/// What a reviewer says about a line of the change is a comment on that line,
/// which its author can answer; the next round reads both.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_reviewer_comments_on_the_lines_it_means() {
    let (mut world, pr, read) = comments_on_lines().await;
    world.start();
    world.wait_for(pr, "AWAITING_REVIEW").await;
    let comment = comment_on_a_line(&world, pr);
    let reviewed = comment.commit.clone().unwrap();
    let answer = Comment {
        user: "me".into(),
        body: "It is now".into(),
        in_reply_to: Some(comment.id),
        ..comment
    };
    world.hub.add_line_comment("me/app", pr, answer).unwrap();
    let files = [("feature.txt", "right\n")];
    let push = world.hub.push("me/app", UPSTREAM_BRANCH, &files);
    push.await.unwrap();
    world.wait_for(pr, "DONE").await;
    let read = std::fs::read_to_string(read).unwrap();
    let place = format!("on `feature.txt:1` of commit `{}`", &reviewed[..7]);
    assert!(read.contains(&place), "{read}");
    assert!(read.contains("is not a word"), "{read}");
    assert!(read.contains("It is now"), "{read}");
    assert_eq!(reviews_by_the_bot(&world, pr).len(), 2);
    only_reviewed(&world, pr);
    check_invariants(&world);
}

/// A review of alice's pull request over `rounds` rounds, whose next round waits
/// `quiet` for her to finish: the first reviewer asks for changes with a
/// comment on each of `lines` of `feature.txt`, the second approves, and copies
/// what it read of the pull request's reviews to the file it gives back.
async fn alice_is_reviewed(rounds: u32, quiet: &str, lines: &[&str]) -> (World, u64, PathBuf) {
    let project = format!(
        "pr_review: {{enabled: true, labels: [needs-review], max_rounds: {rounds}, verdict: true, quiet_period: \"{quiet}\"}}\n"
    );
    let setup = Setup {
        project: Box::leak(project.into_boxed_str()),
        ..DEFAULT
    };
    let world = World::new(&setup).await;
    let read = world.root().join("read");
    let mut first = reviewer("request_changes", "Problems.");
    let comments: Vec<Value> = lines
        .iter()
        .map(|body| json!({ "path": "feature.txt", "line": 1, "body": body }))
        .collect();
    first["comments"] = json!(comments);
    let mut second = reviewer("approve", "Settled.");
    second["run"] = json!([format!(
        "cp .amaru/context/pr-reviews.md {}",
        read.display()
    )]);
    world.scenario(&json!({ "turns": [first, second] }));
    let pr = alice_opens_a_pull_request(&world, None).await;
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    (world, pr, read)
}

/// The bot's comments on lines of `pr`, as it posted them.
fn bots_line_comments(world: &World, pr: u64) -> Vec<Comment> {
    let pull = world.hub.item("me/app", pr).unwrap().pr.unwrap();
    let mut comments = pull.line_comments;
    comments.retain(|c| c.user == "bot");
    comments
}

/// alice answers `comment` of the review in its thread.
fn alice_answers(world: &World, pr: u64, comment: &Comment, body: &str) {
    let answer = Comment {
        user: "alice".into(),
        body: body.into(),
        in_reply_to: Some(comment.id),
        ..comment.clone()
    };
    world.hub.add_line_comment("me/app", pr, answer).unwrap();
}

/// alice answers a finding without pushing: round 2, about the same commit,
/// reads her answer.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn an_answer_without_a_push_gets_a_round_that_reads_it() {
    let (mut world, pr, read) = alice_is_reviewed(2, "0", &["@done is not a word"]).await;
    world.start();
    world.wait_for(pr, "AWAITING_REVIEW").await;
    let comment = bots_line_comments(&world, pr).remove(0);
    alice_answers(&world, pr, &comment, "It is one in this project");
    world.wait_for(pr, "DONE").await;
    let read = std::fs::read_to_string(read).unwrap();
    assert!(read.contains("It is one in this project"), "{read}");
    let reviews = reviews_by_the_bot(&world, pr);
    assert_eq!(reviews.len(), 2);
    assert_eq!(reviews[1].commit, reviews[0].commit, "nothing was pushed");
    assert_eq!(reviews[1].state.as_deref(), Some("APPROVED"));
    check_invariants(&world);
}

/// alice answers two findings one after the other and pushes, with polls of
/// the daemon in between, each within the quiet period of the one before: one
/// round reads all of it. Without the wait the first answer would have a round
/// of its own, about the commit before the push.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn answers_and_a_push_in_a_row_get_one_round() {
    let lines = ["@done is not a word", "Say what is done"];
    let (mut world, pr, read) = alice_is_reviewed(3, "8s", &lines).await;
    world.start();
    world.wait_for(pr, "AWAITING_REVIEW").await;
    let comments = bots_line_comments(&world, pr);
    assert_eq!(comments.len(), 2, "{comments:#?}");
    alice_answers(&world, pr, &comments[0], "It is one here");
    wait_for_two_polls(&world).await;
    alice_answers(&world, pr, &comments[1], "Done now");
    wait_for_two_polls(&world).await;
    assert_eq!(reviews_by_the_bot(&world, pr).len(), 1, "waits for alice");
    let files = [("feature.txt", "the parser is done\n")];
    let head = world
        .hub
        .push("alice/app", ALICE_BRANCH, &files)
        .await
        .unwrap();
    let two = |w: &World| reviews_by_the_bot(w, pr).len() == 2;
    world.until("round 2 is posted", two).await;
    wait_for_two_polls(&world).await;
    let reviews = reviews_by_the_bot(&world, pr);
    assert_eq!(reviews.len(), 2, "one round for all of it");
    assert_eq!(reviews[1].commit.as_deref(), Some(head.as_str()));
    let read = std::fs::read_to_string(read).unwrap();
    for answer in ["It is one here", "Done now"] {
        assert!(read.contains(answer), "{answer}: {read}");
    }
    world.wait_for(pr, "AWAITING_REVIEW").await;
    check_invariants(&world);
}

/// alice's pull request, then one of mine, both labelled for a review.
async fn two_labelled_pull_requests(world: &World) -> (u64, u64) {
    let first = alice_opens_a_pull_request(world, None).await;
    let second = me_opens_a_pull_request(world).await;
    for pr in [first, second] {
        world.hub.add_label("me/app", pr, "needs-review").unwrap();
    }
    (first, second)
}

/// With one review at work at most, the second labelled pull request waits
/// until the review of the first is posted.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_limit_of_one_reviews_the_second_once_the_first_is_posted() {
    let setup = Setup {
        project: "pr_review: {enabled: true, labels: [needs-review], max_open: 1, max_rounds: 2}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let gate = world.root().join("go");
    let mut held = reviewer("comment", "First.");
    held["run"] = json!([format!(
        "while [ ! -f {} ]; do sleep 0.2; done",
        gate.display()
    )]);
    world.scenario(&json!({ "turns": [held, reviewer("comment", "Second.")] }));
    let (first, second) = two_labelled_pull_requests(&world).await;
    world.start();
    let runs = |t: &Value| t["state"] != "QUEUED";
    world
        .ticket_where(first, "the first review runs", runs)
        .await;
    wait_for_two_polls(&world).await;
    let tickets = world.tickets().await;
    assert_eq!(tickets.len(), 1, "{tickets:#?}");
    std::fs::write(&gate, "").unwrap();
    world.wait_for(first, "AWAITING_REVIEW").await;
    world.wait_for(second, "AWAITING_REVIEW").await;
    assert_eq!(reviews_by_the_bot(&world, first).len(), 1);
    assert_eq!(reviews_by_the_bot(&world, second).len(), 1);
    check_invariants(&world);
}

/// The review of alice's pull request asks for a change on a line and waits
/// for her next push, and a person adopts the pull request in `mode`: the
/// review ends with a link to the new ticket, which fixes the finding first.
/// Gives the pull request, the head of alice's branch, the bot's line comment,
/// and the new ticket once it waits for reviewers.
async fn adopted_under_review(mode: &str) -> (World, u64, String, Comment, Value) {
    let (mut world, pr, _) = alice_is_reviewed(2, "0", &["Say what is done"]).await;
    let mut first = reviewer("request_changes", "Problems.");
    first["comments"] = json!([{ "path": "feature.txt", "line": 1, "body": "Say what is done" }]);
    world.scenario(&json!({ "turns": [first, docs_turn()] }));
    if mode == "babysit" {
        world.hub.grant("alice/app", "bot").unwrap();
    }
    world.start();
    world.wait_for(pr, "AWAITING_REVIEW").await;
    let comment = bots_line_comments(&world, pr).remove(0);
    let alice_head = head(&world, "alice/app", ALICE_BRANCH).await;
    claimed(&world, &format!("me/app#{pr}"), mode).await;
    let what = "the adopting ticket waits for reviewers";
    let waits = |t: &Value| t["data"]["from_review"].is_number() && t["state"] == "AWAITING_REVIEW";
    let ticket = world.ticket_where(pr, what, waits).await;
    let review = world.wait_for(pr, "CANCELLED").await;
    assert_eq!(review["data"]["adopted_in"], ticket["id"]);
    assert_eq!(ticket["data"]["from_review"], review["id"]);
    let reason = format!("adopted in ticket {}", ticket["id"]);
    assert_eq!(review["reason"], reason.as_str());
    assert_eq!(
        kinds(&world)[..2],
        ["review_pr", "address_review"],
        "fixes first"
    );
    assert_eq!(reviews_by_the_bot(&world, pr).len(), 1, "no review since");
    (world, pr, alice_head, comment, ticket)
}

/// Amaru reviews alice's pull request and a person takes it over: the new pull
/// request holds her commits and the fix, and supersedes hers.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_pull_request_under_review_is_taken_over() {
    let (world, pr, alice_head, comment, ticket) = Box::pin(adopted_under_review("takeover")).await;
    let new = took_over(&world, pr, &ticket, &alice_head).await;
    let item = world.hub.item("me/app", pr).unwrap();
    let replies = &item.pr.as_ref().unwrap().line_comments;
    let in_thread = |c: &Comment| c.user == "bot" && c.in_reply_to == Some(comment.id);
    assert!(replies.iter().any(in_thread), "{replies:#?}");
    let branch = format!("{}:docs.txt", new.pr.unwrap().head_ref);
    assert_eq!(
        git(&world.hub.repo_path("bot/app"), &["show", &branch]).await,
        "docs"
    );
    check_invariants(&world);
}

/// The same with a babysit: the fix is on alice's branch, and the thread of the
/// finding is answered.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_pull_request_under_review_is_babysat() {
    let (world, pr, _, comment, ticket) = Box::pin(adopted_under_review("babysit")).await;
    assert_eq!(ticket["pr_number"], pr);
    let fork = world.hub.repo_path("alice/app");
    let pushed = format!("{ALICE_BRANCH}:docs.txt");
    assert_eq!(git(&fork, &["show", &pushed]).await, "docs");
    let item = world.hub.item("me/app", pr).unwrap();
    let replies = &item.pr.as_ref().unwrap().line_comments;
    let in_thread = |c: &Comment| c.user == "bot" && c.in_reply_to == Some(comment.id);
    assert!(replies.iter().any(in_thread), "{replies:#?}");
    assert_eq!(world.hub.pulls("me/app").len(), 1, "no new pull request");
    check_invariants(&world);
}

/// Wait until the daemon listed the open pull requests twice more: what the
/// first list asked for is claimed by then.
async fn wait_for_two_polls(world: &World) {
    let lists = |w: &World| {
        let requests = w.hub.requests();
        let list =
            |r: &&String| r.starts_with("GET /repos/me/app/pulls?") && r.contains("state=open");
        requests.iter().filter(list).count()
    };
    let before = lists(world);
    let what = "two more lists of the pull requests";
    world.until(what, |w| lists(w) >= before + 2).await;
}

/// Only a review request to the bot's account starts a review, and the review
/// answers it: a push starts none, asking again does.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn reviews_a_pull_request_only_when_asked_to() {
    let setup = Setup {
        project: "pr_review: {enabled: true, requested_from: [bot]}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let pr = me_opens_a_pull_request(&world).await;
    let ask = |world: &World, login: &str| world.hub.request_review("me/app", pr, login).unwrap();
    ask(&world, "alice");
    world.start();
    wait_for_two_polls(&world).await;
    assert!(world.tickets().await.is_empty(), "only alice was asked");
    ask(&world, "bot");
    world.wait_for(pr, "DONE").await;
    assert_eq!(requested_reviewers(&world, pr), ["alice"]);
    let files = [("feature.txt", "right\n")];
    let push = world.hub.push("me/app", UPSTREAM_BRANCH, &files);
    push.await.unwrap();
    wait_for_two_polls(&world).await;
    assert_eq!(
        reviews_by_the_bot(&world, pr).len(),
        1,
        "a push asks for nothing"
    );
    ask(&world, "bot");
    let twice = |w: &World| reviews_by_the_bot(w, pr).len() == 2;
    world.until("a second review", twice).await;
    check_invariants(&world);
}

/// The bot rejected a labelled pull request in its last round. The label stays
/// and a push starts nothing, but asking the bot to review again does.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_rejected_pull_request_is_reviewed_again_when_asked_to() {
    let setup = Setup {
        project: "pr_review: {enabled: true, labels: [needs-review], verdict: true}\n",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    world.scenario(&json!({ "turns": [
        reviewer("request_changes", "feature.txt:1 is wrong."),
        reviewer("approve", "Fixed."),
    ] }));
    let pr = me_opens_a_pull_request(&world).await;
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    world.start();
    world.wait_for(pr, "DONE").await;
    let files = [("feature.txt", "right\n")];
    let push = world.hub.push("me/app", UPSTREAM_BRANCH, &files);
    push.await.unwrap();
    wait_for_two_polls(&world).await;
    assert_eq!(reviews_by_the_bot(&world, pr).len(), 1, "no round is left");
    world.hub.request_review("me/app", pr, "bot").unwrap();
    let twice = |w: &World| reviews_by_the_bot(w, pr).len() == 2;
    world.until("a second review", twice).await;
    wait_for_two_polls(&world).await;
    let states = reviews_by_the_bot(&world, pr);
    let states: Vec<_> = states.iter().map(|r| r.state.as_deref()).collect();
    assert_eq!(states, [Some("CHANGES_REQUESTED"), Some("APPROVED")]);
    only_reviewed(&world, pr);
    check_invariants(&world);
}

fn system_step(id: &str, action: &str, agent: &str) -> Value {
    json!({"id": id, "name": id, "kind": "system", "action": action, "agent": agent})
}

/// Give the pull request label to a workflow with a reviewer for each step and
/// a person's approval before the post, and leave the default to the built-in.
async fn map_gated_review(world: &World) {
    let nodes = vec![
        system_step("design", "review", "claude"),
        system_step("security", "review", "second"),
        json!({"id": "approve", "name": "approve", "kind": "human", "request": "approval", "prompt": "Post it?"}),
        system_step("post", "post_review", ""),
    ];
    let id = publish_steps(world, nodes).await;
    map_label(world, &id).await;
}

/// Give the pull request label to the workflow `id`.
async fn map_label(world: &World, id: &Value) {
    let path = "/api/projects/workflows";
    let rows = json!([{"item": "pull_request", "label": "needs-review", "workflow_id": id}]);
    let mapping = json!({"repo": "me/app", "mappings": rows});
    let (status, mapped) = call(world, "PUT", path, &mapping).await;
    assert_eq!(status, 200, "{mapped}");
}

/// Wait until the ticket of `pr` stops for an approval, and answer it.
async fn answer_review(world: &World, pr: u64, answer: &Value) {
    world.wait_for(pr, "BLOCKED").await;
    assert!(reviews_by_the_bot(world, pr).is_empty());
    let approval = open_approval(world).await;
    let path = format!("/api/interventions/{}/answer", approval["id"]);
    let (status, answered) = call(world, "POST", &path, answer).await;
    assert_eq!(status, 200, "{answered}");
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

/// Give the pull request label to a workflow that goes back to its reviewer when
/// a person rejects the review.
async fn map_review_sent_back(world: &World) {
    let mut review = system_step("review", "review", "claude");
    review["max_visits"] = json!(3);
    let nodes = vec![
        review,
        json!({"id": "approve", "name": "approve", "kind": "human", "request": "approval", "prompt": "Post it?"}),
        system_step("post", "post_review", ""),
    ];
    let back = json!({"id": "back", "from": "approve", "to": "review", "on": "failed"});
    let id = publish_with(world, nodes, &[back]).await;
    map_label(world, &id).await;
}

/// A person rejects a review with a comment, and the workflow goes back to its
/// reviewer, who has the comment and the review it is about. Only the second
/// review goes out.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_rejected_review_goes_back_to_its_reviewer() {
    let mut world = World::new(&REVIEWING).await;
    let kept = world.root().join("earlier");
    let keep = format!(
        "cp .amaru/context/your-earlier-review.md {}",
        kept.display()
    );
    let mut second = reviewer("comment", "Only the parser.");
    second["run"] = json!([keep]);
    let first = reviewer("comment", "The parser and the names.");
    world.scenario(&json!({ "turns": [first, second] }));
    world.start();
    map_review_sent_back(&world).await;
    let pr = me_opens_a_pull_request(&world).await;
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    let comment = "Drop the second finding";
    answer_review(&world, pr, &json!({"approved": false, "comment": comment})).await;
    world
        .until("the reviewer starts over", |w| w.turns().len() == 2)
        .await;
    answer_review(&world, pr, &json!({"approved": true})).await;
    world.wait_for(pr, "DONE").await;
    let earlier = std::fs::read_to_string(kept).unwrap();
    assert_eq!(earlier, "The parser and the names.");
    let turns = world.turns();
    let told = |n: usize| turns[n]["prompt"].as_str().unwrap().contains(comment);
    assert_eq!([told(0), told(1)], [false, true]);
    let reviews = reviews_by_the_bot(&world, pr);
    assert_eq!(reviews.len(), 1, "{reviews:#?}");
    assert!(reviews[0].body.contains("Only the parser."));
    check_invariants(&world);
}

/// Give the pull request label to a workflow that asks a person before each later
/// round, and waits again when they say no.
async fn map_rounds_a_person_decides_on(world: &World) {
    let mut wait = system_step("wait", "await_review", "");
    wait["max_visits"] = json!(5);
    let nodes = vec![
        system_step("review", "review", "claude"),
        system_step("post", "post_review", ""),
        wait,
        json!({"id": "approve", "name": "approve", "kind": "human", "request": "approval", "prompt": "Again?"}),
    ];
    let back = json!({"id": "back", "from": "approve", "to": "wait", "on": "failed"});
    let id = publish_with(world, nodes, &[back]).await;
    map_label(world, &id).await;
}

/// A person says no to another round: the push it was for asks no more, and the
/// next push does.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_declined_round_waits_for_the_next_push() {
    let mut world = World::new(&REVIEWING).await;
    world.scenario(&json!({ "turns": [reviewer("comment", "Fine.")] }));
    world.start();
    map_rounds_a_person_decides_on(&world).await;
    let pr = me_opens_a_pull_request(&world).await;
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    world.wait_for(pr, "AWAITING_REVIEW").await;
    for text in ["better\n", "best\n"] {
        let files = [("feature.txt", text)];
        let push = world.hub.push("me/app", UPSTREAM_BRANCH, &files);
        push.await.unwrap();
        world.wait_for(pr, "BLOCKED").await;
        let approval = open_approval(&world).await;
        let path = format!("/api/interventions/{}/answer", approval["id"]);
        let (status, _) = call(&world, "POST", &path, &json!({"approved": false})).await;
        assert_eq!(status, 200);
        world.wait_for(pr, "AWAITING_REVIEW").await;
        wait_for_two_polls(&world).await;
        world.wait_for(pr, "AWAITING_REVIEW").await;
        let (_, open) = call(&world, "GET", "/api/interventions", &Value::Null).await;
        assert_eq!(open, json!([]), "asked again");
    }
    assert_eq!(reviews_by_the_bot(&world, pr).len(), 1);
    check_invariants(&world);
}

/// A label picks the project's own review workflow: its two steps, each with a
/// reviewer of its own, read one commit across a push and a restart, and what
/// they wrote goes out as one review once a person approves it.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_project_reviews_with_a_workflow_of_its_own() {
    let mut world = World::new(&REVIEWING).await;
    let (started, gate) = hold_second_reviewer(&world);
    world.start();
    map_gated_review(&world).await;
    let pr = me_opens_a_pull_request(&world).await;
    let read = head(&world, "me/app", UPSTREAM_BRANCH).await;
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    world
        .until("the second step's reviewer reads", |_| started.exists())
        .await;
    world.kill().await;
    let files = [("feature.txt", "better\n")];
    let push = world.hub.push("me/app", UPSTREAM_BRANCH, &files);
    push.await.unwrap();
    std::fs::write(&gate, "").unwrap();
    world.start();
    answer_review(&world, pr, &json!({"approved": true})).await;
    world.wait_for(pr, "DONE").await;
    let item = world.hub.item("me/app", pr).unwrap();
    assert_eq!(bot_comments(&item).count(), 0, "it says nothing before");
    let reviews = reviews_by_the_bot(&world, pr);
    assert_eq!(reviews.len(), 1, "{reviews:#?}");
    assert_eq!(reviews[0].commit.as_deref(), Some(read.as_str()));
    for name in ["## claude", "## second", "Newer commits"] {
        assert!(reviews[0].body.contains(name), "{}", reviews[0].body);
    }
    // The first step's reviewer took no second turn.
    assert_eq!(kinds(&world), ["review_pr"; 3]);
    check_invariants(&world);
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
        // The close, not an edit of the description.
        body_has: Some("\"state\"".into()),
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

/// GitHub posts the comment that links the upstream pull request, but its
/// answer is lost: the next attempt finds the comment, though the bot is an
/// ordinary account, and does not post it again.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn links_the_upstream_pull_request_once_when_the_answer_is_lost() {
    let mut world = World::new(&PROMOTE).await;
    let body = "Adds the feature the issue asks for.";
    world.scenario(&contributor_turns(&[draft(body)]));
    let (number, ticket) = world.issue_to_pull_request().await;
    let fork_pr = opened_inside_the_fork(&world, number, &ticket);
    let approval = promote(&world, number, &ticket).await;
    world.hub.fail(Fault {
        method: "POST".into(),
        path: format!("/repos/me/app/issues/{number}/comments"),
        status: 502,
        after: true,
        times: 1,
        body_has: None,
    });
    answer_approval(&world, &approval, &json!({"approved": true})).await;
    let upstream = opened_upstream(&world, number, fork_pr, body).await;
    merged_upstream(&world, number, upstream).await;
}

const FORK_ISSUES: Setup = Setup {
    intake: ", fork_issues: true",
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
    assert_eq!(
        closing_line(&pull.body),
        format!("Refs bot/app#{number}"),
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
    assert!(
        closing_line(body).starts_with(&format!("Closes #{fork}")),
        "{body}"
    );
    assert_eq!(world.hub.pulls("bot/app").len(), 1);
    // Each issue was told on its own repository.
    let notes = (
        opened_notes(&world, "me/app", fork),
        opened_notes(&world, "bot/app", fork),
    );
    assert_eq!(notes, (1, 1));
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
        body_has: None,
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

/// Wait until `ticket` sits on the project's base, its parent merged.
async fn moved_to_main(world: &World, ticket: &Value) {
    let path = format!("/api/tickets/{}/events?after=0", ticket["id"]);
    for _ in 0..240 {
        let (_, log) = call(world, "GET", &path, &Value::Null).await;
        let events = log["events"].as_array().unwrap();
        if events.iter().any(|e| e["kind"] == "RETARGETED") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("never moved to main\n{}", world.log());
}

/// Fork issue #2 depends on fork issue #1: its pull request inside the fork
/// targets #1's branch, and it cannot be promoted before #1 is done. Once #1
/// merged upstream, it goes upstream on `main` with only its own commit.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_stacked_fork_ticket_promotes_after_its_parent_merges() {
    // The parent implements first (the child waits for its pull request),
    // with the default `feature.txt`; the child adds its own file.
    let parent_work = json!({ "when": "implement" });
    let child_work = json!({ "when": "implement", "files": { "child.txt": "child\n" } });
    let first_draft = draft_issue("Adds the feature.", "Add the feature");
    let second_draft = draft_issue("Extends it.", "Extend the feature");
    let turns = [parent_work, child_work, first_draft, second_draft];
    let (mut world, parent) = fork_issue_world(&turns).await;
    let (child, first, second) = stacked_fork_tickets(&mut world, parent).await;
    promote_refused(&world, &second).await;
    // The parent goes upstream and merges.
    promote_and_approve(&world, parent).await;
    let branch = first["branch"].as_str().unwrap();
    let upstream = upstream_pull_of(&world, branch, "Adds the feature.", 1).await;
    let issue = upstream_issue_of(&world, parent, "Add the feature");
    merged_fork_issue(&world, parent, issue, upstream).await;
    // Then the child, onto `main` with its own commit only. It awaits review
    // already, and leaves that state to move there: wait for the move.
    moved_to_main(&world, &second).await;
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
    daemon: HOSTS_ON,
    policy: "poll_interval: 1s, bot_login: bot, guard_enabled: false, max_parallel: 0",
    ..DEFAULT
};

/// Wait for the daemon's /api/hosts to show `name` as online.
async fn wait_host_online(world: &World, name: &str) {
    for _ in 0..120 {
        let url = world.url("/api/hosts").await;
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

/// An issue taken to a pull request waiting for review on host `mac1`,
/// whose implement turn leaves build output: the ticket and its worktree.
async fn reviewed_on_mac1(world: &mut World) -> (Value, PathBuf) {
    world.scenario(&json!({ "turns": [build_output_turns()["turns"][0].clone()] }));
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    world.start_host("mac1").await;
    wait_host_online(world, "mac1").await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    assert_eq!(ticket["host"], "mac1");
    assert_work_on_host(world, "mac1", &ticket);
    let worktree = PathBuf::from(ticket["worktree"].as_str().unwrap());
    assert!(worktree.join("build-out/big").exists());
    (ticket, worktree)
}

/// The worktree of host `host` the Disk page lists, which it offers to
/// free the build output of.
async fn cleanable_on(world: &World, host: &str) -> Value {
    let (status, page) = call(world, "GET", "/api/worktrees", &Value::Null).await;
    assert_eq!(status, 200, "{page}");
    let listed: Vec<&Value> = (page["worktrees"].as_array().unwrap().iter())
        .filter(|w| w["host"] == host)
        .collect();
    assert_eq!(listed.len(), 1, "{page}");
    assert_eq!(listed[0]["build"]["cleanable"], true, "{page}");
    listed[0].clone()
}

/// The payloads of the ticket's events of `kind`.
async fn payloads(world: &World, ticket: &Value, kind: &str) -> Vec<Value> {
    let events = format!("/api/tickets/{}/events?after=0", ticket["id"]);
    let (_, page) = call(world, "GET", &events, &Value::Null).await;
    (page["events"].as_array().unwrap().iter())
        .filter(|e| e["kind"] == kind)
        .map(|e| e["payload"].clone())
        .collect()
}

/// The build output of a worktree kept for review on a host is freed there
/// when a person asks from the Disk page, and nothing else: the checkout,
/// the branch and the scratch file stay. Fails if the request only covers
/// the daemon's machine, or acts on a path of the daemon's disk.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_hosts_reviewed_worktree_has_its_build_output_freed_on_request() {
    // An hour idle: the daemon does not free it by itself during the test.
    let setup = Setup {
        project: "workspace:\n  clean: {run: \"rm -rf build-out\", after: 1h}\n",
        ..HOST_SETUP
    };
    let mut world = World::new(&setup).await;
    let (ticket, worktree) = reviewed_on_mac1(&mut world).await;
    let listed = cleanable_on(&world, "mac1").await;

    let request = json!({
        "build": true,
        "worktrees": [{ "host": "mac1", "path": listed["path"] }],
    });
    let (status, freed) = call(&world, "POST", "/api/worktrees/clean", &request).await;
    assert_eq!(status, 200, "{freed}");
    assert_eq!(freed["freed"][0]["host"], "mac1", "{freed}");
    assert_eq!(freed["offline"], json!([]), "{freed}");
    assert!(!worktree.join("build-out").exists());
    let scratch = std::fs::read_to_string(worktree.join("scratch.txt")).unwrap();
    assert_eq!(scratch, "kept\n");
    assert!(worktree.join("feature.txt").exists());
    assert!(worktree.join(".amaru/build-cleaned").exists());
    let branch = git(&worktree, &["branch", "--show-current"]).await;
    assert_eq!(branch, ticket["branch"].as_str().unwrap());
    let cleaned = payloads(&world, &ticket, "BUILD_CLEANED").await;
    assert_eq!(cleaned.len(), 1, "{cleaned:?}");
    assert_eq!(cleaned[0]["host"], "mac1");
    check_invariants(&world);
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

/// The daemon's `/api/hosts`.
async fn hosts_api(world: &World) -> Value {
    let url = world.url("/api/hosts").await;
    let out = Command::new("curl")
        .args(["-sS", "--noproxy", "*", "--max-time", "2", &url])
        .output()
        .await
        .unwrap();
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

/// Script implement turns that wait until two of them run at once, then
/// until the gate file exists; the gate's path.
fn two_turns_side_by_side(world: &World) -> PathBuf {
    let (running, go) = (world.root().join("running"), world.root().join("go"));
    std::fs::create_dir_all(&running).unwrap();
    let both = format!(
        "touch {0}/$$; while [ $(ls {0} | wc -l) -lt 2 ]; do sleep 0.2; done; \
         while [ ! -f {1} ]; do sleep 0.2; done",
        running.display(),
        go.display()
    );
    let turn = json!({ "when": "implement", "files": { "feature.txt": "done\n" }, "run": [both] });
    world.scenario(&json!({ "turns": [turn, turn] }));
    go
}

/// Wait until both scripted turns run, and check that `/api/hosts` shows
/// both tickets on `mac1` with its two slots.
async fn both_hold_the_host(world: &World) {
    let running = world.root().join("running");
    let started = |_: &World| std::fs::read_dir(&running).map_or(0, Iterator::count) == 2;
    world
        .until("both implement turns run at once", started)
        .await;
    let hosts = hosts_api(world).await;
    assert_eq!(hosts[0]["name"], "mac1", "{hosts:#}");
    assert_eq!(hosts[0]["slots"], 2, "{hosts:#}");
    let held = hosts[0]["tickets"].as_array().map_or(0, Vec::len);
    assert_eq!(held, 2, "both tickets hold the host: {hosts:#}");
}

/// Both tickets ran on `mac1`, each in its own worktree there, and each
/// opened a pull request.
fn on_their_own_worktrees_on_mac1(world: &World, t1: &Value, t2: &Value) {
    for ticket in [t1, t2] {
        assert_eq!(ticket["host"], "mac1");
        assert_work_on_host(world, "mac1", ticket);
    }
    assert_ne!(
        t1["worktree"], t2["worktree"],
        "each ticket has its own worktree"
    );
    assert_eq!(world.hub.pulls("me/app").len(), 2);
}

/// Scenario 2b: one host with `slots: 2` and two issues. Each implement
/// turn waits until both have started, so they only get past it when the
/// host runs the two tickets side by side under one root; they then wait
/// for the test to have looked at `/api/hosts`.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_host_with_two_slots_works_two_issues_at_the_same_time() {
    let setup = Setup {
        daemon: "hosts: {enabled: true, hosts: {mac1: {slots: 2}}}\n",
        ..HOST_SETUP
    };
    let mut world = World::new(&setup).await;
    let go = two_turns_side_by_side(&world);
    let numbers = ["Feature one", "Feature two"].map(|title| {
        world
            .hub
            .open_issue("me/app", issue(title, &["amaru"]))
            .unwrap()
    });
    world.start();
    world.start_host("mac1").await;
    wait_host_online(&world, "mac1").await;
    both_hold_the_host(&world).await;
    std::fs::write(&go, "").unwrap();
    let (t1, t2) = tokio::join!(
        world.wait_for(numbers[0], "AWAITING_REVIEW"),
        world.wait_for(numbers[1], "AWAITING_REVIEW"),
    );
    on_their_own_worktrees_on_mac1(&world, &t1, &t2);
    check_invariants(&world);
}

/// Hosts on, and the daemon's machine at one ticket at once.
const ONE_HERE_SETUP: Setup = Setup {
    daemon: HOSTS_ON,
    policy: "poll_interval: 1s, bot_login: bot, guard_enabled: false, max_parallel: 1",
    ..DEFAULT
};

/// Change the policy as the settings page does.
async fn set_policy(world: &World, changes: &Value) {
    let (status, body) = call(world, "PUT", "/api/settings/policy", changes).await;
    assert_eq!(status, 200, "{body}");
}

/// Scenario 2c: with hosts on and no host online, an issue starts on the
/// daemon's machine. `max_parallel` goes to 0 while it implements: the
/// ticket, whose worktree is here, still reaches its pull request and
/// addresses a review, but a second labelled issue is not taken, since no
/// machine takes new work. The page says the daemon is finishing one ticket.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn lowered_to_zero_a_ticket_under_way_still_reaches_its_pull_request() {
    let mut world = World::new(&ONE_HERE_SETUP).await;
    let (running, go) = gated_implement_then_docs(&world);
    let first = world
        .hub
        .open_issue("me/app", issue("Feature one", &["amaru"]));
    let first = first.unwrap();
    world.start();
    world
        .until("the implement turn runs", |_| running.exists())
        .await;

    set_policy(&world, &json!({ "max_parallel": 0 })).await;
    let (_, policy) = api_json(&world, "GET", "/api/settings/policy").await;
    assert_eq!(policy["finishing"], 1, "{policy:#}");
    let second = world
        .hub
        .open_issue("me/app", issue("Feature two", &["amaru"]));
    let second = second.unwrap();
    std::fs::write(&go, "").unwrap();
    let ticket = world.wait_for(first, "AWAITING_REVIEW").await;
    assert!(ticket["host"].is_null(), "it stayed here: {ticket:#}");
    let pr = opened_from_the_fork(&world, first, &ticket).await;
    ask_for_docs(&world, pr).await;
    world.wait_for(first, "AWAITING_REVIEW").await;
    let tickets = world.tickets().await;
    let taken = tickets.iter().any(|t| t["number"] == second);
    assert!(!taken, "a new issue is not taken at 0: {tickets:#?}");
    check_invariants(&world);
}

/// Script an implement turn that says it runs, then waits for the gate
/// file, and an address-review turn; the marker and the gate.
fn gated_implement_then_docs(world: &World) -> (PathBuf, PathBuf) {
    let (running, go) = (world.root().join("running"), world.root().join("go"));
    let gated = format!(
        "touch {}; while [ ! -f {} ]; do sleep 0.2; done",
        running.display(),
        go.display()
    );
    let implement =
        json!({ "when": "implement", "files": { "feature.txt": "done\n" }, "run": [gated] });
    let docs = json!({ "when": "address_review", "files": { "docs.txt": "docs\n" } });
    world.scenario(&json!({ "turns": [implement, docs] }));
    (running, go)
}

/// Request changes on `pr`, and wait until the bot answers.
async fn ask_for_docs(world: &World, pr: u64) {
    let review = Comment {
        state: Some("CHANGES_REQUESTED".to_owned()),
        ..by("me", "Please add documentation")
    };
    world.hub.add_review("me/app", pr, review).unwrap();
    world.answered(pr).await;
}

/// Change the daemon file, and send the daemon a hangup to read it again;
/// wait until `/api/hosts` gives `host` the `slots` it now has.
async fn reload_host_slots(world: &World, host: &str, slots: u64) {
    let path = world.root().join("daemon.yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    let hosts = format!("hosts: {{enabled: true, hosts: {{{host}: {{slots: {slots}}}}}}}\n");
    assert!(text.contains(HOSTS_ON), "{text}");
    std::fs::write(&path, text.replace(HOSTS_ON, &hosts)).unwrap();
    let pid = world
        .daemon
        .as_ref()
        .unwrap()
        .child
        .id()
        .unwrap()
        .to_string();
    let hup = Command::new("kill").args(["-HUP", &pid]).status().await;
    assert!(hup.unwrap().success());
    for _ in 0..60 {
        let listed = hosts_api(world).await;
        let entry = listed
            .as_array()
            .and_then(|l| l.iter().find(|h| h["name"] == host));
        if entry.is_some_and(|h| h["slots"] == slots) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("{host} never got {slots} slots\n{}", world.log());
}

/// Scenario 2e: a ticket runs on host `mac1`, which is retired to
/// `slots: 0` while it implements. The ticket, tied to the host, still
/// reaches its pull request there and addresses a review; `/api/hosts` says
/// the host is finishing it, and a second labelled issue is not taken, since
/// no machine takes new work.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_host_lowered_to_zero_finishes_its_ticket() {
    let mut world = World::new(&HOST_SETUP).await;
    let (running, go) = gated_implement_then_docs(&world);
    let first = world
        .hub
        .open_issue("me/app", issue("Feature one", &["amaru"]));
    let first = first.unwrap();
    world.start();
    world.start_host("mac1").await;
    wait_host_online(&world, "mac1").await;
    world
        .until("the implement turn runs", |_| running.exists())
        .await;

    reload_host_slots(&world, "mac1", 0).await;
    let hosts = hosts_api(&world).await;
    assert_eq!(hosts[0]["finishing"], 1, "{hosts:#}");
    let second = world
        .hub
        .open_issue("me/app", issue("Feature two", &["amaru"]));
    let second = second.unwrap();
    std::fs::write(&go, "").unwrap();
    let ticket = world.wait_for(first, "AWAITING_REVIEW").await;
    assert_eq!(ticket["host"], "mac1");
    let pr = opened_from_the_fork(&world, first, &ticket).await;
    ask_for_docs(&world, pr).await;
    world.wait_for(first, "AWAITING_REVIEW").await;
    let tickets = world.tickets().await;
    let taken = tickets.iter().any(|t| t["number"] == second);
    assert!(!taken, "a host at 0 takes no new issue: {tickets:#?}");
    check_invariants(&world);
}

/// Scenario 2d: a daemon paused in its stored policy claims and starts
/// nothing, across its start; resumed from the settings API, the labelled
/// issue goes on to its pull request.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn a_paused_daemon_starts_nothing_until_it_is_resumed() {
    let setup = Setup {
        policy: "poll_interval: 1s, bot_login: bot, guard_enabled: false, paused: true",
        ..DEFAULT
    };
    let mut world = World::new(&setup).await;
    let number = world
        .hub
        .open_issue("me/app", issue("Add a feature", &["amaru"]))
        .unwrap();
    world.start();
    let (_, info) = api_json(&world, "GET", "/api/info").await;
    assert_eq!(info["daemon"]["paused"], true, "{:#}", info["daemon"]);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(world.tickets().await.is_empty(), "nothing is claimed");
    assert!(world.turns().is_empty(), "no turn ran");

    set_policy(&world, &json!({ "paused": false })).await;
    let ticket = world.wait_for(number, "AWAITING_REVIEW").await;
    opened_from_the_fork(&world, number, &ticket).await;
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
    signal(&world.hosts[0].child, "STOP").await;
    tokio::time::sleep(Duration::from_secs(30)).await;
    signal(&world.hosts[0].child, "CONT").await;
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
    signal(&world.hosts[0].child, "TERM").await;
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
/// (`max_parallel: 0`, from `HOST_SETUP`), so it takes no new ticket. No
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
    world.hosts[0].child.kill().await.ok();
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

/// A project that reviews Amaru's own pull requests from the second account
/// `amaru-review`, in at most `rounds` rounds, with verdicts.
fn amaru_reviews_amaru(rounds: u32) -> Setup {
    let project = format!(
        "pr_review: {{enabled: true, labels: [needs-review], own: true, verdict: true, max_rounds: {rounds}, quiet_period: 0}}\n"
    );
    Setup {
        project: Box::leak(project.into_boxed_str()),
        daemon: "review_token_env: AMARU_REVIEW_TOKEN\n",
        ..DEFAULT
    }
}

/// The reviews `login` posted on `pr`.
fn reviews_by(world: &World, pr: u64, login: &str) -> Vec<Comment> {
    let pull = world.hub.item("me/app", pr).unwrap().pr.unwrap();
    let mut reviews = pull.reviews;
    reviews.retain(|r| r.user == login);
    reviews
}

/// Amaru opens a pull request for an issue, the second account requests
/// changes, the ticket addresses them, round 2 approves, a person merges, and
/// both tickets are DONE.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn amaru_reviews_its_own_pull_request_from_a_second_account() {
    let mut world = World::new(&amaru_reviews_amaru(2)).await;
    let mut first = reviewer("request_changes", "Add docs.");
    first["comments"] = json!([{ "path": "feature.txt", "line": 1, "body": "Say more here" }]);
    let second = reviewer("approve", "Good now.");
    world.scenario(&json!({ "turns": [first, docs_turn(), second] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = ticket["pr_number"].as_u64().unwrap();
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    let approved = |w: &World| reviews_by(w, pr, "amaru-review").len() == 2;
    world.until("round 2 approves", approved).await;
    let reviews = reviews_by(&world, pr, "amaru-review");
    assert_eq!(reviews[0].state.as_deref(), Some("CHANGES_REQUESTED"));
    assert_eq!(reviews[1].state.as_deref(), Some("APPROVED"));
    assert!(
        reviews_by(&world, pr, "bot").is_empty(),
        "the bot posts none"
    );
    let fork = world.hub.repo_path("bot/app");
    let branch = world.hub.item("me/app", pr).unwrap().pr.unwrap().head_ref;
    assert_eq!(
        git(&fork, &["show", &format!("{branch}:docs.txt")]).await,
        "docs"
    );
    world.wait_for(number, "AWAITING_REVIEW").await;
    world.hub.merge("me/app", pr).await.unwrap();
    world.wait_for(number, "DONE").await;
    let done = |t: &Value| t["data"]["goal"] == "review" && t["state"] == "DONE";
    world.ticket_where(pr, "the review ends", done).await;
    check_invariants(&world);
}

/// At the review's round limit, the loop stops: the ticket addresses the one
/// review, and no other review is posted or pushed for.
#[tokio::test]
#[ignore = "needs gh and simhub-agent; run with make itest"]
async fn amaru_reviewing_amaru_stops_at_the_round_limit() {
    let mut world = World::new(&amaru_reviews_amaru(1)).await;
    let first = reviewer("request_changes", "Add docs.");
    world.scenario(&json!({ "turns": [first, docs_turn()] }));
    let (number, ticket) = world.issue_to_pull_request().await;
    let pr = ticket["pr_number"].as_u64().unwrap();
    world.hub.add_label("me/app", pr, "needs-review").unwrap();
    let addressed = |w: &World| kinds(w).iter().any(|k| k == "address_review");
    world.until("the review is addressed", addressed).await;
    world.wait_for(number, "AWAITING_REVIEW").await;
    let branch = world.hub.item("me/app", pr).unwrap().pr.unwrap().head_ref;
    let pushed = head(&world, "bot/app", &branch).await;
    for _ in 0..2 {
        wait_for_two_polls(&world).await;
    }
    assert_eq!(reviews_by(&world, pr, "amaru-review").len(), 1);
    let now = head(&world, "bot/app", &branch).await;
    assert_eq!(now, pushed, "nothing more is pushed");
    assert_eq!(kinds(&world), ["implement", "review_pr", "address_review"]);
    check_invariants(&world);
}
