//! amaru-bot against a fake container runtime (tests/fake/podman), so the
//! tests need neither Podman nor Docker.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods
)]

use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The `amaru-bot` binary Cargo built for these tests. Cargo sets
/// `CARGO_BIN_EXE_amaru-bot` when it runs them, but Cargo 1.98 does not give a
/// binary name with a hyphen to the compiler, so `env!` cannot read it.
fn bin_exe() -> String {
    std::env::var("CARGO_BIN_EXE_amaru-bot").unwrap()
}

const TOKEN: &str = "bot-token-0123456789";

struct Fake {
    dir: tempfile::TempDir,
}

impl Fake {
    /// A fake runtime installed as each of `runtimes`.
    fn new(runtimes: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(dir.path().join("containers")).unwrap();
        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake/podman");
        for runtime in runtimes {
            std::fs::copy(&fake, bin.join(runtime)).unwrap();
        }
        // Only the tools the fake needs, so that a real runtime is never found.
        for tool in ["sh", "awk", "rm", "basename"] {
            let found = ["/usr/bin", "/bin"]
                .iter()
                .map(|dir| Path::new(dir).join(tool))
                .find(|path| path.is_file())
                .unwrap();
            std::os::unix::fs::symlink(found, bin.join(tool)).unwrap();
        }
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn config(&self, text: &str) {
        let path = self.path("config");
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let path = self.path("bin");
        let mut command = Command::new(bin_exe());
        command
            .args(args)
            .env_clear()
            .env("PATH", path)
            .env("HOME", self.dir.path())
            .env("AMARU_BOT_CONFIG", self.path("config"))
            .env("AMARU_BOT_STATE", self.path("state"))
            .env("AMARU_BOT_TOKEN_WAIT", "0")
            .env("FAKE_DIR", self.dir.path())
            // Tokens in the shell must never reach a bot.
            .env("GH_TOKEN", "personal-token-must-not-be-used")
            .env("AMARU_WEB_TOKEN", "personal-web-token-must-not-be-used");
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// stdout of a command that must succeed.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// stderr of a command that must fail.
    fn fails(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(!out.status.success(), "{args:?} succeeded");
        String::from_utf8(out.stderr).unwrap()
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_default()
    }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

/// Offsets from the first port of every port the tests use: a bot below
/// it, the first three bots, Wanaku at a test's offset (7) and at the
/// default one (100) above each of the three.
const USED: [i32; 8] = [-1, 0, 1, 2, 7, 100, 101, 102];

/// Whether nothing on this host listens on `port`, on any address: a test
/// may bind the wildcard address, which a port held on one address blocks.
fn free(port: u16) -> bool {
    ["0.0.0.0", "127.0.0.1"]
        .iter()
        .all(|addr| TcpListener::bind((*addr, port)).is_ok())
}

/// A first port where every port the tests use (`USED`) is free; the one
/// after the first is then held, so the second bot must skip it.
fn ports() -> (u16, TcpListener) {
    // Start somewhere the system picks, so that tests running at the same
    // time do not try the same ports.
    for _ in 0..100 {
        let any = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let first = any.local_addr().unwrap().port().clamp(2, u16::MAX - 102);
        drop(any);
        let all_free = USED
            .iter()
            .all(|offset| free(u16::try_from(i32::from(first) + offset).unwrap()));
        if all_free && let Ok(held) = TcpListener::bind(("127.0.0.1", first + 1)) {
            return (first, held);
        }
    }
    panic!("no free ports");
}

/// A fake with a config whose first port is free, the next one busy (held
/// by the returned listener) and the one after free.
fn configured() -> (Fake, u16, TcpListener) {
    let fake = Fake::new(&["podman"]);
    let (first, held) = ports();
    fake.config(&format!(
        "# test\ngh_token = {TOKEN}\nfirst_port = {first}\n\
         image = quay.io/me/amaru-light-{{bot}}:latest\n\
         wanaku.image = localhost/amaru-light-{{bot}}:dev\n"
    ));
    (fake, first, held)
}

/// The first line `run` (or `restart`) prints.
fn started(fake: &Fake, args: &[&str]) -> String {
    first_line(&fake.ok(args)).to_string()
}

#[test]
fn run_without_a_token_fails() {
    let fake = Fake::new(&["podman"]);
    fake.config("image = x/{bot}\n");
    assert!(
        fake.fails(&["run", "saci"])
            .contains("no GitHub token for saci")
    );
}

#[test]
fn run_passes_the_bot_what_it_needs() {
    let (fake, first, _held) = configured();
    let out = fake.ok(&["run", "midnight-saci"]);
    let image = "quay.io/me/amaru-light-midnight-saci:latest";
    let url = format!("http://127.0.0.1:{first}");
    assert_eq!(
        first_line(&out),
        format!("Started midnight-saci on {url} ({image})")
    );
    assert!(out.contains("\nWeb token: made-web-token\n"), "{out}");
    let env = fake.read("env.amaru-light-midnight-saci");
    assert!(env.contains(&format!("GH_TOKEN={TOKEN}\n")), "{env}");
    // Wanaku's Admin UI is next to the web page, 100 ports above it.
    let wanaku = first + 100;
    let ui = format!("http://127.0.0.1:{wanaku}/admin/");
    assert!(out.contains(&format!("\nWanaku Admin UI: {ui}\n")), "{out}");
    let expected = format!(
        "run --rm -d --init --stop-timeout 30 --name amaru-light-midnight-saci \
         --label amaru-bot.bot=midnight-saci --label amaru-bot.port={first} \
         -p 127.0.0.1:{first}:8765 -p 127.0.0.1:{wanaku}:8080 -e AMARU_WANAKU_UI_PORT={wanaku} \
         -e GH_TOKEN -e AMARU_WEB_TOKEN -v amaru-light-midnight-saci:/home/amaru:U {image}"
    );
    let argv = fake.read("argv");
    assert!(argv.contains(&expected), "{argv}");
    let again = fake.ok(&["run", "midnight-saci"]);
    assert_eq!(
        again.trim(),
        format!("midnight-saci is already running on {url}")
    );
    fake.fails(&["run", "../x"]);
    assert_no_token_in_argv(&fake);
}

#[test]
fn bots_get_free_ports_and_keep_them() {
    let (fake, first, _held) = configured();
    fake.ok(&["run", "midnight-saci"]);
    // The next bot skips the taken port and the busy one.
    let third = first + 2;
    let wanaku =
        format!("Started wanaku on http://127.0.0.1:{third} (localhost/amaru-light-wanaku:dev)");
    assert_eq!(started(&fake, &["run", "wanaku"]), wanaku);
    let taken = first.to_string();
    let err = fake.fails(&["run", "camel", "--port", &taken]);
    assert!(err.contains("belongs to midnight-saci"), "{err}");
    let busy = (first + 1).to_string();
    assert!(
        fake.fails(&["run", "camel", "--port", &busy])
            .contains("in use")
    );

    assert_eq!(
        fake.ok(&["stop", "midnight-saci"]).trim(),
        "Stopped midnight-saci"
    );
    let again = started(&fake, &["run", "midnight-saci"]);
    assert!(again.starts_with(&format!(
        "Started midnight-saci on http://127.0.0.1:{first} "
    )));
    assert_eq!(started(&fake, &["restart", "wanaku"]), wanaku);
}

#[test]
fn forget_releases_a_stopped_bots_port() {
    let (fake, first, _held) = configured();
    fake.ok(&["run", "midnight-saci"]);
    fake.ok(&["run", "wanaku"]);
    fake.fails(&["forget", "wanaku"]);
    fake.ok(&["stop", "--all"]);
    assert_eq!(
        std::fs::read_dir(fake.path("containers")).unwrap().count(),
        0
    );
    fake.ok(&["forget", "wanaku"]);
    let ports = fake.read("state/ports");
    assert!(!ports.contains("wanaku ") && ports.contains(&format!("midnight-saci {first}\n")));
}

#[test]
fn wanakus_port_is_the_web_port_plus_the_offset() {
    let (fake, first, _held) = configured();
    let mut config = fake.read("config");
    config.push_str("bind = 0.0.0.0\nmidnight-saci.wanaku_port_offset = 7\n");
    fake.config(&config);
    let out = fake.ok(&["run", "midnight-saci"]);
    let wanaku = first + 7;
    assert!(
        out.contains(&format!(
            "\nWanaku Admin UI: http://0.0.0.0:{wanaku}/admin/\n"
        )),
        "{out}"
    );
    let argv = fake.read("argv");
    let published = format!("-p 0.0.0.0:{wanaku}:8080 -e AMARU_WANAKU_UI_PORT={wanaku} ");
    assert!(argv.contains(&published), "{argv}");
    // An offset onto another bot's port, onto one in use (the held one) or
    // onto nothing is refused, and the bot gets no port.
    for (offset, error) in [
        ("1", "is midnight-saci's"),
        ("2", "in use on this host"),
        ("0", "not a positive number"),
    ] {
        config.push_str(&format!("camel.wanaku_port_offset = {offset}\n"));
        fake.config(&config);
        let err = fake.fails(&["run", "camel", "--port", &(first - 1).to_string()]);
        assert!(err.contains(error), "{err}");
    }
    assert!(!fake.read("state/ports").contains("camel "));
}

#[test]
fn run_takes_a_port_and_an_image() {
    let (fake, _first, _held) = configured();
    let port = ports().0.to_string();
    let args = [
        "run",
        "rhaf-portal-core",
        "--port",
        &port,
        "--image",
        "localhost/x:1",
    ];
    let line = format!("Started rhaf-portal-core on http://127.0.0.1:{port} (localhost/x:1)");
    assert_eq!(started(&fake, &args), line);
    // An image that does not say its home gets /home/amaru.
    let argv = fake.read("argv");
    assert!(argv.contains("-v amaru-light-rhaf-portal-core:/home/amaru:U localhost/x:1"));
}

#[test]
fn an_old_image_keeps_its_home() {
    let (fake, _first, _held) = configured();
    std::fs::write(fake.path("homes"), "localhost/old:1 /home/mini-amaru\n").unwrap();
    fake.ok(&["run", "camel", "--image", "localhost/old:1"]);
    let argv = fake.read("argv");
    assert!(argv.contains("-v amaru-light-camel:/home/mini-amaru:U localhost/old:1"));
}

#[test]
fn status_and_list_show_the_bots() {
    let (fake, first, _held) = configured();
    fake.ok(&["run", "midnight-saci"]);
    fake.ok(&["run", "wanaku"]);
    fake.ok(&["stop", "midnight-saci"]);
    let status = fake.ok(&["status"]);
    let line = status.lines().find(|l| l.starts_with("wanaku ")).unwrap();
    let url = format!("http://127.0.0.1:{}", first + 2);
    assert!(line.contains(&url) && line.ends_with("localhost/amaru-light-wanaku:dev"));
    assert!(!status.contains("midnight-saci"));
    let list = fake.ok(&["list"]);
    let line = list
        .lines()
        .find(|l| l.starts_with("midnight-saci "))
        .unwrap();
    assert!(
        line.contains(&first.to_string()) && line.ends_with("stopped"),
        "{list}"
    );
    assert!(fake.ok(&["config"]).contains("\ngh_token:   set\n"));
}

/// A fake whose bot `saci` gets its GitHub token from a command.
fn token_command() -> Fake {
    let fake = Fake::new(&["podman"]);
    let port = ports().0;
    fake.config(&format!(
        "gh_token_command = printf '%s\\n' cmd-token\nimage = localhost/{{bot}}:dev\nfirst_port = {port}\n"
    ));
    fake
}

#[test]
fn the_bot_makes_its_web_token_without_one() {
    let fake = token_command();
    fake.ok(&["run", "saci"]);
    let env = fake.read("env.amaru-light-saci");
    assert!(env.contains("GH_TOKEN=cmd-token\n"), "{env}");
    assert!(env.contains("AMARU_WEB_TOKEN=unset\n"), "{env}");
    assert!(
        fake.ok(&["status", "saci"])
            .contains("\ntoken:     made-web-token\n")
    );
    assert_eq!(fake.ok(&["token", "saci"]).trim(), "made-web-token");
    assert!(
        fake.ok(&["config"])
            .contains("\nweb_token:  made by each bot")
    );
    fake.ok(&["stop", "saci"]);
    fake.fails(&["token", "saci"]);

    std::fs::write(fake.path("no-token"), "").unwrap();
    assert!(
        fake.ok(&["run", "saci"])
            .contains("\nWeb token: not there yet")
    );
    assert_no_token_in_argv(&fake);
}

#[test]
fn a_configured_web_token_is_passed_and_printed() {
    let fake = token_command();
    let mut config = fake.read("config");
    config.push_str("web_token = configured-web-token\n");
    fake.config(&config);
    let out = fake.ok(&["run", "saci"]);
    assert!(out.contains("\nWeb token: configured-web-token\n"));
    let env = fake.read("env.amaru-light-saci");
    assert!(env.contains("AMARU_WEB_TOKEN=configured-web-token\n"));
    assert_eq!(fake.ok(&["token", "saci"]).trim(), "configured-web-token");
    assert_no_token_in_argv(&fake);
}

#[test]
fn environment_overrides_win_over_the_config() {
    let fake = token_command();
    let out = fake
        .command(&["run", "saci"])
        .env("AMARU_BOT_GH_TOKEN", "override-token")
        .env("AMARU_BOT_WEB_TOKEN", "override-web-token")
        .output()
        .unwrap();
    assert!(out.status.success());
    let env = fake.read("env.amaru-light-saci");
    assert!(env.contains("GH_TOKEN=override-token\n"), "{env}");
    assert!(
        env.contains("AMARU_WEB_TOKEN=override-web-token\n"),
        "{env}"
    );
    assert_no_token_in_argv(&fake);
}

#[test]
fn a_config_others_can_read_is_warned_about() {
    let fake = token_command();
    let mode = std::fs::Permissions::from_mode(0o644);
    std::fs::set_permissions(fake.path("config"), mode).unwrap();
    let stderr = String::from_utf8(fake.run(&["config"]).stderr).unwrap();
    assert!(stderr.contains("can be read by others"), "{stderr}");
}

fn assert_no_token_in_argv(fake: &Fake) {
    let argv = fake.read("argv");
    for secret in [
        TOKEN,
        "cmd-token",
        "override-token",
        "personal-token",
        "personal-web-token",
        "configured-web-token",
        "override-web-token",
    ] {
        assert!(!argv.contains(secret), "{secret} in {argv}");
    }
}

#[test]
fn docker_is_used_when_podman_is_missing() {
    let fake = Fake::new(&["docker"]);
    let port = ports().0;
    fake.config(&format!(
        "gh_token = {TOKEN}\nimage = localhost/{{bot}}:dev\nfirst_port = {port}\n"
    ));
    fake.ok(&["run", "saci"]);
    // Docker has no :U; a new volume takes the image's ownership instead.
    assert!(
        fake.read("argv")
            .contains("-v amaru-light-saci:/home/amaru localhost/saci:dev")
    );
    assert!(
        fake.ok(&["config"])
            .contains("\nruntime:    docker (found)\n")
    );
}

#[test]
fn the_configured_runtime_must_be_installed() {
    let fake = Fake::new(&["podman"]);
    fake.config(&format!(
        "gh_token = {TOKEN}\nimage = x/{{bot}}\nruntime = docker\n"
    ));
    let err = fake.fails(&["run", "saci"]);
    assert!(err.contains("'docker' is not installed"), "{err}");
}

#[test]
fn run_needs_an_image() {
    let fake = Fake::new(&["podman"]);
    fake.config(&format!("gh_token = {TOKEN}\n"));
    assert!(fake.fails(&["run", "saci"]).contains("no image for saci"));
}

#[test]
fn init_writes_a_private_config() {
    let fake = Fake::new(&["podman"]);
    fake.ok(&["init"]);
    let config = fake.read("config");
    assert!(
        config.contains("image = localhost/amaru-light-{bot}:dev\n"),
        "{config}"
    );
    let mode = std::fs::metadata(fake.path("config"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    fake.fails(&["init"]);
}

/// Runs `amaru-bot new` and checks the daemon accepts what it wrote.
fn check_new_bot(fake: &Fake, kind: &str) {
    let name = format!("demo-{kind}");
    let dir = fake.dir.path().to_str().unwrap();
    let kind_flag = format!("--type={kind}");
    let repo = ["--repo", "acme/widget", "--bot-login", "acme-bot"];
    fake.ok(&[&["new", &name, "--dir", dir, &kind_flag][..], &repo[..]].concat());
    let folder = fake.path(&name);
    for file in [
        "Containerfile",
        "amaru.yaml",
        "project.yaml",
        "agent-instructions.md",
        "README.md",
    ] {
        let text = std::fs::read_to_string(folder.join(file)).unwrap();
        assert!(!text.contains("{{"), "{file}: {text}");
    }
    let settings = amaru_light::settings::Settings::load(&folder.join("amaru.yaml")).unwrap();
    let project = &settings.projects[0];
    assert_eq!(project.repo, "acme/widget");
    assert_eq!(project.fork.as_deref(), Some("acme-bot/widget"));
    assert_eq!(project.review.reviewers, ["acme"]);
    assert_eq!(project.checks.is_empty(), kind == "bare");
    let containerfile = std::fs::read_to_string(folder.join("Containerfile")).unwrap();
    assert!(containerfile.contains("ARG BASE_IMAGE=ghcr.io/amaru-oss/amaru-light:"));
    assert!(!containerfile.contains(":nightly") && containerfile.contains("\nEXPOSE 8765\n"));
}

#[test]
fn new_writes_bots_the_daemon_accepts() {
    let fake = Fake::new(&["podman"]);
    for kind in ["bare", "java", "rust", "go"] {
        check_new_bot(&fake, kind);
    }
}

#[test]
fn new_refuses_a_bad_name_and_an_existing_folder() {
    let fake = Fake::new(&["podman"]);
    let dir = fake.dir.path().to_str().unwrap();
    fake.ok(&["new", "demo", "--dir", dir]);
    assert!(
        fake.fails(&["new", "demo", "--dir", dir])
            .contains("already exists")
    );
    fake.fails(&["new", "Bad_Name", "--dir", dir]);
    fake.fails(&["new", "demo2", "--dir", dir, "--repo", "no-slash"]);
}

/// A fake whose config file sets variables for every bot and for `saci`.
fn with_env() -> Fake {
    let fake = Fake::new(&["podman"]);
    let port = ports().0;
    fake.config(&format!(
        "gh_token = {TOKEN}\nimage = localhost/{{bot}}:dev\nfirst_port = {port}\n\
         env.LLM_API_KEY.value = sk-everyone\n\
         saci.env.LLM_API_KEY.command = printf '%s\\n' sk-saci-key\n\
         saci.env.LAB_URL.source = lab-url.txt\n"
    ));
    std::fs::write(fake.path("lab-url.txt"), "http://llm.lab:8000/v1\n").unwrap();
    fake
}

#[test]
fn run_sets_the_config_files_variables_in_the_container() {
    let fake = with_env();
    fake.ok(&["run", "saci"]);
    let env = fake.read("env.amaru-light-saci");
    // The bot's own command wins over the global value; a file is read.
    assert!(env.contains("LLM_API_KEY=sk-saci-key\n"), "{env}");
    assert!(env.contains("LAB_URL=http://llm.lab:8000/v1\n"), "{env}");
    assert!(env.contains(&format!("GH_TOKEN={TOKEN}\n")), "{env}");
    fake.ok(&["run", "camel"]);
    let env = fake.read("env.amaru-light-camel");
    assert!(env.contains("LLM_API_KEY=sk-everyone\n"), "{env}");
    assert!(!env.contains("LAB_URL"), "{env}");
    let argv = fake.read("argv");
    assert!(argv.contains(" -e LAB_URL -e LLM_API_KEY -v "), "{argv}");
    for secret in ["sk-saci-key", "sk-everyone", "llm.lab"] {
        assert!(!argv.contains(secret), "{secret} in {argv}");
    }
    let status = fake.ok(&["status", "saci"]);
    assert!(
        status.contains("\nenv:       LAB_URL LLM_API_KEY\n"),
        "{status}"
    );
    let config = fake.ok(&["config"]);
    assert!(config.contains("\nenv:        LLM_API_KEY\n"), "{config}");
    assert!(!config.contains("sk-"), "{config}");
}

#[test]
fn run_refuses_a_bad_variable() {
    let fake = Fake::new(&["podman"]);
    fake.config(&format!(
        "gh_token = {TOKEN}\nimage = x/{{bot}}\nenv.GH_TOKEN.value = other\n"
    ));
    let error = fake.fails(&["run", "saci"]);
    assert!(
        error.contains("env.GH_TOKEN: set gh_token instead"),
        "{error}"
    );
    fake.config(&format!(
        "gh_token = {TOKEN}\nimage = x/{{bot}}\nenv.LLM-KEY.value = x\n"
    ));
    assert!(fake.fails(&["run", "saci"]).contains("not a variable name"));
    fake.config(&format!(
        "gh_token = {TOKEN}\nimage = x/{{bot}}\nenv.KEY.value = x\nenv.KEY.vlaue = y\n"
    ));
    let error = fake.fails(&["run", "saci"]);
    assert!(
        error.contains("env.KEY.vlaue: 'vlaue' is not a source"),
        "{error}"
    );
    fake.config(&format!(
        "gh_token = {TOKEN}\nimage = x/{{bot}}\nenv.KEY.command = true\n"
    ));
    assert!(fake.fails(&["run", "saci"]).contains("env.KEY is empty"));
    assert!(!fake.read("argv").contains("run --rm"));
}
