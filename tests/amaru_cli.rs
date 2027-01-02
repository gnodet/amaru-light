#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods
)]
//! The `amaru` binary against a temporary copy of the example settings, which
//! `amaru config apply` stores first.

use std::{path::Path, process::Command};

/// The example files, and nothing stored yet.
fn examples() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    for file in ["amaru.yaml", "daemon.yaml", "project.yaml"] {
        std::fs::copy(examples.join(file), dir.path().join(file)).unwrap();
    }
    dir
}

const APPLY: [&str; 4] = ["config", "apply", "daemon.yaml", "project.yaml"];

fn setup() -> tempfile::TempDir {
    let dir = examples();
    let (ok, text) = amaru(dir.path(), &APPLY);
    assert!(ok, "{text}");
    dir
}

fn amaru(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_amaru"))
        .args(args)
        .current_dir(dir)
        // The test must read only its own copy of the settings, whatever the host sets.
        .env_remove("AMARU_CONFIG")
        .env_remove("AMARU_STATE_DIR")
        .env_remove("AMARU_LISTEN")
        .env_remove("AMARU_WEB_TOKEN")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

#[test]
fn lists_commands() {
    let dir = setup();
    let (ok, text) = amaru(dir.path(), &["--help"]);
    assert!(ok);
    for command in [
        "serve", "claim", "drain", "status", "unblock", "guide", "cancel", "clean", "doctor",
    ] {
        assert!(text.contains(command), "{command}");
    }
}

#[test]
fn moves_the_settings_to_another_host_with_export_and_apply() {
    let dir = examples();
    let export = || amaru(dir.path(), &["config", "export"]).1;
    let (ok, text) = amaru(dir.path(), &[&APPLY[..], &["--dry-run"]].concat());
    assert!(ok, "{text}");
    assert!(text.contains("+ project my-user/my-project"), "{text}");
    assert!(text.contains("nothing was changed"), "{text}");
    assert!(!export().contains("my-project"));

    let (ok, text) = amaru(dir.path(), &APPLY);
    assert!(ok, "{text}");
    let exported = export();
    assert!(exported.contains("agent: profile:claude"), "{exported}");
    let (_, again) = amaru(dir.path(), &APPLY);
    assert!(again.contains("nothing to change"), "{again}");

    let other = tempfile::tempdir().unwrap();
    std::fs::copy(
        dir.path().join("amaru.yaml"),
        other.path().join("amaru.yaml"),
    )
    .unwrap();
    std::fs::write(other.path().join("export.yaml"), &exported).unwrap();
    let (ok, text) = amaru(other.path(), &["config", "apply", "export.yaml"]);
    assert!(ok, "{text}");
    assert_eq!(amaru(other.path(), &["config", "export"]).1, exported);

    std::fs::write(other.path().join("bad.yaml"), "runtime: {}\n").unwrap();
    let (ok, text) = amaru(other.path(), &["config", "apply", "bad.yaml"]);
    assert!(!ok && text.contains("runtime"), "{text}");
}

#[test]
fn runs_the_guard_under_its_name() {
    let dir = setup();
    let guard = dir.path().join("amaru-guard");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_amaru"), &guard).unwrap();
    let out = Command::new(&guard).arg("--version").output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.starts_with("amaru-guard "), "{text}");
}

#[test]
fn reports_status_and_rejects_bad_input() {
    let dir = setup();
    let (ok, text) = amaru(dir.path(), &["status"]);
    assert!(ok, "{text}");
    assert!(dir.path().join("data/amaru.db").exists());
    let (ok, text) = amaru(dir.path(), &["claim", "not-a-ref"]);
    assert!(!ok && text.contains("owner/name#number"), "{text}");
    let (ok, text) = amaru(dir.path(), &["claim", "other/repo#1"]);
    assert!(!ok && text.contains("not a configured project"), "{text}");
    let (ok, text) = amaru(dir.path(), &["cancel", "99"]);
    assert!(!ok && text.contains("no such ticket"), "{text}");
    let (ok, text) = amaru(dir.path(), &["guide", "99", "use", "ring"]);
    assert!(!ok && text.contains("no such ticket"), "{text}");
    let (ok, text) = amaru(dir.path(), &["guide", "99", "--file", "missing.md"]);
    assert!(!ok && text.contains("cannot read missing.md"), "{text}");
}

