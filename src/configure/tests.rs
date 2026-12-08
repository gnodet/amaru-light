use super::*;
use crate::{live::Live, settings::Span, testing::Fake, ticket::Origin};

fn spec(driver: DriverKind) -> RuntimeSpec {
    RuntimeSpec {
        driver,
        command: String::new(),
        args: vec![" --full-auto ".into(), " ".into()],
        env: None,
        setup: Some(vec![vec![" ".into()]]),
    }
}

fn project(repo: &str, agent: &str) -> ProjectSettings {
    serde_json::from_value(serde_json::json!({
        "repo": repo, "agent": agent, "intake": { "labels": ["amaru"] }
    }))
    .unwrap()
}

#[test]
fn a_runtime_spec_keeps_the_driver_defaults() {
    let runtime = spec(DriverKind::Codex).clean();
    assert_eq!(runtime.command, "codex");
    assert_eq!(runtime.args, ["--full-auto"]);
    assert!(runtime.setup.is_empty() && runtime.install.is_none());
}

#[test]
fn a_change_without_env_or_setup_keeps_the_stored_ones() {
    let mut stored = AgentSettings::bare(DriverKind::Claude, "claude");
    stored
        .env
        .insert("ANTHROPIC_BASE_URL".into(), "https://proxy".into());
    stored.setup = vec![vec!["claude".into(), "plugin".into()]];
    let mut change = spec(DriverKind::Claude);
    change.setup = None;
    change.args = vec!["--verbose".into()];
    let runtime = change.over(&stored).clean();
    assert_eq!(runtime.args, ["--verbose"]);
    assert_eq!(runtime.env, stored.env);
    assert_eq!(runtime.setup, stored.setup);
    let mut cleared = spec(DriverKind::Claude);
    cleared.env = Some(BTreeMap::new());
    assert!(cleared.over(&stored).clean().env.is_empty());
}

#[tokio::test]
async fn runtimes_and_projects_set_on_the_page_apply_after_a_reload() {
    let fake = Fake::new("").await;
    let live = Live::new(Services::clone(&fake.svc));
    let svc = live.current();
    let codex = spec(DriverKind::Codex).clean();
    save_runtime(&svc, "codex", &codex, true).unwrap();
    // A project may only name a runtime the settings have.
    assert!(save_project(&svc, &project("me/web", "codex"), true).is_err());
    let svc = live.reload().unwrap();
    save_project(&svc, &project("me/web", "codex"), true).unwrap();
    let svc = live.reload().unwrap();
    assert!(svc.settings.project("ME/WEB").is_some());
    assert!(!svc.settings.sources.file_project("me/web"));
    // Taken names, and what the file owns, are refused.
    assert!(save_runtime(&svc, "codex", &codex, true).is_err());
    assert!(save_runtime(&svc, "claude", &codex, false).is_err());
    assert!(save_runtime(&svc, "Bad Name", &codex, true).is_err());
    assert!(save_project(&svc, &project("me/app", "codex"), false).is_err());
    // A used runtime stays; an unused one goes.
    let error = delete_runtime(&svc, "codex").unwrap_err();
    assert!(error.is::<InUse>(), "{error:#}");
    delete_project(&svc, "me/web").unwrap();
    let svc = live.reload().unwrap();
    delete_runtime(&svc, "codex").unwrap();
    let svc = live.reload().unwrap();
    assert!(svc.settings.agent("codex").is_err());
    assert!(delete_project(&svc, "me/app").unwrap_err().is::<InUse>());
}

#[tokio::test]
async fn a_project_with_unfinished_tickets_stays() {
    let fake = Fake::new("").await;
    let live = Live::new(Services::clone(&fake.svc));
    save_project(&live.current(), &project("me/web", "claude"), true).unwrap();
    let svc = live.reload().unwrap();
    svc.store
        .claim("me/web", 3, "Work", Origin::Manual)
        .unwrap()
        .unwrap();
    assert!(delete_project(&svc, "me/web").unwrap_err().is::<InUse>());
}

#[tokio::test]
async fn the_policy_leaves_the_file_keys_alone() {
    let fake = Fake::new("").await;
    let live = Live::new(Services::clone(&fake.svc));
    let svc = live.current();
    // The test daemon file sets poll_interval.
    let poll = Policy {
        poll_interval: Some(Span::secs(600)),
        ..Policy::default()
    };
    assert!(save_policy(&svc, &poll).is_err());
    let one = Policy {
        max_parallel: Some(1),
        ..Policy::default()
    };
    save_policy(&svc, &one).unwrap();
    assert_eq!(live.reload().unwrap().settings.daemon.max_parallel, 1);
}

#[tokio::test]
async fn secrets_are_named_like_variables() {
    let fake = Fake::new("").await;
    let svc = &fake.svc;
    for bad in ["gh_token", "PATH", "AMARU_WEB_TOKEN", "A-B", ""] {
        assert!(set_secret(svc, bad, "x").is_err(), "{bad}");
    }
    assert!(set_secret(svc, "GH_TOKEN", "  ").is_err());
    set_secret(svc, "GH_TOKEN", " abc ").unwrap();
    assert_eq!(svc.store.secret_values().unwrap()["GH_TOKEN"], "abc");
    delete_secret(svc, "GH_TOKEN").unwrap();
    assert!(delete_secret(svc, "GH_TOKEN").is_err());
}
