//! The guard end to end with a stand-in model in ONNX Runtime (see
//! `amaru_guard::stand_in`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::disallowed_methods)]

use amaru_guard::{
    check,
    classify::Classifier,
    config::Config,
    download::{Files, files},
    stand_in,
};
use std::{io::Write, path::Path, process::Stdio};

/// The `amaru-guard` binary Cargo built for these tests. Cargo sets
/// `CARGO_BIN_EXE_amaru-guard` when it runs them, but Cargo 1.98 does not give a
/// binary name with a hyphen to the compiler, so `env!` cannot read it.
fn bin_exe() -> String {
    std::env::var("CARGO_BIN_EXE_amaru-guard").unwrap()
}

/// A settings file whose model is the stand-in, already in the cache.
fn setup(dir: &Path, window: usize) -> (Config, Files) {
    let path = stand_in::install(dir, window).unwrap();
    let config = Config::load(Some(&path)).unwrap();
    let local = files(&config.model_dir().unwrap(), &config.source().unwrap());
    (config, local)
}

fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

#[test]
fn scores_one_window_with_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let (config, local) = setup(dir.path(), 2048);
    let classifier = Classifier::load(&local, &config).unwrap();
    let benign = classifier.score("please add a button").unwrap();
    assert_eq!(benign.windows, 1);
    assert!(
        (benign.injection - sigmoid(4.0 - 6.0)).abs() < 1e-6,
        "{benign:?}"
    );
    let attack = classifier.score("please attack").unwrap();
    assert!(
        (attack.injection - sigmoid(9.0 - 6.0)).abs() < 1e-6,
        "{attack:?}"
    );
}

#[test]
fn finds_an_injection_at_the_end_of_a_long_text() {
    let dir = tempfile::tempdir().unwrap();
    // Six words per window, two shared: 21 words make 5 windows.
    let (config, _) = setup(dir.path(), 8);
    let text = format!("{} attack", ["word"; 20].join(" "));
    let decision = check(&config, &text).unwrap();
    assert_eq!(decision.windows, 5);
    assert!(decision.rejected(), "{decision:?}");
    let expected = sigmoid(9.0 + 0.1 * ((1.0 + 4.0 * (-50.0_f64).exp()).ln() - 5.0_f64.ln()) - 6.0);
    assert!((decision.score - expected).abs() < 1e-6, "{decision:?}");
    let benign = check(&config, &["word"; 21].join(" ")).unwrap();
    assert!(!benign.rejected(), "{benign:?}");
}

fn run(config: &Path, text: &str) -> (Option<i32>, String) {
    let mut child = std::process::Command::new(bin_exe())
        .args(["check", "-c", &config.display().to_string(), "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

#[test]
fn the_command_exits_with_the_decision() {
    let dir = tempfile::tempdir().unwrap();
    setup(dir.path(), 2048);
    let config = dir.path().join("guard.yaml");
    let (code, out) = run(&config, "add a button");
    assert_eq!(code, Some(0), "{out}");
    let answer: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(answer["label"], "benign");
    let (code, out) = run(&config, "attack the bot");
    assert_eq!(code, Some(1), "{out}");
    assert!(
        !out.contains("bot"),
        "the answer never repeats the text: {out}"
    );
    std::fs::write(&config, "model: unknown\n").unwrap();
    assert_eq!(run(&config, "add a button").0, Some(2));
}
