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
        instructions: None,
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
    let runtime = spec(DriverKind::Codex).over(None);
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
    let runtime = change.over(Some(&stored));
    assert_eq!(runtime.args, ["--verbose"]);
    assert_eq!(runtime.env, stored.env);
    assert_eq!(runtime.setup, stored.setup);
    let mut cleared = spec(DriverKind::Claude);
    cleared.env = Some(BTreeMap::new());
    assert!(cleared.over(Some(&stored)).env.is_empty());
}

#[test]
fn an_endpoint_is_kept_when_left_out_and_removed_by_null() {
    let mut stored = AgentSettings::bare(DriverKind::OpenCode, "opencode");
    let endpoint: Box<EndpointSettings> =
        serde_json::from_str(r#"{"url":"http://llm:8000/v1","models":["m"]}"#).unwrap();
    stored.endpoint = Some(endpoint.clone());
    let left_out: RuntimeSpec = serde_json::from_str(r#"{"driver":"opencode"}"#).unwrap();
    assert_eq!(left_out.over(Some(&stored)).endpoint, Some(endpoint));
    let cleared: RuntimeSpec =
        serde_json::from_str(r#"{"driver":"opencode","endpoint":null}"#).unwrap();
    assert_eq!(cleared.over(Some(&stored)).endpoint, None);
    let changed: RuntimeSpec = serde_json::from_str(
        r#"{"driver":"opencode","endpoint":{"url":"https://llm/v1","key_env":"K","models":["n"]}}"#,
    )
    .unwrap();
    let runtime = changed.over(Some(&stored));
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
    let mut claude = spec(DriverKind::Claude).over(None);
    claude.endpoint = serde_json::from_str(r#"{"url":"http://llm/v1","models":["m"]}"#).unwrap();
    let error = save_runtime(&fake.svc, "proxy", &claude, true).unwrap_err();
    assert!(
        format!("{error:#}").contains("opencode driver"),
        "{error:#}"
    );
    let mut opencode = spec(DriverKind::OpenCode).over(None);
    opencode.endpoint = serde_json::from_str(r#"{"url":"llm/v1","models":["m"]}"#).unwrap();
    let error = save_runtime(&fake.svc, "local", &opencode, true).unwrap_err();
    assert!(format!("{error:#}").contains("endpoint.url"), "{error:#}");
}

#[test]
fn a_change_keeps_what_the_page_does_not_show() {
    let mut stored = AgentSettings::bare(DriverKind::Claude, "claude");
    stored.login = Some(vec!["in".into()]);
    stored.instructions = Some("house-rules".into());
    let kept = spec(DriverKind::Claude).over(Some(&stored));
    assert_eq!(kept.login, stored.login);
    assert_eq!(kept.instructions, stored.instructions);
    // Another CLI signs in otherwise.
    let other = spec(DriverKind::Codex).over(Some(&stored));
    assert_eq!(
        (other.login, other.instructions),
        (None, stored.instructions.clone())
    );
    let mut cleared = spec(DriverKind::Claude);
    cleared.instructions = Some(None);
    assert_eq!(cleared.over(Some(&stored)).instructions, None);
}

#[tokio::test]
async fn runtimes_and_projects_set_on_the_page_apply_after_a_reload() {
    let fake = Fake::new("").await;
    let live = Live::new(Services::clone(&fake.svc));
    let svc = live.current();
    let codex = spec(DriverKind::Codex).over(None);
    save_runtime(&svc, "codex", &codex, true).unwrap();
    // A project may only name a runtime the settings have.
    assert!(save_project(&svc, &project("me/web", "codex"), &[], true).is_err());
    let svc = live.reload().unwrap();
    save_project(&svc, &project("me/web", "codex"), &[], true).unwrap();
    let svc = live.reload().unwrap();
    assert!(svc.settings.project("ME/WEB").is_some());
    // Taken and bad names are refused.
    assert!(save_runtime(&svc, "codex", &codex, true).is_err());
    assert!(save_runtime(&svc, "nobody", &codex, false).is_err());
    assert!(save_runtime(&svc, "Bad Name", &codex, true).is_err());
    assert!(save_project(&svc, &project("me/web", "codex"), &[], true).is_err());
    assert!(save_project(&svc, &project("me/none", "codex"), &[], false).is_err());
    // A used runtime stays; an unused one goes.
    let error = delete_runtime(&svc, "codex").unwrap_err();
    assert!(error.is::<InUse>(), "{error:#}");
    delete_project(&svc, "me/web").unwrap();
    assert!(
        delete_runtime(&svc, "codex").is_err(),
        "a profile runs on it"
    );
    svc.store.delete_profile("codex").unwrap();
    delete_runtime(&svc, "codex").unwrap();
    let svc = live.reload().unwrap();
    assert!(svc.settings.agent("codex").is_err());
}

#[tokio::test]
async fn a_fallback_or_reviewer_agent_may_be_a_profile_the_store_knows() {
    let fake = Fake::new("").await;
    let svc = fake.svc;
    svc.store.create_profile(&profile_spec("Eng")).unwrap();
    // A profile is accepted as the fallback agent, like tickets and
    // /api/projects/agent already accept it.
    save_project(&svc, &project("me/web", "profile:eng"), &[], true).unwrap();
    // A profile that does not exist is refused, as `choose_agent` refuses it.
    let error = save_project(&svc, &project("me/other", "profile:nope"), &[], true).unwrap_err();
    assert!(
        format!("{error:#}").contains("no agent profile 'nope'"),
        "{error:#}"
    );
    // The same holds for the independent reviewer.
    let mut reviewed: ProjectSettings = serde_json::from_value(serde_json::json!({
        "repo": "me/reviewed", "agent": "claude",
        "review": { "self": "other_agent", "reviewer_agent": "profile:eng" },
        "intake": { "labels": ["amaru"] }
    }))
    .unwrap();
    save_project(&svc, &reviewed, &[], true).unwrap();
    reviewed.review.reviewer_agent = Some("profile:nope".into());
    reviewed.repo = "me/reviewed2".into();
    let error = save_project(&svc, &reviewed, &[], true).unwrap_err();
    assert!(
        format!("{error:#}").contains("no agent profile 'nope'"),
        "{error:#}"
    );
}

#[tokio::test]
async fn a_profile_whose_runtime_is_gone_is_refused_with_its_own_reason() {
    let fake = Fake::new("").await;
    let svc = fake.svc;
    // In the store, but not in the settings: as one the settings check left
    // out.
    let runtime = spec(DriverKind::Claude).over(None);
    svc.store.save_runtime("gone", &runtime).unwrap();
    let mut spec = profile_spec("Eng");
    spec.runtime = "gone".into();
    svc.store.create_profile(&spec).unwrap();
    let error = save_project(&svc, &project("me/other", "profile:eng"), &[], true).unwrap_err();
    assert!(
        format!("{error:#}").contains("runs on 'gone', which is no usable runtime"),
        "{error:#}"
    );
}

#[tokio::test]
async fn a_project_with_unfinished_tickets_stays() {
    let fake = Fake::new("").await;
    let live = Live::new(Services::clone(&fake.svc));
    save_project(&live.current(), &project("me/web", "claude"), &[], true).unwrap();
    let svc = live.reload().unwrap();
    svc.store
        .claim("me/web", 3, "Work", Origin::Manual)
        .unwrap()
        .unwrap();
    assert!(delete_project(&svc, "me/web").unwrap_err().is::<InUse>());
}

#[tokio::test]
async fn the_policy_applies_after_a_reload_and_does_not_poll_too_often() {
    let fake = Fake::new("").await;
    let live = Live::new(Services::clone(&fake.svc));
    let svc = live.current();
    let poll = Policy {
        poll_interval: Some(Span::secs(5)),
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

/// A secret must not move a CLI away from its account or its instructions.
#[test]
fn a_secret_cannot_set_a_directory_a_driver_uses() {
    for driver in DriverKind::ALL {
        let cli = driver.cli();
        for name in [Some(cli.account_variable), cli.instructions.variable] {
            let free = name.filter(|n| !RESERVED.contains(n));
            assert_eq!(free, None, "of {}", cli.name);
        }
    }
}

/// Renaming keeps an unfinished ticket's session, and waits for a ticket that
/// is being worked on.
#[tokio::test]
async fn a_rename_follows_the_tickets_and_waits_for_running_ones() {
    let fake = Fake::new("").await;
    let live = Live::new(Services::clone(&fake.svc));
    let svc = live.current();
    let mut ticket = fake.claim(1).await;
    ticket.session_id = Some("s1".into());
    ticket.session_agent = Some("claude".into());
    ticket.state = crate::ticket::State::Implementing;
    svc.store.save(&mut ticket).unwrap();
    let error = rename_runtime(&svc, "claude", "main").unwrap_err();
    assert!(error.is::<InUse>(), "{error:#}");
    ticket.state = crate::ticket::State::Blocked;
    svc.store.save(&mut ticket).unwrap();
    rename_runtime(&svc, "claude", "main").unwrap();
    let svc = live.reload().unwrap();
    let ticket = svc.store.get(ticket.id).unwrap().unwrap();
    let project = svc.settings.project("me/app").unwrap();
    assert_eq!(svc.ticket_agent(project, &ticket).unwrap(), "main");
    assert_eq!(svc.resolve(&project.agent).unwrap().runtime, "main");
}

/// The job of a self-review keeps the settings it started with, in which only
/// the old name of its reviewer's runtime is known.
#[tokio::test]
async fn a_rename_waits_for_a_ticket_whose_reviewer_runs_on_the_runtime() {
    let extra = "review: {self: other_agent, reviewer_agent: other}\n";
    let fake = Fake::with_project("", extra).await;
    let svc = &fake.svc;
    let mut ticket = fake.claim(1).await;
    ticket.state = crate::ticket::State::SelfReview;
    svc.store.save(&mut ticket).unwrap();
    let error = rename_runtime(svc, "other", "second").unwrap_err();
    assert!(error.is::<InUse>(), "{error:#}");
    ticket.state = crate::ticket::State::AwaitingReview;
    svc.store.save(&mut ticket).unwrap();
    rename_runtime(svc, "other", "second").unwrap();
}

/// So does a step at work whose agent the project no longer names.
#[tokio::test]
async fn a_rename_waits_for_the_agent_of_a_step_at_work() {
    let fake = Fake::new("").await;
    let svc = &fake.svc;
    let store = &svc.store;
    let mut ticket = fake.claim(1).await;
    ticket.state = crate::ticket::State::Implementing;
    store.save(&mut ticket).unwrap();
    let graph = serde_json::json!({
        "start": "a",
        "nodes": [{"id": "a", "name": "a", "kind": "agent",
                   "contract": {"objective": "Look around"}},
                  {"id": "done", "name": "done", "kind": "terminal", "result": "success"}],
        "edges": [{"id": "e1", "from": "a", "to": "done"}]
    });
    let spec = crate::workflow::records::WorkflowSpec {
        name: "Look".into(),
        description: String::new(),
    };
    let graph = serde_json::from_value(graph).unwrap();
    let flow = store.create_workflow("me/app", &spec, &graph).unwrap();
    store.publish(&flow.id, 1).unwrap();
    let run = crate::lifecycle::start_run(svc, ticket.id, &flow.id, 1).unwrap();
    let step = store.steps(run.id).unwrap().remove(0).id;
    assert!(store.begin_step(step, Some("other")).unwrap());
    let error = rename_runtime(svc, "other", "second").unwrap_err();
    assert!(error.is::<InUse>(), "{error:#}");
}

const ODD_NAME: &str = "agents:\n  claude.max: {driver: claude, command: claude}\n";

/// Adopt a daemon file with the runtime `claude.max`, and what it reports.
fn adopt_odd_name(svc: &Services, dir: &std::path::Path) -> Vec<String> {
    let path = dir.join("amaru.yaml");
    std::fs::write(&path, ODD_NAME).unwrap();
    let mut file = Settings::load(&path).unwrap();
    adopt(&svc.store, &mut file).unwrap();
    file.sources.problems
}

fn args_of(svc: &Services, name: &str) -> Vec<String> {
    svc.store.runtimes().unwrap().remove(name).unwrap().args
}

/// The daemon file of the earlier release took any runtime name: the
/// adoption stores it as it is and says to rename it, and the page may still
/// change the runtime.
#[tokio::test]
async fn a_runtime_adopted_under_a_name_the_page_refuses_can_be_changed() {
    let fake = Fake::new("").await;
    let svc = &fake.svc;
    let dir = tempfile::tempdir().unwrap();
    let problems = adopt_odd_name(svc, dir.path());
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].starts_with("agents.claude.max: ") && problems[0].contains("rename"),
        "{problems:?}"
    );
    let mut changed = svc.store.runtimes().unwrap().remove("claude.max").unwrap();
    changed.args = vec!["--verbose".into()];
    save_runtime(svc, "claude.max", &changed, false).unwrap();
    assert_eq!(args_of(svc, "claude.max"), ["--verbose"]);
    // Still refused for a new runtime.
    assert!(save_runtime(svc, "Claude.Max", &changed, true).is_err());
    // It is reported until it is renamed.
    let problems = adopt_odd_name(svc, dir.path());
    assert!(
        problems.iter().any(|p| p.contains("rename")),
        "{problems:?}"
    );
    rename_runtime(svc, "claude.max", "claude-max").unwrap();
    assert_eq!(adopt_odd_name(svc, dir.path()), Vec::<String>::new());
}

/// An export of such a runtime applies again on the same host, also changed.
#[tokio::test]
async fn an_export_of_a_runtime_under_a_name_the_page_refuses_applies_again() {
    let fake = Fake::new("").await;
    let svc = &fake.svc;
    let dir = tempfile::tempdir().unwrap();
    adopt_odd_name(svc, dir.path());
    let text = export(&svc.store).unwrap();
    assert!(text.contains("claude.max"), "{text}");
    let path = dir.path().join("export.yaml");
    let text = text.replacen(
        "command: claude\n",
        "command: claude\n    args: [--debug]\n",
        1,
    );
    std::fs::write(&path, &text).unwrap();
    let document = Document::read(&path).unwrap();
    apply(svc, &[document], false).unwrap();
    assert_eq!(args_of(svc, "claude.max"), ["--debug"]);
}
