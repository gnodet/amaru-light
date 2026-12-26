use super::*;
use crate::settings::DriverKind;
use std::{collections::BTreeMap, path::Path};

const ID_TOKEN_SIG: &str = "c2lnbmF0dXJlLXNlY3JldA";
const ACCESS_TOKEN: &str = "access-token-secret-0123";
const REFRESH_TOKEN: &str = "refresh-token-secret-4567";
const API_KEY: &str = "sk-test-1234567890wxyz";

fn agent(driver: DriverKind, command: &str, env: BTreeMap<String, String>) -> AgentSettings {
    let mut agent = AgentSettings::bare(driver, command);
    agent.env = env;
    agent
}

fn encode(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

fn jwt(claims: &Value) -> String {
    let header = encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let payload = encode(claims.to_string().as_bytes());
    format!("{header}.{payload}.{ID_TOKEN_SIG}")
}

fn codex_home(dir: &Path, auth: &Value) -> AgentSettings {
    std::fs::write(dir.join("auth.json"), auth.to_string()).unwrap();
    let env = [("CODEX_HOME".to_owned(), dir.display().to_string())].into();
    agent(DriverKind::Codex, "codex", env)
}

fn assert_no_secret(identity: &Identity, token: &str) {
    let text = serde_json::to_string(identity).unwrap() + &format!("{identity:?}");
    for secret in [token, ACCESS_TOKEN, REFRESH_TOKEN, API_KEY, ID_TOKEN_SIG] {
        assert!(!text.contains(secret), "{secret} leaked in {text}");
    }
}

#[test]
fn decodes_base64url() {
    for text in [
        "",
        "a",
        "ab",
        "abc",
        "abcd",
        "person@example.com",
        "\u{ff}\u{fe}?>",
    ] {
        assert_eq!(
            base64url(&encode(text.as_bytes())).unwrap(),
            text.as_bytes()
        );
    }
    assert_eq!(base64url("aGk=").unwrap(), b"hi");
    assert!(base64url("not base64!").is_none());
}

#[tokio::test]
async fn reads_identity_from_status_json() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("claude");
    let json = r#"{"loggedIn":true,"email":" person@example.com ","orgName":"Example Org","subscriptionType":"team","accessToken":"access-token-secret-0123"}"#;
    std::fs::write(
        &script,
        format!("#!/bin/sh\n[ \"$*\" = 'auth status --json' ] || exit 3\necho '{json}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let agent = agent(
        DriverKind::Claude,
        &script.display().to_string(),
        BTreeMap::new(),
    );

    let found = identity(&agent).await.unwrap();

    assert_eq!(found.email.as_deref(), Some("person@example.com"));
    assert_eq!(found.organization.as_deref(), Some("Example Org"));
    assert_eq!(found.plan.as_deref(), Some("team"));
    assert_eq!(found.key_hint, None);
    assert_no_secret(&found, ACCESS_TOKEN);
}

#[tokio::test]
async fn status_json_that_fails_or_is_not_json_says_nothing() {
    let dir = tempfile::tempdir().unwrap();
    for body in [
        "exit 1",
        "echo 'not json'",
        "echo '{\"email\":\"no-at-sign\"}'",
    ] {
        let script = dir.path().join("claude");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let agent = agent(
            DriverKind::Claude,
            &script.display().to_string(),
            BTreeMap::new(),
        );
        assert_eq!(identity(&agent).await, None, "{body}");
    }
}

#[tokio::test]
async fn reads_identity_from_codex_auth_file() {
    let dir = tempfile::tempdir().unwrap();
    let token = jwt(&serde_json::json!({
        "email": "person@example.com",
        "https://api.openai.com/auth": { "chatgpt_plan_type": "plus", "chatgpt_account_id": "acc" },
    }));
    let agent = codex_home(
        dir.path(),
        &serde_json::json!({
            "OPENAI_API_KEY": null,
            "tokens": { "id_token": token, "access_token": ACCESS_TOKEN, "refresh_token": REFRESH_TOKEN },
        }),
    );

    let found = identity(&agent).await.unwrap();

    assert_eq!(found.email.as_deref(), Some("person@example.com"));
    assert_eq!(found.plan.as_deref(), Some("plus"));
    assert_eq!(found.organization, None);
    assert_no_secret(&found, &token);
}

#[tokio::test]
async fn api_key_shows_only_last_four() {
    let dir = tempfile::tempdir().unwrap();
    let agent = codex_home(
        dir.path(),
        &serde_json::json!({ "OPENAI_API_KEY": API_KEY }),
    );

    let found = identity(&agent).await.unwrap();

    assert_eq!(found.key_hint.as_deref(), Some("wxyz"));
    assert_eq!(found.email, None);
    assert_no_secret(&found, API_KEY);
}

#[tokio::test]
async fn unreadable_identity_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    std::fs::create_dir(&missing).unwrap();
    let env = [("CODEX_HOME".to_owned(), missing.display().to_string())].into();
    assert_eq!(
        identity(&agent(DriverKind::Codex, "codex", env)).await,
        None
    );

    for auth in [
        serde_json::json!({ "tokens": { "id_token": "not-a-jwt" } }),
        serde_json::json!({ "tokens": { "id_token": "a.!!!.c" } }),
        serde_json::json!({ "OPENAI_API_KEY": "short" }),
        serde_json::json!([]),
    ] {
        assert_eq!(
            identity(&codex_home(dir.path(), &auth)).await,
            None,
            "{auth}"
        );
    }
    std::fs::write(dir.path().join("auth.json"), "{ not json").unwrap();
    let env = [("CODEX_HOME".to_owned(), dir.path().display().to_string())].into();
    assert_eq!(
        identity(&agent(DriverKind::Codex, "codex", env)).await,
        None
    );
}

#[tokio::test]
async fn a_cli_that_does_not_tell_has_no_identity() {
    for driver in [DriverKind::Bob, DriverKind::OpenCode] {
        assert_eq!(
            identity(&agent(driver, "true", BTreeMap::new())).await,
            None
        );
    }
}

#[test]
fn long_fields_are_capped() {
    let json = serde_json::json!({ "plan": "x".repeat(500) });
    assert_eq!(field(&json, "/plan").unwrap().chars().count(), MAX_FIELD);
    assert_eq!(field(&serde_json::json!({ "plan": "  " }), "/plan"), None);
}

#[tokio::test]
async fn signed_out_has_no_identity() {
    let dir = tempfile::tempdir().unwrap();
    let mut agent = codex_home(
        dir.path(),
        &serde_json::json!({ "OPENAI_API_KEY": API_KEY }),
    );
    agent.command = "sh".to_owned();
    for (status, signed_in, hint) in [("exit 0", true, Some("wxyz")), ("exit 1", false, None)] {
        agent.login_status = Some(vec!["-c".to_owned(), status.to_owned()]);
        let found = crate::login::status_with_identity(&agent).await;
        assert_eq!(found.signed_in, Some(signed_in));
        let got = found.identity.and_then(|i| i.key_hint);
        assert_eq!(got.as_deref(), hint, "{status}");
    }
    // The scheduler's status never reads it.
    agent.login_status = Some(vec!["-c".to_owned(), "exit 0".to_owned()]);
    assert_eq!(crate::login::status(&agent).await.identity, None);
}
