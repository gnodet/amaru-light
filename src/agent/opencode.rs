//! OpenCode: `opencode run --standalone --format json`, resumed with
//! `--session <id>`.
//!
//! `--standalone` runs a private server for the turn. Without it the CLI
//! attaches to the user's shared background service, which ignores the
//! turn's environment: the agent's `env` and `OPENCODE_CONFIG_DIR`, where
//! Amaru installs the instructions.
//!
//! Every event carries the session id, so the driver reports it on the first
//! event of a new session. A turn can contain several steps (one per model
//! call around a tool); each `step_finish` reports that step's cost, which
//! the driver sums for the turn.
//!
//! A runtime's `endpoint` becomes an OpenAI-compatible provider in
//! `OPENCODE_CONFIG_CONTENT`, which OpenCode merges over its own
//! configuration. The key stays a `{env:NAME}` reference that OpenCode fills
//! in from its environment, so the configuration never holds it.

use super::{AgentEvent, Cli, Driver, Instructions, Turn, TurnResult};
use crate::mcp::{McpArgs, McpSet};
use crate::settings::{AgentSettings, EndpointSettings};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The variable that holds configuration OpenCode merges over its own.
pub(super) const CONFIG: &str = "OPENCODE_CONFIG_CONTENT";

/// The AI SDK package OpenCode talks to an OpenAI-compatible API with.
const OPENAI_COMPATIBLE: &str = "aisdk:@ai-sdk/openai-compatible";

pub struct OpenCode;

pub(super) const CLI: Cli = Cli {
    name: "opencode",
    vendor: "OpenCode",
    package: "@opencode/cli",
    notice: None,
    // OpenCode v2 requires an integration target and method in
    // non-interactive mode; "opencode" is its own provider and the device
    // flow prints a code/URL and waits, which the web page can show.
    // `--standalone` avoids the shared background service so each account
    // HOME can sign in independently.
    login: &[
        "auth",
        "login",
        "opencode",
        "--method",
        "device",
        "--standalone",
    ],
    // OpenCode stores credentials from its own sign-in flow.
    key_login: &[],
    // Exits 0 even with no credentials: only its output tells.
    status: &["auth", "list", "--standalone"],
    signed_out: Some("no authenticated integrations"),
    // Signing out needs an interactive choice of credential.
    logout: &[],
    // Its credentials and config sit under ~/.local and ~/.config.
    account_variable: "HOME",
    // OpenCode reads user-wide rules from AGENTS.md in its config
    // directory, which OPENCODE_CONFIG_DIR can move.
    instructions: Instructions {
        variable: Some("OPENCODE_CONFIG_DIR"),
        dir: ".config/opencode",
        file: "AGENTS.md",
    },
    reasoning_effort: false,
    endpoint: true,
    cloud: &[],
    identity: None,
    driver: || Box::new(OpenCode),
};

/// The provider an endpoint stands for, as OpenCode's `providers` entry.
fn provider(endpoint: &EndpointSettings) -> Value {
    let mut settings = Map::new();
    settings.insert("baseURL".into(), endpoint.url.clone().into());
    if let Some(name) = &endpoint.key_env {
        settings.insert("apiKey".into(), format!("{{env:{name}}}").into());
    }
    let models: Map<String, Value> = endpoint
        .models
        .iter()
        .map(|m| (m.clone(), json!({})))
        .collect();
    json!({
        "providers": {
            endpoint.provider.clone(): {
                "package": OPENAI_COMPATIBLE,
                "settings": settings,
                "models": models,
            }
        }
    })
}

/// Report the session once, on the first event that names it.
fn session(message: &Value, result: &mut TurnResult) -> Option<AgentEvent> {
    let id = message["sessionID"].as_str()?;
    if result.session_id.as_deref() == Some(id) {
        return None;
    }
    result.session_id = Some(id.to_owned());
    Some(AgentEvent::Session(id.to_owned()))
}

fn finish(part: &Value, result: &mut TurnResult) -> Option<AgentEvent> {
    if let Some(cost) = part["cost"].as_f64() {
        result.cost_usd = Some(result.cost_usd.unwrap_or(0.0) + cost);
    }
    result.turns = Some(result.turns.unwrap_or(0) + 1);
    if part["reason"].as_str() == Some("error") {
        result.is_error = true;
    }
    // A step ends after every model call, including the ones that only ask
    // for a tool. Only a step that stopped on its own ends the turn.
    (part["reason"].as_str() == Some("stop")).then_some(AgentEvent::Finished)
}

fn text_event(message: &Value, result: &mut TurnResult) -> Option<AgentEvent> {
    let text = message["part"]["text"].as_str()?.to_owned();
    result.text.clone_from(&text);
    Some(AgentEvent::Text(text))
}

