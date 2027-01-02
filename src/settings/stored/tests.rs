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

/// A daemon file with hosts on, so 0 tickets at once is allowed.
fn hosted() -> (tempfile::TempDir, Settings) {
    let dir = tempfile::tempdir().unwrap();
    let daemon = format!("{DAEMON}hosts:\n  enabled: true\n");
    std::fs::write(dir.path().join("amaru.yaml"), daemon).unwrap();
    std::fs::write(dir.path().join("demo.yaml"), PROJECT).unwrap();
    let settings = Settings::load(&dir.path().join("amaru.yaml")).unwrap();
    (dir, settings)
}

#[test]
fn the_page_may_hand_every_ticket_to_the_hosts() {
    let (_dir, settings) = hosted();
    let stored = Stored {
        policy: Policy {
            max_parallel: Some(0),
            ..Policy::default()
        },
        ..Stored::default()
    };
    let all = settings.compose(&stored);
    assert!(
        all.sources.problems.is_empty(),
        "{:?}",
        all.sources.problems
    );
    assert_eq!(all.daemon.max_parallel, 0);
}

#[test]
fn the_page_cannot_leave_a_daemon_with_no_place_to_run() {
    // `Policy::validate` sees one key at a time: 0 is a valid number, and
    // only the pair with the hosts says it would run nothing.
    let (_dir, settings) = file();
    let stored = Stored {
        policy: Policy {
            max_parallel: Some(0),
            ..Policy::default()
        },
        ..Stored::default()
    };
    let all = settings.compose(&stored);
    assert_eq!(all.daemon.max_parallel, 2, "the default is kept");
    assert!(
        all.sources
            .problems
            .iter()
            .any(|p| p.contains("nothing would run a ticket")),
        "{:?}",
        all.sources.problems
    );
}

#[test]
fn the_file_records_what_it_still_declares() {
    let (_dir, settings) = file();
    assert_eq!(
        settings.sources.declared,
        [
            "agents.claude",
            "project me/demo",
            "poll_interval",
            "guard.on_error"
        ]
    );
    // It applies once the database adopted it.
    assert!(settings.projects.is_empty() && settings.daemon.agents.is_empty());
    assert_eq!(
        settings.daemon.poll_interval,
        DaemonSettings::default().poll_interval
    );
}

#[test]
fn an_unknown_key_says_where_settings_go() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("amaru.yaml");
    for text in ["runtimes: {}\n", "poll_interval: 30s\npolicy: {}\n"] {
        std::fs::write(&path, text).unwrap();
        let error = format!("{:#}", Settings::load(&path).unwrap_err());
        assert!(error.contains("amaru config apply"), "{error}");
    }
}

#[test]
fn stored_entries_are_laid_on_the_bootstrap_settings() {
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
            paused: Some(true),
            guard_on_error: Some(GuardOnError::Block),
            ..Policy::default()
        },
    };
    let all = settings.compose(&stored);
    assert_eq!(all.sources.problems, Vec::<String>::new());
    // The database alone says what there is, whatever the file declares.
    assert_eq!(all.projects.len(), 1);
    assert!(all.agent("codex").is_ok() && all.agent("claude").is_err());
    assert_eq!(all.daemon.poll_interval, Span::secs(600));
    assert_eq!(all.daemon.guard.on_error, GuardOnError::Block);
    assert_eq!(all.daemon.max_parallel, 1);
    assert!(all.daemon.paused);
    // A key taken out of the policy has its default again.
    let none = all.compose(&Stored::default());
    assert_eq!(none.daemon.max_parallel, 2);
    assert!(!none.daemon.paused);
}

