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
    let view = logins.start("codex", &agent, None).await.unwrap();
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
        .start("codex", &agent, Some(" sk-secret-123 "))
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
    assert!(logins.start("codex", &agent, Some("k")).await.is_err());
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
        .start("codex", &agent, Some("sk-echoed-456"))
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
        .start("codex", &shell("sleep 30 & sleep 30", "true"), None)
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
    let opencode_none = status(&shell("true", "echo 'No authenticated integrations'")).await;
    assert_eq!(opencode_none.signed_in, Some(false));
    assert_eq!(opencode_none.detail, "No authenticated integrations");
    let mut missing = shell("true", "true");
    missing.command = "/nonexistent/agent".to_owned();
    assert_eq!(status(&missing).await.signed_in, None);
    assert!(Logins::default().start("x", &missing, None).await.is_err());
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
fn cleans_terminal_output() {
    let raw = "\u{1b}[1;32mOpen\u{1b}[0m \u{1b}]8;;https://x\u{7}link\u{1b}]8;;\u{1b}\\ now\r\nspin\rdone";
    assert_eq!(clean(raw), "Open link now\nspin\ndone");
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
    let opencode_none = readiness(&shell("true", "echo 'No authenticated integrations'")).await;
    assert!(!opencode_none.ready);
    assert_eq!(opencode_none.detail, "No authenticated integrations");
    let mut missing = shell("true", "true");
    missing.command = "/nonexistent/agent".to_owned();
    let not_installed = readiness(&missing).await;
    assert!(!not_installed.ready);
    assert!(
        not_installed.detail.contains("not installed"),
        "{}",
        not_installed.detail
    );
    // Even with its status check turned off, a missing CLI cannot work.
    missing.login_status = Some(Vec::new());
    assert!(!readiness(&missing).await.ready);
    let no_command = {
        let mut a = shell("true", "true");
        a.login_status = Some(Vec::new());
        a
    };
    let no_check = readiness(&no_command).await;
    assert!(no_check.ready);
    assert_eq!(no_check.detail, "no status command is set");
}

#[tokio::test]
async fn vertex_is_ready_only_with_google_credentials() {
    let dir = tempfile::tempdir().unwrap();
    // `claude auth status` prints the provider and exits 0 even with no ADC.
    let mut agent = shell("true", "echo 'API provider: Google Vertex AI'");
    agent
        .env
        .insert("HOME".to_owned(), dir.path().display().to_string());
    agent
        .env
        .insert("CLAUDE_CODE_USE_VERTEX".to_owned(), "1".to_owned());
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
    // The well-known ADC file counts too.
    agent.env.remove("GOOGLE_APPLICATION_CREDENTIALS");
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
    let mut agent = shell("true", "echo 'API provider: AWS Bedrock'");
    agent
        .env
        .insert("HOME".to_owned(), dir.path().display().to_string());
    agent
        .env
        .insert("CLAUDE_CODE_USE_BEDROCK".to_owned(), "1".to_owned());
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
    };
    assert!(sign_ins.ready("codex"));
    assert!(!sign_ins.record("codex", found(true)));
    assert!(sign_ins.record("codex", found(false)));
    assert!(!sign_ins.record("codex", found(false)));
    assert!(!sign_ins.ready("codex"));
    assert!(sign_ins.record("codex", found(true)));
    assert!(sign_ins.record("claude", found(false)));
    assert_eq!(sign_ins.all().len(), 2);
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
        on_line: &'a mut (dyn FnMut(&str) -> bool + Send),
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