fn retry(message: &Value, result: &mut TurnResult) -> AgentEvent {
    let text = message["error"]["message"]
        .as_str()
        .unwrap_or("the agent is retrying")
        .to_owned();
    result.retry = Some(text.clone());
    AgentEvent::Retry(text)
}

/// A provider or process failure inside the session. The process exits
/// non-zero too, but the message is what explains it.
fn fail(message: &Value, result: &mut TurnResult) {
    result.is_error = true;
    let error = &message["error"];
    let text = error["message"]
        .as_str()
        .or_else(|| error["type"].as_str())
        .unwrap_or("the agent reported an error");
    result.text = text.to_owned();
}

impl Driver for OpenCode {
    fn args(&self, turn: &Turn<'_>, settings: &AgentSettings) -> Vec<String> {
        let mut args: Vec<String> = ["run", "--standalone", "--format", "json"]
            .map(String::from)
            .into();
        if let Some(model) = &settings.model {
            args.extend(["--model".into(), model.clone()]);
        }
        if let Some(session) = turn.session {
            args.extend(["--session".into(), session.to_owned()]);
        }
        args.extend(super::mcp_args(self, turn));
        args.extend(settings.args.iter().cloned());
        // OpenCode has no reasoning-effort flag (effort is a per-model, per-
        // provider setting in its own config), so `settings.reasoning_effort`
        // is left unused here; the API reports it as having no effect.
        args
    }

    fn env(&self, settings: &AgentSettings) -> BTreeMap<String, String> {
        settings
            .endpoint
            .iter()
            .map(|e| (CONFIG.to_owned(), provider(e).to_string()))
            .collect()
    }

