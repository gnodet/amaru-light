//! Codex: `codex exec --json`, resumed with `codex exec resume <id>`.

use super::{AgentEvent, Cli, Driver, IdentitySource, Instructions, Turn, TurnResult, limit};
use crate::mcp::{McpArgs, McpSet};
use crate::settings::AgentSettings;
use serde_json::Value;

pub struct Codex;

pub(super) const CLI: Cli = Cli {
    name: "codex",
    vendor: "OpenAI",
    package: "@openai/codex",
    notice: None,
    login: &["login", "--device-auth"],
    key_login: &["login", "--with-api-key"],
    status: &["login", "status"],
    signed_out: None,
    logout: &["logout"],
    account_variable: "CODEX_HOME",
    instructions: Instructions {
        variable: Some("CODEX_HOME"),
        dir: ".codex",
        file: "AGENTS.md",
    },
    reasoning_effort: true,
    endpoint: false,
    cloud: &[],
    identity: Some(IdentitySource::AuthFile {
        file: "auth.json",
        token: "/tokens/id_token",
        email: "/email",
        plan: "/https:~1~1api.openai.com~1auth/chatgpt_plan_type",
        key: "/OPENAI_API_KEY",
    }),
    driver: || Box::new(Codex),
};

fn is_retry(message: &Value) -> bool {
    message["message"]
        .as_str()
        .is_some_and(|m| m.starts_with("Reconnecting"))
}

fn item_event(item: &Value, result: &mut TurnResult) -> Option<AgentEvent> {
    match item["type"].as_str()? {
        "agent_message" => {
            let text = item["text"].as_str()?.to_owned();
            result.text.clone_from(&text);
            Some(AgentEvent::Text(text))
        }
        "error" => {
            let notice = item["message"].as_str()?.to_owned();
            result.retry = Some(notice.clone());
            Some(AgentEvent::Retry(notice))
        }
        "command_execution" => item["command"].as_str().map(|c| AgentEvent::Tool {
            name: c.to_owned(),
            input: String::new(),
            id: None,
        }),
        _ => None,
    }
}

/// Record a turn's failure, and the usage limit when that was it.
fn failed(message: &Value, result: &mut TurnResult) {
    result.is_error = true;
    // `turn.failed` nests its message; `error` does not.
    let text = message["error"]["message"]
        .as_str()
        .or_else(|| message["message"].as_str());
    if let Some(found) = text.and_then(|t| limit::codex(t, chrono::Utc::now())) {
        result.limit = Some(found);
    }
}

impl Driver for Codex {
    fn args(&self, turn: &Turn<'_>, settings: &AgentSettings) -> Vec<String> {
        let mut args = vec!["exec".to_owned(), "--json".to_owned()];
        if let Some(model) = &settings.model {
            args.extend(["--model".into(), model.clone()]);
        }
        args.extend(super::mcp_args(self, turn));
        args.extend(settings.args.iter().cloned());
        // After the runtime's own args, so a later `-c` overrides one it set.
        // Codex has no effort above `high`, so `xhigh`/`max` map to `high`.
        if let Some(effort) = settings.reasoning_effort {
            args.extend([
                "-c".into(),
                format!("model_reasoning_effort={}", effort.codex()),
            ]);
        }
        if let Some(session) = turn.session {
            args.extend(["resume".into(), session.to_owned()]);
        }
        // Read the prompt from stdin.
        args.push("-".into());
        args
    }

    fn mcp(&self, set: &McpSet) -> McpArgs {
        super::mcp::codex(&set.launches)
    }

