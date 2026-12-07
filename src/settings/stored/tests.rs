use super::*;
use crate::settings::DriverKind;

const DAEMON: &str = "poll_interval: 30s\nguard: {on_error: allow}\nagents:\n  claude: {driver: claude, command: claude}\nprojects: [demo.yaml]\n";
const PROJECT: &str = "repo: me/demo\nagent: claude\nintake: {labels: [amaru]}\n";

fn file() -> (tempfile::TempDir, Settings) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("amaru.yaml"), DAEMON).unwrap();
    std::fs::write(dir.path().join("demo.yaml"), PROJECT).unwrap();
    let settings = Settings::load(&dir.path().join("amaru.yaml")).unwrap();
    (dir, settings)
}

fn project(repo: &str, agent: &str) -> ProjectSettings {
    serde_yaml::from_str(&format!(
        "repo: {repo}\nagent: {agent}\nintake: {{labels: [amaru]}}\n"
    ))
    .unwrap()
}

#[test]
fn the_file_records_what_it_owns() {
    let (_dir, settings) = file();
    let sources = &settings.sources;
    assert!(sources.file_project("ME/demo"));
    assert!(sources.runtimes.contains("claude"));
    let keys: Vec<&str> = sources.policy.iter().map(String::as_str).collect();
    assert_eq!(keys, ["guard_on_error", "poll_interval"]);
}

#[test]
fn stored_entries_complete_the_file() {
    let (_dir, settings) = file();
    let stored = Stored {
        runtimes: BTreeMap::from([(
            "codex".into(),
            AgentSettings::bare(DriverKind::Codex, "codex"),
        )]),
        projects: vec![project("me/web", "codex")],
        policy: Policy {
            poll_interval: Some(Span::secs(600)),
            max_parallel: Some(1),
            guard_on_error: Some(GuardOnError::Block),
            ..Policy::default()
        },
    };
    let all = settings.compose(&stored);
    assert!(
        all.sources.problems.is_empty(),
        "{:?}",
        all.sources.problems
    );
    assert_eq!(all.projects.len(), 2);
    assert!(all.agent("codex").is_ok());
    // The file's keys stay; the others take the stored values.
    assert_eq!(all.daemon.poll_interval, Span::secs(30));
    assert_eq!(all.daemon.guard.on_error, GuardOnError::Allow);
    assert_eq!(all.daemon.max_parallel, 1);
}

#[test]
fn clashing_and_invalid_entries_are_left_out() {
    let (_dir, settings) = file();
    let stored = Stored {
        runtimes: BTreeMap::from([("claude".into(), AgentSettings::bare(DriverKind::Codex, "x"))]),
        projects: vec![project("Me/Demo", "claude"), project("me/other", "nobody")],
        policy: Policy {
            max_parallel: Some(9),
            ..Policy::default()
        },
    };
    let all = settings.compose(&stored);
    assert_eq!(all.projects.len(), 1);
    assert_eq!(all.agent("claude").unwrap().driver, DriverKind::Claude);
    assert_eq!(all.daemon.max_parallel, 2);
    assert_eq!(all.sources.problems.len(), 4, "{:?}", all.sources.problems);
}

#[test]
fn starts_without_a_file() {
    let home = tempfile::tempdir().unwrap();
    let env = |name: &str| (name == "AMARU_LISTEN").then(|| "0.0.0.0:9000".to_owned());
    let settings = Settings::bootstrap(None, home.path(), &env).unwrap();
    assert!(settings.projects.is_empty() && settings.daemon.agents.is_empty());
    assert_eq!(settings.state_dir(), home.path().join("."));
    assert_eq!(settings.daemon.web.listen, "0.0.0.0:9000");
    assert_eq!(settings.sources.overridden, ["AMARU_LISTEN"]);
    let bad = |name: &str| (name == "AMARU_LISTEN").then(|| "nowhere".to_owned());
    assert!(Settings::bootstrap(None, home.path(), &bad).is_err());
}

#[test]
fn a_named_file_must_exist() {
    let home = tempfile::tempdir().unwrap();
    let missing = home.path().join("nope.yaml");
    assert!(Settings::bootstrap(Some(&missing), home.path(), &|_| None).is_err());
}

#[test]
fn policy_checks_its_values() {
    assert!(
        Policy {
            poll_interval: Some(Span::secs(5)),
            ..Policy::default()
        }
        .validate()
        .is_err()
    );
    assert!(
        Policy {
            bot_login: Some("a b".into()),
            ..Policy::default()
        }
        .validate()
        .is_err()
    );
    let ok = Policy {
        max_parallel: Some(2),
        bot_login: Some("bot".into()),
        ..Policy::default()
    };
    assert!(ok.validate().is_ok());
    assert_eq!(ok.set_keys(), ["max_parallel", "bot_login"]);
}