#[test]
fn rejects_invalid_settings() {
    let dir = setup();
    std::fs::write(
        dir.path().join("amaru.yaml"),
        "agents: {}\nprojects: []\nunknown: 1\n",
    )
    .unwrap();
    let (ok, text) = amaru(dir.path(), &["status"]);
    assert!(!ok && text.contains("unknown field"), "{text}");
}

#[test]
fn cleans_worktrees_no_ticket_uses() {
    let dir = setup();
    let old = dir.path().join("data/repos/me/app/worktrees/amaru-1-old");
    std::fs::create_dir_all(old.join("target")).unwrap();
    std::fs::write(old.join("target/big"), vec![0u8; 2048]).unwrap();
    let (ok, text) = amaru(dir.path(), &["clean", "--dry-run"]);
    assert!(
        ok && text.contains("would delete 1 worktree(s), 2.0 KB"),
        "{text}"
    );
    assert!(old.exists());
    let (ok, text) = amaru(dir.path(), &["clean"]);
    assert!(ok && text.contains("deleted 1 worktree(s)"), "{text}");
    assert!(!old.exists());
}

/// A project that frees build output with `rm -rf target`, and a ticket of
/// it waiting for review in a worktree with some: returns the worktree.
fn reviewed_with_build_output(dir: &tempfile::TempDir) -> std::path::PathBuf {
    let project = dir.path().join("project.yaml");
    let text = std::fs::read_to_string(&project).unwrap();
    let text = text.replacen(
        "  keep_blocked: 7d",
        "  clean: {run: \"rm -rf target\"}\n  keep_blocked: 7d",
        1,
    );
    std::fs::write(&project, text).unwrap();
    let (ok, text) = amaru(dir.path(), &APPLY);
    assert!(ok, "{text}");
    // As the daemon records it: under the state directory, which is absolute
    // and, made from the current directory, has its links resolved (on macOS
    // the temporary directory is under `/var`, a link to `/private/var`).
    let worktree = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("data/repos/my-user/my-project/worktrees/amaru-1-review");
    std::fs::create_dir_all(worktree.join("target")).unwrap();
    std::fs::write(worktree.join("target/big"), vec![0u8; 4096]).unwrap();
    std::fs::write(worktree.join("notes.txt"), "uncommitted").unwrap();
    // A ticket waiting for review in that worktree.
    let store = amaru_light::db::Store::open(&dir.path().join("data/amaru.db")).unwrap();
    let origin = amaru_light::ticket::Origin::Manual;
    let mut ticket = store
        .claim("my-user/my-project", 1, "review", origin)
        .unwrap()
        .unwrap();
    ticket.state = amaru_light::ticket::State::AwaitingReview;
    ticket.worktree = Some(worktree.clone());
    store.save(&mut ticket).unwrap();
    worktree
}

#[test]
fn frees_the_build_output_of_reviewed_worktrees() {
    let dir = setup();
    let worktree = reviewed_with_build_output(&dir);
    let (ok, text) = amaru(dir.path(), &["clean", "--build", "--dry-run"]);
    assert!(
        ok && text.contains("would free ≤") && text.contains("in 1 worktree(s)"),
        "{text}"
    );
    assert!(worktree.join("target/big").exists());
    let (ok, text) = amaru(dir.path(), &["clean", "--build"]);
    assert!(
        ok && text.contains("freed") && text.contains("in 1 worktree(s)"),
        "{text}"
    );
    assert!(!worktree.join("target").exists());
    assert!(worktree.join("notes.txt").exists());
    // Freed already: nothing to do until the ticket changes.
    let (ok, text) = amaru(dir.path(), &["clean", "--build"]);
    assert!(ok && text.contains("in 0 worktree(s)"), "{text}");
}