    fn parse(&self, line: &str, result: &mut TurnResult) -> Vec<AgentEvent> {
        let Some(message) = serde_json::from_str::<Value>(line).ok() else {
            return Vec::new();
        };
        let Some(kind) = message["type"].as_str() else {
            return Vec::new();
        };
        match kind {
            "thread.started" => {
                let Some(id) = message["thread_id"].as_str() else {
                    return Vec::new();
                };
                result.session_id = Some(id.to_owned());
                vec![AgentEvent::Session(id.to_owned())]
            }
            "item.completed" => item_event(&message["item"], result).into_iter().collect(),
            "turn.completed" => vec![AgentEvent::Finished],
            // Codex reports its reconnects as errors; the turn goes on.
            "error" if is_retry(&message) => {
                let notice = message["message"].as_str().unwrap_or_default().to_owned();
                result.retry = Some(notice.clone());
                vec![AgentEvent::Retry(notice)]
            }
            "turn.failed" | "error" => {
                failed(&message, result);
                vec![AgentEvent::Finished]
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resumes_and_parses() {
        let settings: AgentSettings =
            serde_yaml::from_str("driver: codex\ncommand: codex\n").unwrap();
        let args = Codex.args(
            &Turn {
                prompt: "x",
                session: Some("t1"),
                mcp: None,
            },
            &settings,
        );
        assert_eq!(args, ["exec", "--json", "resume", "t1", "-"]);
        let mut result = TurnResult::default();
        for line in [
            r#"{"type":"thread.started","thread_id":"t1"}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"done"}}"#,
            r#"{"type":"turn.completed","usage":{}}"#,
        ] {
            Codex.parse(line, &mut result);
        }
        assert_eq!(result.session_id.as_deref(), Some("t1"));
        assert_eq!(result.text, "done");
        assert!(!result.is_error);
    }

    #[test]
    fn reads_a_usage_limit() {
        let read = |lines: &[&str]| {
            let mut result = TurnResult {
                exit: Some(crate::process::Exit::Code(1)),
                ..TurnResult::default()
            };
            for line in lines {
                Codex.parse(line, &mut result);
            }
            result.limited().cloned()
        };
        // Codex reports it twice, before and as the end of the turn.
        let limit = read(&[
            r#"{"type":"error","message":"You’ve hit your usage limit. Try again in 2 hours."}"#,
            r#"{"type":"turn.failed","error":{"message":"You’ve hit your usage limit. Try again in 2 hours."}}"#,
        ]);
        assert!(limit.unwrap().resets_at.is_some());
        let other = r#"{"type":"turn.failed","error":{"message":"stream disconnected"}}"#;
        assert_eq!(read(&[other]), None);
    }

    #[test]
    fn passes_the_reasoning_effort_as_a_config_override() {
        use crate::settings::ReasoningEffort;
        let turn = Turn {
            prompt: "x",
            session: None,
            mcp: None,
        };
        let base: AgentSettings = serde_yaml::from_str("driver: codex\ncommand: codex\n").unwrap();
        // None: no model_reasoning_effort override.
        assert!(
            !Codex
                .args(&turn, &base)
                .iter()
                .any(|a| a.contains("model_reasoning_effort"))
        );
        // Medium passes through; xhigh/max cap to high (Codex has no higher).
        let mut s = base.clone();
        s.reasoning_effort = Some(ReasoningEffort::Medium);
        assert!(
            Codex
                .args(&turn, &s)
                .windows(2)
                .any(|w| w == ["-c", "model_reasoning_effort=medium"])
        );
        s.reasoning_effort = Some(ReasoningEffort::Max);
        assert!(
            Codex
                .args(&turn, &s)
                .windows(2)
                .any(|w| w == ["-c", "model_reasoning_effort=high"])
        );
    }

    #[test]
    fn a_reconnect_is_a_retry_not_a_failure() {
        let mut result = TurnResult::default();
        let notice = r#"{"type":"error","message":"Reconnecting... waiting for network (Connection failed)"}"#;
        assert_eq!(
            Codex.parse(notice, &mut result),
            vec![AgentEvent::Retry(
                "Reconnecting... waiting for network (Connection failed)".into()
            )]
        );
        let fallback = r#"{"type":"item.completed","item":{"type":"error","message":"Falling back to HTTPS"}}"#;
        assert!(matches!(
            Codex.parse(fallback, &mut result).as_slice(),
            [AgentEvent::Retry(_)]
        ));
        Codex.parse(r#"{"type":"turn.completed","usage":{}}"#, &mut result);
        assert!(!result.is_error);
        assert_eq!(result.retry.as_deref(), Some("Falling back to HTTPS"));
        Codex.parse(
            r#"{"type":"error","message":"quota exceeded"}"#,
            &mut result,
        );
        assert!(result.is_error);
    }
}
