use super::*;

#[test]
fn parses_agent_keys() {
    assert_eq!(AgentKey::parse("claude"), AgentKey::Runtime("claude"));
    assert_eq!(
        AgentKey::parse("profile:code-reviewer"),
        AgentKey::Profile("code-reviewer")
    );
    assert_eq!(profile_key("x"), "profile:x");
}

#[test]
fn makes_safe_slugs() {
    assert_eq!(slug("Code Reviewer"), "code-reviewer");
    assert_eq!(slug("  Claude: Work!! "), "claude-work");
    assert_eq!(slug("../../etc"), "etc");
    assert_eq!(slug("!!!"), "item");
    assert!(is_slug("claude-work-2"));
    for bad in ["", "../x", "a/b", "-x", "Upper", "a b"] {
        assert!(!is_slug(bad), "{bad}");
    }
}

#[test]
fn account_dirs_stay_under_the_state_dir() {
    let dir = account_dir(Path::new("/state"), "claude-work").unwrap();
    assert_eq!(dir, Path::new("/state/accounts/claude-work"));
    assert!(account_dir(Path::new("/state"), "../home").is_err());
    assert!(account_dir(Path::new("/state"), "default:claude").is_err());
    assert_eq!(
        DriverKind::Claude.cli().account_variable,
        "CLAUDE_CONFIG_DIR"
    );
    assert_eq!(DriverKind::Codex.cli().account_variable, "CODEX_HOME");
    assert_eq!(
        DriverKind::Omp.cli().account_variable,
        "PI_CODING_AGENT_DIR"
    );
}

#[test]
fn cleans_a_role_and_rejects_bad_names() {
    let spec = RoleSpec {
        name: "  Reviewer ".into(),
        responsibilities: vec![" Review ".into(), String::new()],
        ..RoleSpec::default()
    }
    .clean()
    .unwrap();
    assert_eq!(spec.name, "Reviewer");
    assert_eq!(spec.responsibilities, ["Review"]);
    assert!(RoleSpec::default().clean().is_err());
    let long = RoleSpec {
        name: "x".repeat(MAX_NAME + 1),
        ..RoleSpec::default()
    };
    assert!(long.clean().is_err());
}

#[test]
fn models_cannot_smuggle_flags() {
    assert_eq!(model("sonnet").unwrap().as_deref(), Some("sonnet"));
    assert_eq!(model(" ").unwrap(), None);
    assert!(model("--dangerously-skip-permissions").is_err());
    assert!(model("a b").is_err());
    assert!(model("x;rm -rf").is_err());
}

#[test]
fn knowledge_sources_are_repo_paths_or_https() {
    assert_eq!(source("docs/adr").unwrap().as_deref(), Some("docs/adr"));
    assert!(source("https://example.com/x").unwrap().is_some());
    for bad in ["/etc/passwd", "../secrets", "http://x", "docs/../../x"] {
        assert!(source(bad).is_err(), "{bad}");
    }
}

#[test]
fn profiles_drop_the_default_account_and_blank_projects() {
    let spec = ProfileSpec {
        name: "P".into(),
        account: Some("default:claude".into()),
        resources: vec![ProfileResource {
            resource: " r ".into(),
            project: Some(" Me/App ".into()),
            active: true,
        }],
        ..ProfileSpec::default()
    }
    .clean()
    .unwrap();
    assert_eq!(spec.account, None);
    assert_eq!(spec.resources[0].resource, "r");
    assert_eq!(spec.resources[0].project.as_deref(), Some("me/app"));
}

#[test]
fn writes_the_role_for_the_prompt() {
    let spec = RoleSpec {
        name: "Code Reviewer".into(),
        description: "Reviews changes.".into(),
        responsibilities: vec!["Find bugs".into()],
        instructions: "Be terse.".into(),
        files: FileAccess::ReadOnly,
        commands: CommandAccess::ProjectChecks,
        evaluation: Evaluation {
            success: vec!["No open finding".into()],
            ..Evaluation::default()
        },
        ..RoleSpec::default()
    };
    let text = role_prompt(&spec);
    assert!(text.starts_with("## Your role: Code Reviewer"));
    assert!(text.contains("### Responsibilities\n\n- Find bugs"));
    assert!(text.contains("### Success conditions\n\n- No open finding"));
    assert!(text.contains("### Instructions\n\nBe terse."));
    assert!(text.contains("change no file"));
    assert!(!text.contains("### Constraints"));
}

#[test]
fn a_profile_turns_role_resources_off_and_adds_its_own_per_project() {
    let link = |resource: &str, project: Option<&str>, active: bool| ProfileResource {
        resource: resource.into(),
        project: project.map(Into::into),
        active,
    };
    let role = ["skill".to_owned(), "playbook".to_owned()];
    let profile = [
        link("playbook", Some("me/app"), false),
        link("adrs", Some("me/app"), true),
        link("style", None, true),
    ];
    assert_eq!(
        active_resources(&role, &profile, "Me/App"),
        ["skill", "adrs", "style"]
    );
    assert_eq!(
        active_resources(&role, &profile, "other/repo"),
        ["skill", "playbook", "style"]
    );
}