    fn config_variable(&self) -> Option<&'static str> {
        Some(CONFIG)
    }

    fn mcp(&self, set: &McpSet) -> McpArgs {
        super::mcp::opencode(&set.launches)
    }

    fn parse(&self, line: &str, result: &mut TurnResult) -> Vec<AgentEvent> {
        let Some(message) = serde_json::from_str::<Value>(line).ok() else {
            return vec![];
        };
        let Some(kind) = message["type"].as_str() else {
            return vec![];
        };
        match kind {
            "step_start" => session(&message, result).into_iter().collect(),
            "text" => text_event(&message, result).into_iter().collect(),
            "tool_use" => message["part"]["tool"]
                .as_str()
                .map(|tool| AgentEvent::Tool {
                    name: tool.to_owned(),
                    input: String::new(),
                    id: None,
                })
                .into_iter()
                .collect(),
            // The CLI is retrying a provider call, for example after the
            // connection dropped. Not progress; Amaru logs the first one and
            // keeps the turn's idle timer running.
            "retry" => vec![retry(&message, result)],
            "step_finish" => finish(&message["part"], result).into_iter().collect(),
            "error" => {
                fail(&message, result);
                vec![]
            }
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> AgentSettings {
        // Lowercase `opencode`, as the CLI is named, not `open_code`.
        serde_yaml::from_str(
            "driver: opencode\ncommand: opencode\nargs: [--auto]\nmodel: opencode/big-pickle\n",
        )
        .unwrap()
    }

    #[test]
    fn builds_new_and_resumed_turns() {
        let new = OpenCode.args(
            &Turn {
                prompt: "x",
                session: None,
                mcp: None,
            },
            &settings(),
        );
        assert_eq!(new[..4], ["run", "--standalone", "--format", "json"]);
        assert!(
            new.windows(2)
                .any(|w| w == ["--model", "opencode/big-pickle"])
        );
        assert!(!new.contains(&"--session".to_owned()));
        assert_eq!(new.last().map(String::as_str), Some("--auto"));

        let resumed = OpenCode.args(
            &Turn {
                prompt: "x",
                session: Some("ses_1"),
                mcp: None,
            },
            &settings(),
        );
        assert!(resumed.windows(2).any(|w| w == ["--session", "ses_1"]));
    }

    #[test]
    fn ignores_the_reasoning_effort() {
        // OpenCode has no reasoning-effort flag; the arguments are unchanged.
        let turn = Turn {
            prompt: "x",
            session: None,
            mcp: None,
        };
        let plain = OpenCode.args(&turn, &settings());
        let mut s = settings();
        s.reasoning_effort = Some(crate::settings::ReasoningEffort::Max);
        assert_eq!(OpenCode.args(&turn, &s), plain);
    }

    fn parse_lines(lines: &[&str]) -> (Vec<AgentEvent>, TurnResult) {
        let mut result = TurnResult::default();
        let events = lines
            .iter()
            .flat_map(|l| OpenCode.parse(l, &mut result))
            .collect();
        (events, result)
    }

    #[test]
    fn parses_the_stream() {
        let (events, result) = parse_lines(&[
            r#"{"type":"step_start","sessionID":"ses_1","part":{"type":"step-start"}}"#,
            r#"{"type":"text","sessionID":"ses_1","part":{"type":"text","text":"Let me look."}}"#,
            r#"{"type":"tool_use","sessionID":"ses_1","part":{"type":"tool","tool":"shell"}}"#,
            r#"{"type":"step_finish","sessionID":"ses_1","part":{"type":"step-finish","reason":"tool-calls","cost":0.25}}"#,
            r#"not json"#,
            r#"{"type":"text","sessionID":"ses_1","part":{"type":"text","text":"Done."}}"#,
            r#"{"type":"step_finish","sessionID":"ses_1","part":{"type":"step-finish","reason":"stop","cost":0.5}}"#,
        ]);
        let tool = AgentEvent::Tool {
            name: "shell".into(),
            input: String::new(),
            id: None,
        };
        assert_eq!(
            events,
            [
                AgentEvent::Session("ses_1".into()),
                AgentEvent::Text("Let me look.".into()),
                tool,
                AgentEvent::Text("Done.".into()),
                AgentEvent::Finished,
            ]
        );
        assert_eq!(result.session_id.as_deref(), Some("ses_1"));
        assert_eq!(result.cost_usd, Some(0.75));
        assert_eq!(result.turns, Some(2));
    }

    #[test]
    fn an_error_event_fails_the_turn() {
        let mut result = TurnResult {
            session_id: Some("ses_2".into()),
            ..TurnResult::default()
        };
        let line = r#"{"type":"error","sessionID":"ses_2","error":{"type":"provider.no-route","message":"Model unavailable: nope/none"}}"#;
        assert!(OpenCode.parse(line, &mut result).is_empty());
        assert!(result.is_error);
        assert_eq!(result.text, "Model unavailable: nope/none");
        assert_eq!(result.session_id.as_deref(), Some("ses_2"));
    }

    #[test]
    fn a_retry_event_is_reported_but_not_an_error() {
        let mut result = TurnResult::default();
        let line = r#"{"type":"retry","sessionID":"ses_4","attempt":2,"error":{"type":"provider.transport","message":"ECONNREFUSED"}}"#;
        assert_eq!(
            OpenCode.parse(line, &mut result),
            vec![AgentEvent::Retry("ECONNREFUSED".into())]
        );
        assert_eq!(result.retry.as_deref(), Some("ECONNREFUSED"));
        assert!(!result.is_error);
    }

    fn endpoint_settings() -> AgentSettings {
        serde_yaml::from_str(
            "driver: opencode\ncommand: opencode\nendpoint:\n  url: https://llm.example.com/v1\n  key_env: LLM_API_KEY\n  models: [qwen3-coder, llama-4]\n",
        )
        .unwrap()
    }

    #[test]
    fn an_endpoint_becomes_a_provider_with_a_key_reference() {
        let env = OpenCode.env(&endpoint_settings());
        let config: Value = serde_json::from_str(&env[CONFIG]).unwrap();
        let custom = &config["providers"]["custom"];
        assert_eq!(custom["package"], "aisdk:@ai-sdk/openai-compatible");
        assert_eq!(custom["settings"]["baseURL"], "https://llm.example.com/v1");
        // OpenCode fills the key in from its environment: never inlined.
        assert_eq!(custom["settings"]["apiKey"], "{env:LLM_API_KEY}");
        assert_eq!(
            custom["models"],
            json!({ "qwen3-coder": {}, "llama-4": {} })
        );
    }

    #[test]
    fn an_endpoint_without_a_key_sends_none() {
        let mut settings = endpoint_settings();
        let endpoint = settings.endpoint.as_mut().unwrap();
        endpoint.key_env = None;
        endpoint.provider = "local".into();
        let config: Value = serde_json::from_str(&OpenCode.env(&settings)[CONFIG]).unwrap();
        let local = &config["providers"]["local"];
        assert_eq!(
            local["settings"],
            json!({ "baseURL": "https://llm.example.com/v1" })
        );
    }

    #[test]
    fn no_endpoint_sets_no_configuration() {
        assert!(OpenCode.env(&settings()).is_empty());
    }

    #[test]
    fn resuming_does_not_report_the_session_again() {
        let mut result = TurnResult {
            session_id: Some("ses_3".into()),
            ..TurnResult::default()
        };
        let line = r#"{"type":"step_start","sessionID":"ses_3","part":{"type":"step-start"}}"#;
        assert!(OpenCode.parse(line, &mut result).is_empty());
    }
}