#[test]
fn invalid_entries_are_left_out() {
    let (_dir, settings) = file();
    let stored = Stored {
        runtimes: BTreeMap::from([(
            "bad".into(),
            AgentSettings {
                model: Some("o3".into()),
                ..AgentSettings::bare(DriverKind::Codex, "codex")
            },
        )]),
        projects: vec![project("me/other", "nobody")],
        policy: Policy {
            max_parallel: Some(9),
            ..Policy::default()
        },
    };
    let all = settings.compose(&stored);
    assert!(all.projects.is_empty());
    assert_eq!(all.daemon.max_parallel, 2);
    assert_eq!(all.sources.problems.len(), 3, "{:?}", all.sources.problems);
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
fn wanaku_is_off_unless_turned_on_and_the_environment_switches_it() {
    let home = tempfile::tempdir().unwrap();
    let off = Settings::bootstrap(None, home.path(), &|_| None).unwrap();
    assert!(off.daemon.wanaku.on().is_none());
    let env = |name: &str| match name {
        "AMARU_WANAKU" => Some("1".to_owned()),
        "AMARU_WANAKU_UI_PORT" => Some("8866".to_owned()),
        _ => None,
    };
    let on = Settings::bootstrap(None, home.path(), &env).unwrap();
    let wanaku = on.daemon.wanaku.on().unwrap();
    assert_eq!(wanaku.gateway_url(), "http://127.0.0.1:8081/amaru/mcp");
    assert_eq!((wanaku.ui_port, wanaku.ui_url.as_deref()), (8866, None));
    assert_eq!(
        on.sources.overridden,
        ["AMARU_WANAKU", "AMARU_WANAKU_UI_PORT"]
    );
    for (name, value) in [
        ("AMARU_WANAKU", "yes"),
        ("AMARU_WANAKU_UI_PORT", "0"),
        ("AMARU_WANAKU_UI_PORT", "x"),
        ("AMARU_WANAKU_UI_URL", "triton"),
    ] {
        let bad = |n: &str| (n == name).then(|| value.to_owned());
        assert!(
            Settings::bootstrap(None, home.path(), &bad).is_err(),
            "{name}"
        );
    }
}

#[test]
fn amaru_wanaku_0_turns_off_what_the_file_turns_on() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("amaru.yaml");
    std::fs::write(&file, "wanaku:\n  enabled: true\n  namespace: team-a\n").unwrap();
    let zero = |name: &str| (name == "AMARU_WANAKU").then(|| "0".to_owned());
    assert!(
        Settings::bootstrap(Some(&file), home.path(), &zero)
            .unwrap()
            .daemon
            .wanaku
            .on()
            .is_none()
    );
    std::fs::write(&file, "wanaku:\n  namespace: Team_A\n").unwrap();
    assert!(Settings::bootstrap(Some(&file), home.path(), &|_| None).is_err());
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

#[test]
fn the_policy_takes_iana_time_zones_only() {
    let read = |yaml: &str| serde_yaml::from_str::<Policy>(yaml);
    let policy = read("timezone: America/Sao_Paulo").unwrap();
    assert_eq!(policy.set_keys(), ["timezone"]);
    assert_eq!(
        policy.get("timezone").unwrap(),
        Some("America/Sao_Paulo".into())
    );
    for bad in ["Mars/Olympus", "UTC-3", "''"] {
        assert!(read(&format!("timezone: {bad}")).is_err(), "{bad}");
    }
}

/// The offset is the time zone's at that time, not a fixed one.
#[test]
fn times_follow_the_time_zone_and_its_daylight_saving() {
    let policy: Policy = serde_yaml::from_str("timezone: America/New_York").unwrap();
    let all = Settings::empty(std::path::Path::new("/home/me")).compose(&Stored {
        policy,
        ..Stored::default()
    });
    let told = |at: &str| all.daemon.local_time(at.parse().unwrap());
    // Clocks go forward on 2026-03-08 at 07:00 UTC, and back on 2026-11-01.
    assert_eq!(
        told("2026-03-08T06:59:00Z"),
        "2026-03-08 01:59 (America/New_York)"
    );
    assert_eq!(
        told("2026-03-08T07:00:00Z"),
        "2026-03-08 03:00 (America/New_York)"
    );
    assert_eq!(
        told("2026-12-01T02:00:00Z"),
        "2026-11-30 21:00 (America/New_York)"
    );
}
