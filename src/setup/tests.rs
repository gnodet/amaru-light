use super::*;
use crate::{app, settings::Settings};
use std::{path::Path, sync::Arc};

/// The services of a daemon file whose agents are `sh`, with HOME and the
/// config directories inside `dir`.
fn services(dir: &Path, agents: &str) -> Arc<Services> {
    std::fs::write(
        dir.join("project.yaml"),
        "repo: me/demo\nagent: one\nintake:\n  labels: [amaru]\n",
    )
    .unwrap();
    let daemon = format!("agents:\n{agents}projects: [project.yaml]\n");
    std::fs::write(dir.join("amaru.yaml"), daemon).unwrap();
    app::services(&dir.join("amaru.yaml")).unwrap()
}

fn agent(name: &str, driver: &str, home: &Path, extra: &str) -> String {
    format!(
        "  {name}:\n    driver: {driver}\n    command: sh\n    env:\n      HOME: {}\n{extra}",
        home.display()
    )
}

#[tokio::test]
async fn runs_the_steps_in_order_with_the_agent_env() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let steps = "    setup:\n      - [-c, 'echo first >> \"$HOME/log\"']\n      - [-c, 'echo \"$PWD\" >> \"$HOME/log\"']\n";
    let s = services(dir.path(), &agent("one", "codex", &home, steps));
    assert_eq!(prepare(&s).await, 0);
    let log = std::fs::read_to_string(home.join("log")).unwrap();
    assert_eq!(
        log,
        format!("first\n{}\n", home.canonicalize().unwrap().display())
    );
}

#[tokio::test]
async fn a_failed_step_is_counted_and_the_rest_still_run() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let steps = "    setup:\n      - [-c, 'exit 3']\n      - [-c, 'touch \"$HOME/after\"']\n";
    let s = services(dir.path(), &agent("one", "claude", &home, steps));
    assert_eq!(prepare(&s).await, 1);
    assert!(home.join("after").exists());
}

#[tokio::test]
async fn installs_the_instructions_where_each_cli_reads_them() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let codex_home = dir.path().join("codex");
    std::fs::write(dir.path().join("claude.md"), "Be brief.\n").unwrap();
    std::fs::write(dir.path().join("codex.md"), "Run the checks.\n").unwrap();
    let claude = agent("one", "claude", &home, "    instructions: claude.md\n");
    let codex = format!(
        "{}      CODEX_HOME: {}\n    instructions: codex.md\n",
        agent("two", "codex", &home, ""),
        codex_home.display()
    );
    let s = services(dir.path(), &format!("{claude}{codex}"));
    assert_eq!(prepare(&s).await, 0);
    let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
    assert_eq!(read(home.join(".claude/CLAUDE.md")), "Be brief.\n");
    assert_eq!(read(codex_home.join("AGENTS.md")), "Run the checks.\n");

    // A changed resource replaces the old copy at the next start; the file it
    // came from is no longer read.
    std::fs::write(dir.path().join("claude.md"), "Be brisk.\n").unwrap();
    let id = s.settings.agent("one").unwrap().instructions.clone();
    let spec = crate::agents::ResourceSpec {
        name: "claude".into(),
        content: "Be thorough.\n".into(),
        ..Default::default()
    };
    s.store.update_resource(&id.unwrap(), &spec).unwrap();
    assert_eq!(prepare(&s).await, 0);
    assert_eq!(read(home.join(".claude/CLAUDE.md")), "Be thorough.\n");
}

#[tokio::test]
async fn installs_bob_instructions_as_a_user_wide_rule() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::write(dir.path().join("bob.md"), "Write the result file.\n").unwrap();
    let bob = agent("one", "bob", &home, "    instructions: bob.md\n");
    let s = services(dir.path(), &bob);
    assert_eq!(prepare(&s).await, 0);
    let rule = std::fs::read_to_string(home.join(".bob/rules/amaru.md")).unwrap();
    assert_eq!(rule, "Write the result file.\n");
}

#[tokio::test]
async fn installs_opencode_instructions_in_its_config_dir() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let config = dir.path().join("opencode");
    std::fs::write(dir.path().join("opencode.md"), "Open the PR.\n").unwrap();
    let default = agent("one", "opencode", &home, "    instructions: opencode.md\n");
    let moved = format!(
        "{}      OPENCODE_CONFIG_DIR: {}\n    instructions: opencode.md\n",
        agent("two", "opencode", &home, ""),
        config.display()
    );
    let s = services(dir.path(), &format!("{default}{moved}"));
    assert_eq!(prepare(&s).await, 0);
    let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
    assert_eq!(
        read(home.join(".config/opencode/AGENTS.md")),
        "Open the PR.\n"
    );
    assert_eq!(read(config.join("AGENTS.md")), "Open the PR.\n");
}

#[tokio::test]
async fn installs_omp_instructions_in_its_agent_dir() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let agent_dir = dir.path().join("omp");
    std::fs::write(dir.path().join("omp.md"), "Open the PR.\n").unwrap();
    let default = agent("one", "omp", &home, "    instructions: omp.md\n");
    let moved = format!(
        "{}      PI_CODING_AGENT_DIR: {}\n    instructions: omp.md\n",
        agent("two", "omp", &home, ""),
        agent_dir.display()
    );
    let s = services(dir.path(), &format!("{default}{moved}"));
    assert_eq!(prepare(&s).await, 0);
    let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
    assert_eq!(read(home.join(".omp/agent/AGENTS.md")), "Open the PR.\n");
    assert_eq!(read(agent_dir.join("AGENTS.md")), "Open the PR.\n");
}

#[test]
fn a_missing_instructions_file_or_empty_step_fails_at_load() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("project.yaml"),
        "repo: me/demo\nagent: one\nintake:\n  labels: [amaru]\n",
    )
    .unwrap();
    for extra in ["    instructions: nowhere.md\n", "    setup:\n      - []\n"] {
        let daemon = format!(
            "agents:\n  one:\n    driver: codex\n    command: codex\n{extra}projects: [project.yaml]\n"
        );
        std::fs::write(dir.path().join("amaru.yaml"), daemon).unwrap();
        let err = Settings::load(&dir.path().join("amaru.yaml")).unwrap_err();
        assert!(format!("{err:#}").contains("agent 'one'"), "{err:#}");
    }
}
