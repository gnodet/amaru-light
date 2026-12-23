use super::*;
use crate::mcp::{McpLaunch, McpServerSpec, McpTransport};
use std::collections::BTreeMap;

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn stdio(key: &str, env: &[(&str, &str)]) -> McpLaunch {
    McpLaunch {
        key: key.into(),
        spec: McpServerSpec {
            name: key.into(),
            command: "npx".into(),
            args: vec!["-y".into(), "@playwright/mcp".into()],
            env: map(env),
            ..McpServerSpec::default()
        },
    }
}

fn http(key: &str, headers: &[(&str, &str)]) -> McpLaunch {
    McpLaunch {
        key: key.into(),
        spec: McpServerSpec {
            name: key.into(),
            transport: McpTransport::Http,
            url: "https://mcp.example.test/mcp".into(),
            headers: map(headers),
            ..McpServerSpec::default()
        },
    }
}

#[test]
fn claude_gets_a_file_with_references_and_strict_config() {
    let out = claude(
        &[
            stdio("playwright", &[("DEBUG", "1")]),
            http("github", &[("Authorization", "Bearer ${GH_TOKEN}")]),
        ],
        true,
    );
    assert_eq!(
        out.args,
        ["--mcp-config", CLAUDE_FILE, "--strict-mcp-config"]
    );
    let (path, content) = &out.files[0];
    assert_eq!(path, CLAUDE_FILE);
    let config: Value = serde_json::from_str(content).unwrap();
    let github = &config["mcpServers"]["github"];
    assert_eq!(github["type"], "http");
    assert_eq!(github["headers"]["Authorization"], "Bearer ${GH_TOKEN}");
    assert_eq!(
        config["mcpServers"]["playwright"]["args"][1],
        "@playwright/mcp"
    );
    assert!(out.env.is_empty() && out.skipped.is_empty());
}

#[test]
fn claude_with_no_servers_still_leaves_out_the_users_own() {
    let out = claude(&[], true);
    assert!(out.args.contains(&"--strict-mcp-config".to_owned()));
    assert_eq!(out.files[0].1, r#"{"mcpServers":{}}"#);
}

#[test]
fn opencode_gets_its_env_reference_syntax() {
    let out = opencode(&[
        stdio("playwright", &[("TOKEN", "${GH_TOKEN}")]),
        http("context7", &[("CONTEXT7_API_KEY", "${CONTEXT7_API_KEY}")]),
    ]);
    let config: Value = serde_json::from_str(&out.env["OPENCODE_CONFIG_CONTENT"]).unwrap();
    let servers = &config["mcp"]["servers"];
    assert_eq!(servers["playwright"]["type"], "local");
    assert_eq!(
        servers["playwright"]["command"],
        json!(["npx", "-y", "@playwright/mcp"])
    );
    assert_eq!(
        servers["playwright"]["environment"]["TOKEN"],
        "{env:GH_TOKEN}"
    );
    assert_eq!(servers["context7"]["type"], "remote");
    assert_eq!(
        servers["context7"]["headers"]["CONTEXT7_API_KEY"],
        "{env:CONTEXT7_API_KEY}"
    );
    assert!(out.args.is_empty());
}

#[test]
fn codex_takes_one_table_per_server() {
    let out = codex(&[stdio("playwright", &[("DEBUG", "1")])]);
    assert_eq!(
        out.args,
        [
            "-c",
            r#"mcp_servers.playwright={"command" = "npx", "args" = ["-y", "@playwright/mcp"], "env" = {"DEBUG" = "1"}}"#
        ]
    );
}

#[test]
fn codex_reads_header_secrets_by_name() {
    let out = codex(&[http(
        "github",
        &[
            ("Authorization", "Bearer ${GH_TOKEN}"),
            ("X-Key", "${CONTEXT7_API_KEY}"),
            ("X-Plain", "yes"),
        ],
    )]);
    let table = &out.args[1];
    assert!(
        table.contains(r#""bearer_token_env_var" = "GH_TOKEN""#),
        "{table}"
    );
    assert!(table.contains(r#""env_http_headers" = {"X-Key" = "CONTEXT7_API_KEY"}"#));
    assert!(table.contains(r#""http_headers" = {"X-Plain" = "yes"}"#));
    assert!(!table.contains("${"));
}

#[test]
fn codex_skips_a_header_that_mixes_text_and_a_secret() {
    let out = codex(&[http("x", &[("X-Key", "token=${GH_TOKEN}")])]);
    assert!(out.args.is_empty());
    assert_eq!(out.skipped[0].0, "x");
}

#[test]
fn codex_passes_env_secrets_through_its_own_environment() {
    let lookup = |n: &str| (n == "GH_TOKEN").then(|| "s3cret".to_owned());
    let out = codex_with(&[stdio("p", &[("API_TOKEN", "${GH_TOKEN}")])], &lookup);
    assert_eq!(out.env["API_TOKEN"], "s3cret");
    assert!(out.args[1].contains(r#""env_vars" = ["API_TOKEN"]"#));
    assert!(!out.args[1].contains("s3cret"));
    let missing = codex_with(&[stdio("p", &[("API_TOKEN", "${OTHER}")])], &lookup);
    assert_eq!(missing.skipped[0].0, "p");
}

#[test]
fn unsupported_skips_every_server() {
    let out = unsupported(&[stdio("a", &[]), http("b", &[])], "no");
    assert_eq!(out.skipped.len(), 2);
    assert!(out.args.is_empty() && out.files.is_empty());
}

#[test]
fn bob_keeps_the_gateway_in_its_own_settings_with_env_references() {
    let gateway = McpSet {
        launches: vec![http("wanaku", &[("X-Team", "${TEAM}"), ("X-Plain", "a")])],
        exclusive: true,
        gateway: true,
    };
    let out = bob(&gateway);
    assert!(out.args.is_empty() && out.files.is_empty() && out.skipped.is_empty());
    assert_eq!(
        out.home_files,
        [(
            ".bob/settings/mcp.json".to_owned(),
            serde_json::json!({ "mcpServers": { "wanaku": {
                "url": "https://mcp.example.test/mcp",
                "headers": { "X-Plain": "a", "X-Team": "${env:TEAM}" },
            } } }),
        )]
    );
}

#[test]
fn bob_takes_no_other_servers() {
    let profile = McpSet {
        launches: vec![http("docs", &[]), stdio("playwright", &[])],
        exclusive: true,
        gateway: false,
    };
    let out = bob(&profile);
    assert!(out.home_files.is_empty());
    let keys: Vec<&str> = out.skipped.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["docs", "playwright"]);
    assert!(out.skipped[0].1.contains("only the Wanaku gateway"));
}
