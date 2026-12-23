use super::*;
use crate::{agents::ProfileSpec, live::Live, settings::Span, testing::Fake, ticket::Origin};

fn profile_spec(name: &str) -> ProfileSpec {
    ProfileSpec {
        name: name.into(),
        role: "code-reviewer".into(),
        runtime: "claude".into(),
        model: None,
        reasoning_effort: None,
        account: None,
        resources: Vec::new(),
        mcp_servers: Vec::new(),
    }
}

fn spec(driver: DriverKind) -> RuntimeSpec {
    RuntimeSpec {
        driver,
        command: String::new(),
        args: vec![" --full-auto ".into(), " ".into()],
        env: None,
        setup: Some(vec![vec![" ".into()]]),
        endpoint: None,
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

#[test]
fn an_endpoint_is_kept_when_left_out_and_removed_by_null() {
    let mut stored = AgentSettings::bare(DriverKind::OpenCode, "opencode");
    let endpoint: Box<EndpointSettings> =
        serde_json::from_str(r#"{"url":"http://llm:8000/v1","models":["m"]}"#).unwrap();
    stored.endpoint = Some(endpoint.clone());
    let left_out: RuntimeSpec = serde_json::from_str(r#"{"driver":"opencode"}"#).unwrap();
    assert_eq!(left_out.over(&stored).clean().endpoint, Some(endpoint));
    let cleared: RuntimeSpec =
        serde_json::from_str(r#"{"driver":"opencode","endpoint":null}"#).unwrap();
    assert_eq!(cleared.over(&stored).clean().endpoint, None);
    let changed: RuntimeSpec = serde_json::from_str(
        r#"{"driver":"opencode","endpoint":{"url":"https://llm/v1","key_env":"K","models":["n"]}}"#,
    )
    .unwrap();
    let runtime = changed.over(&stored).clean();
    let endpoint = runtime.endpoint.unwrap();
    assert_eq!(
        (endpoint.url.as_str(), endpoint.models),
        ("https://llm/v1", vec!["n".to_owned()])
    );
    assert_eq!(endpoint.key_env.as_deref(), Some("K"));
}

#[tokio::test]
async fn a_bad_endpoint_set_on_the_page_is_refused() {
    let fake = Fake::new("").await;
    let mut claude = spec(DriverKind::Claude).clean();
    claude.endpoint = serde_json::from_str(r#"{"url":"http://llm/v1","models":["m"]}"#).unwrap();
    let error = save_runtime(&fake.svc, "proxy", &claude, true).unwrap_err();
    assert!(
        format!("{error:#}").contains("opencode driver"),
        "{error:#}"
    );
    let mut opencode = spec(DriverKind::OpenCode).clean();
    opencode.endpoint = serde_json::from_str(r#"{"url":"llm/v1","models":["m"]}"#).unwrap();
    let error = save_runtime(&fake.svc, "local", &opencode, true).unwrap_err();
    assert!(format!("{error:#}").contains("endpoint.url"), "{error:#}");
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
async fn a_fallback_or_reviewer_agent_may_be_a_profile_the_store_knows() {
    let fake = Fake::new("").await;
    let svc = fake.svc;
    svc.store.create_profile(&profile_spec("Eng")).unwrap();
    // A profile is accepted as the fallback agent, like tickets and
    // /api/projects/agent already accept it.
    save_project(&svc, &project("me/web", "profile:eng"), true).unwrap();
    // A profile that does not exist is refused, as `choose_agent` refuses it.
    let error = save_project(&svc, &project("me/other", "profile:nope"), true).unwrap_err();
    assert!(format!("{error:#}").contains("profile:nope"), "{error:#}");
    // The same holds for the independent reviewer.
    let mut reviewed: ProjectSettings = serde_json::from_value(serde_json::json!({
        "repo": "me/reviewed", "agent": "claude",
        "review": { "self": "other_agent", "reviewer_agent": "profile:eng" },
        "intake": { "labels": ["amaru"] }
    }))
    .unwrap();
    save_project(&svc, &reviewed, true).unwrap();
    reviewed.review.reviewer_agent = Some("profile:nope".into());
    reviewed.repo = "me/reviewed2".into();
    let error = save_project(&svc, &reviewed, true).unwrap_err();
    assert!(format!("{error:#}").contains("profile:nope"), "{error:#}");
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