/// `amaru clean --build` has no connection to the hosts: with hosts on, it
/// says that it covers only this machine.
#[test]
fn freeing_build_output_says_it_covers_only_this_machine() {
    let dir = setup();
    reviewed_with_build_output(&dir);
    let notice = "only this machine: the daemon frees the build output on remote hosts";
    let (ok, text) = amaru(dir.path(), &["clean", "--build", "--dry-run"]);
    assert!(ok && !text.contains(notice), "{text}");
    let file = dir.path().join("amaru.yaml");
    let mut daemon = std::fs::read_to_string(&file).unwrap();
    daemon.push_str("hosts: {enabled: true}\n");
    std::fs::write(&file, daemon).unwrap();
    let (ok, text) = amaru(dir.path(), &["clean", "--build", "--dry-run"]);
    assert!(ok && text.contains(notice), "{text}");
}

#[test]
fn claim_takes_one_adoption_mode() {
    let dir = setup();
    let (ok, text) = amaru(dir.path(), &["claim", "--help"]);
    assert!(
        ok && text.contains("--babysit") && text.contains("--takeover"),
        "{text}"
    );
    let (ok, text) = amaru(
        dir.path(),
        &["claim", "me/app#1", "--babysit", "--takeover"],
    );
    assert!(!ok && text.contains("cannot be used with"), "{text}");
    // Either mode alone parses: the claim then fails on the reference.
    for mode in ["--babysit", "--takeover"] {
        let (ok, text) = amaru(dir.path(), &["claim", "other/repo#1", mode]);
        assert!(
            !ok && text.contains("not a configured project"),
            "{mode}: {text}"
        );
    }
}

/// The process that runs a plugin loads one on every platform: on macOS it runs
/// without the memory limit of the process, which macOS refuses.
#[test]
fn the_process_of_a_plugin_loads_one() {
    use amaru_plugin::{
        protocol::{Order, Said},
        stand_in::{Act, file},
    };
    use std::io::{BufRead, Write};
    let mut child = Command::new(env!("CARGO_BIN_EXE_amaru"))
        .arg("plugin-host")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let plugin = file("{}", Act::Complete("{}")).unwrap();
    let order = Order {
        size: plugin.len(),
        input: None,
    };
    let mut to = child.stdin.take().unwrap();
    let mut line = serde_json::to_vec(&order).unwrap();
    line.push(b'\n');
    // A process that stopped already does not read it.
    let _ = to.write_all(&line).and_then(|()| to.write_all(&plugin));
    let mut heard = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut heard)
        .unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let said: Said = serde_json::from_str(&heard).unwrap_or_else(|e| panic!("{e}: {heard:?}"));
    assert_eq!(said, Said::Ready);
}

/// What stops the process before it reads the plugin reaches the daemon on
/// stdout, not only on the standard error that nobody reads. Linux does not
/// open a socket through `/dev/stdin`, so a socket as stdin makes it fail there.
#[cfg(target_os = "linux")]
#[test]
fn the_process_of_a_plugin_says_why_it_cannot_start() {
    use amaru_plugin::protocol::Said;
    use std::{io::BufRead, os::fd::OwnedFd, os::unix::net::UnixStream};
    let (end, _kept) = UnixStream::pair().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_amaru"))
        .arg("plugin-host")
        .stdin(std::process::Stdio::from(OwnedFd::from(end)))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut heard = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut heard)
        .unwrap();
    let status = child.wait().unwrap();
    let said: Said = serde_json::from_str(&heard).unwrap_or_else(|e| panic!("{e}: {heard:?}"));
    assert!(
        matches!(&said, Said::Broke(why) if why.starts_with("cannot read the plugin")),
        "{said:?}"
    );
    assert!(!status.success());
}

/// The process that runs a plugin may not take more than 1 GB, also while it
/// compiles the file.
#[cfg(target_os = "linux")]
#[test]
fn the_process_of_a_plugin_limits_its_memory() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_amaru"))
        .arg("plugin-host")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let limits = format!("/proc/{}/limits", child.id());
    let limited = || {
        let limits = std::fs::read_to_string(&limits).unwrap();
        let data = limits.lines().find(|l| l.starts_with("Max data size"));
        data.is_some_and(|l| l.split_whitespace().nth(3) == Some("1073741824"))
    };
    // It waits for its order meanwhile.
    let found = (0..200).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        limited()
    });
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(found);
}
