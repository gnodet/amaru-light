//! install-amaru-bot.sh against a release laid out on disk (file:// URLs),
//! the way `curl ... | sh` runs it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// The `amaru-bot` binary Cargo built for these tests. Cargo sets
/// `CARGO_BIN_EXE_amaru-bot` when it runs them, but Cargo 1.98 does not give a
/// binary name with a hyphen to the compiler, so `env!` cannot read it.
fn bin_exe() -> String {
    std::env::var("CARGO_BIN_EXE_amaru-bot").unwrap()
}

const TARGETS: [&str; 4] = [
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
];

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../install-amaru-bot.sh")
}

/// Writes the release `tag` under `<root>/download/<tag>/`: an archive per
/// target holding `bin/<binary>`, and checksums_sha256.txt. `corrupt` makes
/// every checksum wrong.
fn release(root: &Path, tag: &str, binary: &str, corrupt: bool) {
    let dir = root.join("download").join(tag);
    std::fs::create_dir_all(&dir).unwrap();
    let mut checksums = String::new();
    for target in TARGETS {
        let name = format!("amaru-1.2.3-{target}");
        let stage = root.join("stage").join(&name);
        std::fs::create_dir_all(stage.join("bin")).unwrap();
        std::fs::copy(bin_exe(), stage.join("bin").join(binary)).unwrap();
        let archive = format!("{name}.tar.gz");
        let status = Command::new("tar")
            .arg("-czf")
            .arg(dir.join(&archive))
            .arg("-C")
            .arg(root.join("stage"))
            .arg(&name)
            .status()
            .unwrap();
        assert!(status.success());
        let sum = if corrupt {
            "0".repeat(64)
        } else {
            sha256(&dir.join(&archive))
        };
        checksums.push_str(&format!("{sum}  {archive}\n"));
    }
    std::fs::write(dir.join("checksums_sha256.txt"), checksums).unwrap();
}

fn sha256(file: &Path) -> String {
    let out = Command::new("sh")
        .arg("-c")
        .arg("if command -v sha256sum >/dev/null; then sha256sum \"$1\"; else shasum -a 256 \"$1\"; fi")
        .arg("sh")
        .arg(file)
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()[..64].to_string()
}

/// Pipes the script into `sh -s -- <args>`, as `curl ... | sh` does.
fn install(root: &Path, args: &[&str]) -> Output {
    let mut child = Command::new("sh")
        .arg("-s")
        .arg("--")
        .args(args)
        .env(
            "AMARU_BOT_RELEASES_URL",
            format!("file://{}", root.display()),
        )
        .env("AMARU_BOT_CONFIG", root.join("no-config"))
        .env_remove("AMARU_BOT_VERSION")
        .env_remove("AMARU_BOT_PREFIX")
        .stdin(std::fs::File::open(script()).unwrap())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take();
    child.wait_with_output().unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn installs_and_updates_amaru_bot_from_a_release() {
    let root = tempfile::tempdir().unwrap();
    release(root.path(), "1.2.3", "amaru-bot", false);
    let prefix = root.path().join("prefix");
    let prefix_arg = prefix.to_str().unwrap();
    let out = install(root.path(), &["--version", "1.2.3", "--prefix", prefix_arg]);
    assert!(out.status.success(), "{}", text(&out));
    let installed = prefix.join("bin/amaru-bot");
    let version = Command::new(&installed).arg("--version").output().unwrap();
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("amaru-bot "));
    assert!(text(&out).contains("is not in your PATH"));
    assert!(text(&out).contains("amaru-bot init"));

    std::fs::write(&installed, "old").unwrap();
    let out = install(
        root.path(),
        &["--version=1.2.3", &format!("--prefix={prefix_arg}")],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert_ne!(std::fs::read(&installed).unwrap(), b"old");
}

#[test]
fn refuses_an_archive_that_does_not_match_its_checksum() {
    let root = tempfile::tempdir().unwrap();
    release(root.path(), "1.2.3", "amaru-bot", true);
    let prefix = root.path().join("prefix");
    let out = install(
        root.path(),
        &["--version", "1.2.3", "--prefix", prefix.to_str().unwrap()],
    );
    assert!(!out.status.success());
    assert!(
        text(&out).contains("does not match its checksum"),
        "{}",
        text(&out)
    );
    assert!(!prefix.join("bin/amaru-bot").exists());
}

#[test]
fn says_when_a_release_has_no_amaru_bot() {
    let root = tempfile::tempdir().unwrap();
    release(root.path(), "0.1.0", "amaru", false);
    let prefix = root.path().join("prefix");
    let out = install(
        root.path(),
        &["--version", "0.1.0", "--prefix", prefix.to_str().unwrap()],
    );
    assert!(!out.status.success());
    assert!(
        text(&out).contains("--version early-access"),
        "{}",
        text(&out)
    );
}

#[test]
fn refuses_unknown_options_and_missing_releases() {
    let root = tempfile::tempdir().unwrap();
    assert!(!install(root.path(), &["--nope"]).status.success());
    let out = install(
        root.path(),
        &["--version", "9.9.9", "--prefix", "/nonexistent"],
    );
    assert!(!out.status.success());
    assert!(text(&out).contains("could not download"), "{}", text(&out));
}
