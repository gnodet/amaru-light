use super::*;
use crate::settings::DriverKind;

fn shell(login: &str, status: &str) -> AgentSettings {
    AgentSettings {
        driver: DriverKind::Codex,
        command: "sh".to_owned(),
        args: Vec::new(),
        model: None,
        reasoning_effort: None,
        env: std::iter::once(("GREETING".to_owned(), "hello".to_owned())).collect(),
        login: Some(vec!["-c".to_owned(), login.to_owned()]),
        login_with_key: None,
        login_status: Some(vec!["-c".to_owned(), status.to_owned()]),
        setup: Vec::new(),
        instructions: None,
        install: None,
        uninstall: None,
        logout: None,
        endpoint: None,
    }
}

async fn ended(logins: &Logins, name: &str) -> LoginView {
    for _ in 0..200 {
        if logins.get(name).is_some_and(|v| !v.running) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let view = logins.get(name).unwrap();
    assert!(!view.running, "the sign-in did not end");
    view
}

#[tokio::test]
async fn passes_input_to_the_sign_in() {
    let logins = Logins::default();
    let agent = shell(
        "echo \"$GREETING, visit https://example.test\"; read code; echo \"got $code\"",
        "true",
    );
    let view = logins.start("codex", &agent, None, None).await.unwrap();
    assert!(view.running);
    logins.input("codex", "abc-123\n").await.unwrap();
    let view = ended(&logins, "codex").await;
    assert_eq!(view.exit.as_deref(), Some("finished"));
    assert!(
        view.output.contains("hello, visit https://example.test"),
        "{}",
        view.output
    );
    assert!(view.output.contains("got abc-123"), "{}", view.output);
    assert!(logins.input("codex", "late").await.is_err());
}

/// The output is not in the store, so the commands tell of it themselves.
#[tokio::test]
async fn a_command_tells_the_pages_of_its_output_and_its_end() {
    let changes = Arc::new(Changes::default());
    let installs = Logins::telling(&changes, Of::Installs);
    let mut reader = changes.read(None);
    let mut echo = Command::new("sh");
    echo.args(["-c", "sleep 0.1; echo hello"]);
    installs.run("codex", echo.stdout(Stdio::piped())).unwrap();
    let progress = Notice::Install {
        runtime: "codex".to_owned(),
    };
    let next = async |reader: &mut crate::changes::Reader| {
        let wait = tokio::time::timeout(Duration::from_secs(10), reader.next());
        wait.await.unwrap().unwrap()
    };
    assert_eq!(next(&mut reader).await, progress, "started");
    assert_eq!(next(&mut reader).await, progress, "output");
    assert_eq!(installs.get("codex").unwrap().output, "hello\n");
    assert_eq!(next(&mut reader).await, progress, "ended");
    assert!(!installs.get("codex").unwrap().running);
    let what = Config::Runtimes;
    assert_eq!(next(&mut reader).await, Notice::Config { what });
}

#[tokio::test]
async fn passes_the_key_and_closes_stdin() {
    let logins = Logins::default();
    let mut agent = shell("true", "true");
    // Like `codex login --with-api-key`: read to the end of input.
    agent.login_with_key = Some(vec![
        "-c".to_owned(),
        "key=$(cat); echo \"read ${#key} characters\"".to_owned(),
    ]);
    logins
        .start("codex", &agent, Some(" sk-secret-123 "), None)
        .await
        .unwrap();
    let view = ended(&logins, "codex").await;
    assert_eq!(view.exit.as_deref(), Some("finished"));
    assert!(
        view.output.contains("read 13 characters"),
        "{}",
        view.output
    );
    assert!(!view.output.contains("sk-secret"));
    agent.login_with_key = Some(Vec::new());
    assert!(
        logins
            .start("codex", &agent, Some("k"), None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn login_output_never_shows_the_key() {
    let logins = Logins::default();
    let mut agent = shell("true", "true");
    // A CLI that echoes what it read, and fails with it.
    agent.login_with_key = Some(vec![
        "-c".to_owned(),
        "key=$(cat); echo \"got $key\"; echo \"bad key $key\" >&2; exit 1".to_owned(),
    ]);
    logins
        .start("codex", &agent, Some("sk-echoed-456"), None)
        .await
        .unwrap();
    let view = ended(&logins, "codex").await;
    assert!(view.output.contains("got [key hidden]"), "{}", view.output);
    assert!(!view.output.contains("sk-echoed"), "{}", view.output);
    assert!(!view.exit.unwrap_or_default().contains("sk-echoed"));
}

#[tokio::test]
async fn stops_a_sign_in() {
    let logins = Logins::default();
    logins
        .start("codex", &shell("sleep 30 & sleep 30", "true"), None, None)
        .await
        .unwrap();
    logins.cancel("codex").unwrap();
    assert_eq!(
        ended(&logins, "codex").await.exit.as_deref(),
        Some("stopped")
    );
    assert!(logins.cancel("claude").is_err());
}

#[tokio::test]
async fn reports_the_status() {
    let yes = status(&shell("true", "echo signed in as bot")).await;
    assert_eq!(yes.signed_in, Some(true));
    assert_eq!(yes.detail, "signed in as bot");
    let no = status(&shell("true", "echo not signed in >&2; exit 1")).await;
    assert_eq!(no.signed_in, Some(false));
    assert_eq!(no.detail, "not signed in");
    // OpenCode's status ends well either way, and says it in words. The same
    // words from another CLI mean nothing.
    for driver in DriverKind::ALL {
        let mut agent = shell("true", "echo 'No authenticated integrations'");
        agent.driver = driver;
        let found = status(&agent).await;
        let signed_in = driver != DriverKind::OpenCode;
        assert_eq!(found.signed_in, Some(signed_in), "{driver:?}");
        assert_eq!(found.detail, "No authenticated integrations");
    }
    let mut missing = shell("true", "true");
    missing.command = "/nonexistent/agent".to_owned();
    assert_eq!(status(&missing).await.signed_in, None);
    assert!(
        Logins::default()
            .start("x", &missing, None, None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn grok_whoami_and_an_api_key() {
    // Grok's `whoami` ends well either way, and says it in words.
    let mut grok = shell("true", "echo 'Not logged in: no credentials'");
    grok.driver = DriverKind::Grok;
    let found = status(&grok).await;
    assert_eq!(found.signed_in, Some(false));
    assert_eq!(found.detail, "Not logged in: no credentials");
    // `whoami` still says signed out when only `XAI_API_KEY` is set.
    grok.env
        .insert("XAI_API_KEY".into(), "xai-made-up-key-wxyz".into());
    let keyed = status(&grok).await;
    assert_eq!(keyed.signed_in, Some(true));
    assert_eq!(keyed.detail, "using XAI_API_KEY");
    // A status command that fails is not a signed-out answer: the key
    // must not hide it.
    grok.login_status = Some(vec!["-c".to_owned(), "echo boom; exit 1".to_owned()]);
    let failed = status(&grok).await;
    assert_eq!(failed.signed_in, Some(false));
    assert!(failed.detail.contains("boom"), "{}", failed.detail);
}

#[test]
fn defaults_follow_the_driver() {
    let mut agent = shell("", "");
    agent.login = None;
    agent.login_status = None;
    assert_eq!(agent.login_args(), ["login", "--device-auth"]);
    assert_eq!(agent.key_login_args(), ["login", "--with-api-key"]);
    assert_eq!(agent.status_args(), ["login", "status"]);
    agent.driver = DriverKind::Claude;
    assert_eq!(agent.login_args(), ["auth", "login"]);
    assert!(agent.key_login_args().is_empty());
    assert_eq!(agent.status_args(), ["auth", "status", "--text"]);
    agent.driver = DriverKind::Bob;
    assert!(agent.login_args().is_empty());
    assert!(agent.key_login_args().is_empty());
    assert!(agent.status_args().is_empty());
    // omp signs in with a terminal provider login; it reads its API key from
    // `env`, and has no safe exit-code status command (see `status_args`).
    agent.driver = DriverKind::Omp;
    assert_eq!(agent.login_args(), ["login", "anthropic"]);
    assert!(agent.key_login_args().is_empty());
    assert!(agent.status_args().is_empty());
    // Kimi has a device flow, and no command that tells who is signed in.
    agent.driver = DriverKind::Kimi;
    assert_eq!(agent.login_args(), ["login"]);
    assert!(agent.key_login_args().is_empty());
    assert!(agent.status_args().is_empty());
    assert!(agent.logout_args().is_empty());
    // Grok has a device flow, and `whoami` tells who is signed in.
    agent.driver = DriverKind::Grok;
    assert_eq!(agent.login_args(), ["login", "--device-auth"]);
    assert!(agent.key_login_args().is_empty());
    assert_eq!(agent.status_args(), ["whoami"]);
    assert_eq!(agent.logout_args(), ["logout"]);
}

#[test]
fn opencode_defaults_sign_in_and_check_status() {
    let mut agent = shell("", "");
    agent.driver = DriverKind::OpenCode;
    agent.login = None;
    agent.login_status = None;
    assert_eq!(
        agent.login_args(),
        [
            "auth",
            "login",
            "opencode",
            "--method",
            "device",
            "--standalone"
        ]
    );
    assert!(agent.key_login_args().is_empty());
    assert_eq!(agent.status_args(), ["auth", "list", "--standalone"]);
    assert!(agent.logout_args().is_empty());
}

#[test]
fn opencode_endpoint_trusts_the_install() {
    let mut agent = shell("", "");
    agent.driver = DriverKind::OpenCode;
    agent.login = None;
    agent.login_status = None;
    agent.endpoint = Some(Box::new(crate::settings::EndpointSettings {
        url: "http://llm.lab:8000/v1".to_owned(),
        key_env: Some("LLM_API_KEY".to_owned()),
        models: vec!["qwen3-coder".to_owned()],
        provider: "custom".to_owned(),
    }));
    assert_eq!(
        agent.login_args(),
        [
            "auth",
            "login",
            "opencode",
            "--method",
            "device",
            "--standalone"
        ]
    );
    assert!(agent.status_args().is_empty());
}

#[test]
fn keeps_the_end_of_a_text() {
    assert_eq!(tail("héllo", 4), "llo");
}

#[tokio::test]
async fn an_agent_is_ready_only_when_signed_in() {
    let signed_in = readiness(&shell("true", "echo 'Logged in'")).await;
    assert!(signed_in.ready);
    assert_eq!(signed_in.detail, "Logged in");
    let signed_out = readiness(&shell("true", "echo 'Not logged in'; exit 1")).await;
    assert!(!signed_out.ready);
    assert_eq!(signed_out.detail, "Not logged in");
    let mut opencode = shell("true", "echo 'No authenticated integrations'");
    opencode.driver = DriverKind::OpenCode;
    let opencode_none = readiness(&opencode).await;
    assert!(!opencode_none.ready);
    assert_eq!(opencode_none.detail, "No authenticated integrations");
    missing_cli_is_not_ready().await;
    let no_command = {
        let mut a = shell("true", "true");
        a.login_status = Some(Vec::new());
        a
    };
    let no_check = readiness(&no_command).await;
    assert!(no_check.ready);
    assert_eq!(no_check.detail, "no status command is set");
}

async fn missing_cli_is_not_ready() {
    let mut missing = shell("true", "true");
    missing.command = "/nonexistent/agent".to_owned();
    let not_installed = readiness(&missing).await;
    assert!(!not_installed.ready);
    assert!(
        not_installed.detail.contains("not installed"),
        "{}",
        not_installed.detail
    );
    assert!(
        not_installed.detail.contains("Agents page"),
        "{}",
        not_installed.detail
    );
    // Even with its status check turned off, a missing CLI cannot work.
    missing.login_status = Some(Vec::new());
    assert!(!readiness(&missing).await.ready);
}

#[tokio::test]
async fn a_missing_cli_without_an_install_command_is_installed_by_hand() {
    let mut missing = shell("true", "true");
    missing.command = "/nonexistent/agent".to_owned();
    missing.install = Some(Vec::new());
    let by_hand = readiness(&missing).await;
    assert!(!by_hand.ready);
    assert!(by_hand.detail.contains("by hand"), "{}", by_hand.detail);
}

/// A Claude runtime switched to a cloud back end, with its own `HOME`: the
/// status command is happy, so only the cloud credential check gates it.
fn cloud(dir: &std::path::Path, switch: &str, provider: &str) -> AgentSettings {
    let mut agent = shell("true", &format!("echo 'API provider: {provider}'"));
    agent.driver = DriverKind::Claude;
    agent
        .env
        .insert("HOME".to_owned(), dir.display().to_string());
    // Only `switch` is on, whatever the daemon's environment says.
    crate::testing::off_the_cloud(&mut agent);
    agent.env.insert(switch.to_owned(), "1".to_owned());
    agent
}

#[tokio::test]
async fn vertex_is_ready_only_with_google_credentials() {
    let dir = tempfile::tempdir().unwrap();
    // `claude auth status` prints the provider and exits 0 even with no ADC.
    let mut agent = cloud(dir.path(), "CLAUDE_CODE_USE_VERTEX", "Google Vertex AI");
    // No credentials: the status command is happy but readiness is not.
    let missing = readiness(&agent).await;
    assert!(!missing.ready, "{}", missing.detail);
    assert!(missing.detail.contains("Vertex"), "{}", missing.detail);
    // A credentials file that does not exist is still not ready.
    let creds = dir.path().join("adc.json");
    agent.env.insert(
        "GOOGLE_APPLICATION_CREDENTIALS".to_owned(),
        creds.display().to_string(),
    );
    assert!(!readiness(&agent).await.ready);
    // Once the file is there, the runtime is ready again.
    std::fs::write(&creds, "{}").unwrap();
    let ready = readiness(&agent).await;
    assert!(ready.ready, "{}", ready.detail);
}

#[tokio::test]
async fn vertex_counts_the_well_known_adc_file() {
    let dir = tempfile::tempdir().unwrap();
    let agent = cloud(dir.path(), "CLAUDE_CODE_USE_VERTEX", "Google Vertex AI");
    assert!(!readiness(&agent).await.ready);
    let well_known = dir.path().join(".config/gcloud");
    std::fs::create_dir_all(&well_known).unwrap();
    std::fs::write(
        well_known.join("application_default_credentials.json"),
        "{}",
    )
    .unwrap();
    assert!(readiness(&agent).await.ready);
}

#[tokio::test]
async fn bedrock_is_ready_only_with_aws_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let mut agent = cloud(dir.path(), "CLAUDE_CODE_USE_BEDROCK", "AWS Bedrock");
    assert!(!readiness(&agent).await.ready);
    agent
        .env
        .insert("AWS_ACCESS_KEY_ID".to_owned(), "AKIAEXAMPLE".to_owned());
    // Only half the keys: still not ready.
    assert!(!readiness(&agent).await.ready);
    agent
        .env
        .insert("AWS_SECRET_ACCESS_KEY".to_owned(), "secret".to_owned());
    assert!(readiness(&agent).await.ready);
}

#[tokio::test]
async fn bedrock_profile_must_be_configured() {
    let dir = tempfile::tempdir().unwrap();
    let mut agent = cloud(dir.path(), "CLAUDE_CODE_USE_BEDROCK", "AWS Bedrock");
    // A profile name alone only selects a profile: it does not sign in.
    agent
        .env
        .insert("AWS_PROFILE".to_owned(), "work".to_owned());
    let missing = readiness(&agent).await;
    assert!(!missing.ready, "{}", missing.detail);
    assert!(missing.detail.contains("work"), "{}", missing.detail);
    // A credentials file without that profile's section is still not enough.
    let aws = dir.path().join(".aws");
    std::fs::create_dir_all(&aws).unwrap();
    std::fs::write(
        aws.join("credentials"),
        "[default]\naws_access_key_id = AKIA\n",
    )
    .unwrap();
    assert!(!readiness(&agent).await.ready);
    // The profile's own section, in the config file as `[profile work]`, signs
    // it in.
    std::fs::write(aws.join("config"), "[profile work]\nregion = us-east-1\n").unwrap();
    let ready = readiness(&agent).await;
    assert!(ready.ready, "{}", ready.detail);
}

#[tokio::test]
async fn bedrock_file_override_replaces_the_default() {
    let dir = tempfile::tempdir().unwrap();
    let mut agent = cloud(dir.path(), "CLAUDE_CODE_USE_BEDROCK", "AWS Bedrock");
    // The default file exists, but the override points somewhere else.
    let aws = dir.path().join(".aws");
    std::fs::create_dir_all(&aws).unwrap();
    std::fs::write(
        aws.join("credentials"),
        "[default]\naws_access_key_id = AKIA\n",
    )
    .unwrap();
    let elsewhere = dir.path().join("creds");
    agent.env.insert(
        "AWS_SHARED_CREDENTIALS_FILE".to_owned(),
        elsewhere.display().to_string(),
    );
    // The default must not stand in for the missing override.
    assert!(!readiness(&agent).await.ready);
    // The override itself signs it in.
    std::fs::write(&elsewhere, "[default]\naws_access_key_id = AKIA\n").unwrap();
    assert!(readiness(&agent).await.ready);
}

#[tokio::test]
async fn a_cloud_switch_does_not_gate_another_driver() {
    let dir = tempfile::tempdir().unwrap();
    // Codex does not read the Claude cloud switch, so it stays ready on its own
    // status even with the switch on and no Google credentials in place.
    let mut agent = shell("true", "echo 'Logged in'");
    agent
        .env
        .insert("HOME".to_owned(), dir.path().display().to_string());
    agent
        .env
        .insert("CLAUDE_CODE_USE_VERTEX".to_owned(), "1".to_owned());
    let codex = readiness(&agent).await;
    assert!(codex.ready, "{}", codex.detail);
    assert!(codex.cloud_fingerprint.is_none());
    // The same switch gates a Claude runtime with no credentials.
    agent.driver = DriverKind::Claude;
    let claude = readiness(&agent).await;
    assert!(!claude.ready, "{}", claude.detail);
    assert!(claude.cloud_fingerprint.is_some());
}

#[test]
fn spots_credential_errors_in_turn_output() {
    assert!(auth_failure("the build failed: tests do not pass").is_none());
    let vertex = auth_failure(
        "API Error: Could not load the default credentials. Browse to \
         https://cloud.google.com/docs/authentication/getting-started for more information.",
    )
    .expect("a Vertex credential error is spotted");
    assert!(
        vertex.contains("Could not load the default credentials"),
        "{vertex}"
    );
    assert!(auth_failure("token response: invalid_grant").is_some());
    assert!(auth_failure("Unable to locate credentials").is_some());
    assert!(
        auth_failure("ExpiredToken: The security token included in the request is expired")
            .is_some()
    );
}

#[tokio::test]
async fn sign_ins_report_only_changes() {
    let sign_ins = SignIns::default();
    let found = |ready| Readiness {
        ready,
        detail: String::new(),
        checked_at: String::new(),
        cloud_fingerprint: None,
    };
    assert!(sign_ins.ready("codex"));
    assert!(!sign_ins.record("codex", "default:codex", found(true)));
    assert!(sign_ins.record("codex", "default:codex", found(false)));
    assert!(!sign_ins.record("codex", "default:codex", found(false)));
    assert!(!sign_ins.ready("codex"));
    assert!(sign_ins.record("codex", "default:codex", found(true)));
    assert!(sign_ins.record("claude", "default:claude", found(false)));
    assert_eq!(sign_ins.all().len(), 2);
}

#[tokio::test]
async fn a_rejected_agent_stays_not_ready_until_the_credentials_change() {
    let sign_ins = SignIns::default();
    let ready = |fingerprint: &str| Readiness {
        ready: true,
        detail: "signed in to Vertex AI".to_owned(),
        checked_at: String::new(),
        cloud_fingerprint: Some(fingerprint.to_owned()),
    };
    // A turn caught the credentials being rejected mid-run.
    sign_ins.reject(
        "claude",
        "default:claude",
        "credentials rejected".to_owned(),
        Some("fp1".to_owned()),
    );
    assert!(!sign_ins.ready("claude"));
    // A readiness check whose cheap presence probe is happy, with the same
    // credential material, must not flip it back to ready: no change reported,
    // and it is still not ready. This is the scheduler re-check after the run.
    assert!(!sign_ins.record("claude", "default:claude", ready("fp1")));
    assert!(!sign_ins.ready("claude"));
    assert_eq!(sign_ins.all()["claude"].detail, "credentials rejected");
    // New credential material is evidence of recovery: ready again, reported.
    assert!(sign_ins.record("claude", "default:claude", ready("fp2")));
    assert!(sign_ins.ready("claude"));
}

#[test]
fn a_rejection_holds_for_every_agent_on_the_login() {
    let sign_ins = SignIns::default();
    let found = |fingerprint: Option<&str>| Readiness {
        ready: true,
        detail: "signed in".to_owned(),
        checked_at: String::new(),
        cloud_fingerprint: fingerprint.map(str::to_owned),
    };
    let detail = "credentials rejected".to_owned();
    sign_ins.reject(
        "profile:claude",
        "default:claude",
        detail.clone(),
        Some("fp1".to_owned()),
    );
    assert!(sign_ins.rejected("default:claude", &found(Some("fp1"))));
    assert!(!sign_ins.rejected("default:other", &found(Some("fp1"))));
    assert!(!sign_ins.rejected("default:claude", &found(Some("fp2"))));
    // Not on a cloud back end: a new sign-in would not show, so it does not hold.
    sign_ins.reject("profile:codex", "default:codex", detail, None);
    assert!(!sign_ins.rejected("default:codex", &found(None)));
    assert!(sign_ins.rejected_unseen("default:codex"));
    assert!(!sign_ins.rejected_unseen("default:claude"));
}

#[test]
fn a_check_of_another_login_leaves_a_rejection() {
    let sign_ins = SignIns::default();
    let found = |fingerprint: &str| Readiness {
        ready: true,
        detail: "signed in".to_owned(),
        checked_at: String::new(),
        cloud_fingerprint: Some(fingerprint.to_owned()),
    };
    let print = Some("fp1".to_owned());
    sign_ins.reject("profile:claude", "work", "rejected".to_owned(), print);
    // The profile moved to another account, with the same credentials file.
    assert!(sign_ins.record("profile:claude", "home", found("fp1")));
    assert!(sign_ins.ready("profile:claude"));
    let kept = sign_ins.rejection("work", &found("fp1"));
    assert_eq!(kept.as_deref(), Some("rejected"));
}

#[tokio::test]
async fn a_failing_status_clears_a_rejection() {
    let sign_ins = SignIns::default();
    sign_ins.reject(
        "claude",
        "default:claude",
        "credentials rejected".to_owned(),
        Some("fp1".to_owned()),
    );
    // The status command now reports not-ready itself; the rejection is no
    // longer what holds the agent back, so a later recovery with the same
    // fingerprint is believed.
    assert!(!sign_ins.record(
        "claude",
        "default:claude",
        Readiness {
            ready: false,
            detail: "not signed in".to_owned(),
            checked_at: String::new(),
            cloud_fingerprint: Some("fp1".to_owned()),
        },
    ));
    assert!(sign_ins.record(
        "claude",
        "default:claude",
        Readiness {
            ready: true,
            detail: "signed in".to_owned(),
            checked_at: String::new(),
            cloud_fingerprint: Some("fp1".to_owned()),
        },
    ));
    assert!(sign_ins.ready("claude"));
}

#[tokio::test]
async fn readiness_hides_email_addresses() {
    let found = readiness(&shell(
        "true",
        "echo 'Email: person@example.com'; echo 'cannot find @openai/codex'; exit 1",
    ))
    .await;
    assert_eq!(
        found.detail,
        "Email: [email hidden]\ncannot find @openai/codex"
    );
}

/// A Claude Code whose `auth status --json` is `json`.
fn claude(dir: &std::path::Path, json: &str) -> AgentSettings {
    let command = dir.join("claude");
    let script =
        format!("#!/bin/sh\nif [ \"$3\" = --json ]; then {json}; else echo 'Logged in'; fi\n");
    crate::testing::write_script(&command, &script);
    let mut agent = shell("", "");
    agent.driver = DriverKind::Claude;
    agent.command = command.display().to_string();
    agent.login_status = None;
    agent
}

#[tokio::test]
async fn tells_as_whom_an_account_is_signed_in() {
    let dir = tempfile::tempdir().unwrap();
    let json = r#"echo '{"authMethod":"claude.ai","email":"person@example.com","orgName":"Example Org","subscriptionType":"team"}'"#;
    let found = account_status(&claude(dir.path(), json)).await;
    assert_eq!(found.identity.email.as_deref(), Some("person@example.com"));
    assert_eq!(found.identity.organization.as_deref(), Some("Example Org"));
    assert_eq!(found.identity.plan.as_deref(), Some("team"));
    // One that cannot say, such as an old version, is only signed in.
    for unreadable in ["echo 'unknown option'; exit 1", "echo Logged in"] {
        let found = account_status(&claude(dir.path(), unreadable)).await;
        assert_eq!(found.signed_in, Some(true));
        assert_eq!(found.identity, Identity::default());
    }
}

#[test]
fn a_new_sign_in_frees_every_agent_on_the_login() {
    let sign_ins = SignIns::default();
    let found = || Readiness {
        ready: true,
        detail: "signed in".to_owned(),
        checked_at: crate::db::now(),
        cloud_fingerprint: None,
    };
    let agents = [("claude", "home"), ("profile:a", "home"), ("codex", "work")];
    for (name, login) in agents {
        sign_ins.reject(name, login, "invalid_grant".to_owned(), None);
        // The check alone shows no new sign-in.
        assert!(!sign_ins.record(name, login, found()));
        assert!(!sign_ins.ready(name));
    }
    sign_ins.signed_in_again("home");
    for (name, login) in agents {
        let freed = login == "home";
        assert_eq!(sign_ins.record(name, login, found()), freed, "{name}");
        assert_eq!(sign_ins.ready(name), freed, "{name}");
    }
}

/// A plain runtime and two cloud ones can share a stored account.
#[test]
fn a_turn_vouches_only_for_the_credentials_it_used() {
    let sign_ins = SignIns::default();
    let found = |print: Option<&str>| Readiness {
        ready: true,
        detail: "signed in".to_owned(),
        checked_at: crate::db::now(),
        cloud_fingerprint: print.map(str::to_owned),
    };
    let agents = [("plain", None), ("a", Some("fp1")), ("b", Some("fp2"))];
    let ready = || {
        agents.map(|(name, print)| {
            sign_ins.record(name, "work", found(print));
            sign_ins.ready(name)
        })
    };
    for (name, print) in agents {
        let print = print.map(str::to_owned);
        sign_ins.reject(name, "work", "invalid_grant".to_owned(), print);
    }
    sign_ins.accepted("home", None);
    assert_eq!(ready(), [false, false, false]);
    sign_ins.accepted("work", None);
    assert_eq!(ready(), [true, false, false]);
    sign_ins.accepted("work", Some("fp1"));
    assert_eq!(ready(), [true, true, false]);
}

#[test]
fn a_late_answer_does_not_replace_a_newer_one() {
    let kept = SignIns::default();
    let answer = |detail: &str| LoginStatus::unknown(detail.to_owned());
    let (slow, fast) = (kept.start_check(), kept.start_check());
    kept.keep_account("work", fast, answer("new"));
    kept.keep_account("work", slow, answer("old"));
    assert_eq!(kept.account("work"), Some(answer("new")));
    // Someone signs out while the CLI is still asked.
    let before = kept.start_check();
    kept.forget_account("work");
    kept.keep_account("work", before, answer("stale"));
    assert_eq!(kept.account("work"), None);
    let after = kept.start_check();
    kept.keep_account("work", after, answer("signed out"));
    assert_eq!(kept.account("work"), Some(answer("signed out")));
}

/// A host named `mac` that runs commands here, or has gone away, or cannot
/// start the command.
#[derive(Debug)]
enum Host {
    Runs,
    Gone,
    NoCommand,
}

#[async_trait::async_trait]
impl Site for Host {
    fn run_watched<'a>(
        &'a self,
        spec: &'a Spec,
        cancel: Option<crate::process::Cancel>,
        on_line: &'a mut (dyn FnMut(&str) -> crate::process::Line + Send),
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<crate::process::Output>> + Send + 'a>,
    > {
        match self {
            Self::Runs => {
                let mut spec = spec.clone();
                if spec.cwd.as_os_str().is_empty() {
                    spec.cwd = std::path::PathBuf::from("/tmp");
                }
                Box::pin(async move { crate::process::run_watched(&spec, cancel, on_line).await })
            }
            Self::Gone => Box::pin(async { Err(HostGone("mac".into()).into()) }),
            Self::NoCommand => Box::pin(async { Err(anyhow::anyhow!("cannot start")) }),
        }
    }
    async fn exists(&self, _: &std::path::Path) -> Result<bool> {
        Ok(true)
    }
    async fn read(&self, _: &std::path::Path) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    async fn write(&self, _: &std::path::Path, _: &[u8], _: u32) -> Result<()> {
        Ok(())
    }
    async fn remove(&self, _: &std::path::Path) -> Result<()> {
        Ok(())
    }
    async fn make_dir(&self, _: &std::path::Path) -> Result<()> {
        Ok(())
    }
    async fn replace_dir(&self, _: &std::path::Path, _: Vec<(String, Vec<u8>)>) -> Result<()> {
        Ok(())
    }
    async fn subdirs(&self, _: &std::path::Path) -> Result<Vec<std::path::PathBuf>> {
        Ok(Vec::new())
    }
    fn host(&self) -> Option<&str> {
        Some("mac")
    }
}

#[tokio::test]
async fn readiness_on_a_host_runs_the_status_command_there() {
    let signed_in = readiness_at(&Host::Runs, &shell("true", "echo 'Logged in'"))
        .await
        .unwrap();
    assert!(signed_in.ready);
    assert_eq!(signed_in.detail, "Logged in");
    let signed_out = readiness_at(&Host::Runs, &shell("true", "echo 'Not logged in'; exit 1"))
        .await
        .unwrap();
    assert!(!signed_out.ready);
    assert_eq!(signed_out.detail, "Not logged in");
}

#[tokio::test]
async fn a_command_that_cannot_start_on_a_host_is_not_installed_there() {
    let found = readiness_at(&Host::NoCommand, &shell("true", "true"))
        .await
        .unwrap();
    assert!(!found.ready);
    assert!(found.detail.contains("not installed on host mac"));
}

#[tokio::test]
async fn a_host_that_went_away_is_an_error_not_a_sign_out() {
    let error = readiness_at(&Host::Gone, &shell("true", "true"))
        .await
        .unwrap_err();
    assert!(error.is::<HostGone>());
}

#[tokio::test]
async fn readiness_on_the_daemons_machine_is_unchanged() {
    let found = readiness_at(&LocalSite, &shell("true", "echo 'Logged in'"))
        .await
        .unwrap();
    assert!(found.ready);
}
