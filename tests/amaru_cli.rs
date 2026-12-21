#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods
)]
//! The `amaru` binary against a temporary copy of the example settings.

use std::{path::Path, process::Command};

fn setup() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let daemon = std::fs::read_to_string(examples.join("daemon.yaml")).unwrap();
    std::fs::write(
        dir.path().join("amaru.yaml"),
        daemon.replace("../data", "data"),
    )
    .unwrap();
    std::fs::copy(
        examples.join("project.yaml"),
        dir.path().join("project.yaml"),
    )
    .unwrap();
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
    // As the daemon records it: under the state directory, relative here.
    let recorded = "data/repos/my-user/my-project/worktrees/amaru-1-review";
    let worktree = dir.path().join(recorded);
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
    ticket.worktree = Some(recorded.into());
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
