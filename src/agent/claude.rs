//! Claude Code: `claude -p --output-format stream-json`.

use super::{AgentEvent, Driver, Turn, TurnResult};
use crate::settings::AgentSettings;
use serde_json::Value;

pub struct Claude;

fn tool_input_summary(name: &str, input: &Value) -> String {
    match name {
        "Bash" => input["command"].as_str().unwrap_or_default().to_owned(),
        "Read" | "Write" | "Edit" => input["file_path"].as_str().unwrap_or_default().to_owned(),
        _ => {
            let s = input.to_string();
            if s == "null" || s == "{}" {
                String::new()
            } else {
                s
            }
        }
    }
}

fn assistant_events(message: &Value) -> Vec<AgentEvent> {
    let Some(content) = message["message"]["content"].as_array() else {
        return Vec::new();
    };
    content
        .iter()
        .filter_map(|part| match part["type"].as_str() {
            Some("text") => part["text"]
                .as_str()
                .filter(|t| !t.is_empty())
                .map(|t| AgentEvent::Text(t.to_owned())),
            Some("tool_use") => part["name"].as_str().map(|n| AgentEvent::Tool {
                name: n.to_owned(),
                input: tool_input_summary(n, &part["input"]),
            }),
            _ => None,
        })
        .collect()
}

fn user_event(message: &Value) -> Option<AgentEvent> {
    let content = message["message"]["content"].as_array()?;
    content.iter().find_map(|part| {
        if part["type"].as_str() == Some("tool_result") {
            let output = part["content"]
                .as_str()
                .or_else(|| {
                    part["content"]
                        .as_array()
                        .and_then(|a| a.first()?.get("text")?.as_str())
                })
                .unwrap_or_default();
            if output.is_empty() {
                return None;
            }
            Some(AgentEvent::ToolResult(output.to_owned()))
        } else {
            None
        }
    })
}

fn finish(message: &Value, result: &mut TurnResult) -> AgentEvent {
    if let Some(id) = message["session_id"].as_str() {
        result.session_id = Some(id.to_owned());
    }
    result.text = message["result"].as_str().unwrap_or_default().to_owned();
    result.is_error = message["is_error"].as_bool().unwrap_or(false);
    result.cost_usd = message["total_cost_usd"].as_f64();
    result.turns = message["num_turns"].as_u64();
    AgentEvent::Finished
}

impl Driver for Claude {
    fn args(&self, turn: &Turn<'_>, settings: &AgentSettings) -> Vec<String> {
        let mut args: Vec<String> = ["-p", "--output-format", "stream-json", "--verbose"]
            .map(String::from)
            .into();
        if let Some(model) = &settings.model {
            args.extend(["--model".into(), model.clone()]);
        }
        if let Some(session) = turn.session {
            args.extend(["--resume".into(), session.to_owned()]);
        }
        args.extend(settings.args.iter().cloned());
        args
    }

    fn parse(&self, line: &str, result: &mut TurnResult) -> Vec<AgentEvent> {
        let Some(message) = serde_json::from_str::<Value>(line).ok() else {
            return Vec::new();
        };
        match message["type"].as_str() {
            Some("system") if message["subtype"] == "init" => {
                let Some(id) = message["session_id"].as_str() else {
                    return Vec::new();
                };
                result.session_id = Some(id.to_owned());
                vec![AgentEvent::Session(id.to_owned())]
            }
            Some("assistant") => assistant_events(&message),
            Some("user") => user_event(&message).into_iter().collect(),
            Some("result") => vec![finish(&message, result)],
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::DriverKind;

    fn settings() -> AgentSettings {
        AgentSettings {
            driver: DriverKind::Claude,
            command: "claude".into(),
            args: vec!["--permission-mode".into(), "bypassPermissions".into()],
            model: Some("sonnet".into()),
            env: std::collections::BTreeMap::new(),
            login: None,
            login_with_key: None,
            login_status: None,
            setup: Vec::new(),
            instructions: None,
            install: None,
            uninstall: None,
            logout: None,
        }
    }

    #[test]
    fn builds_new_and_resumed_turns() {
        let new = Claude.args(
            &Turn {
                prompt: "x",
                session: None,
            },
            &settings(),
        );
        assert_eq!(
            new[..4],
            ["-p", "--output-format", "stream-json", "--verbose"]
        );
        assert!(!new.contains(&"--resume".to_owned()));
        assert_eq!(new.last().map(String::as_str), Some("bypassPermissions"));
        let resumed = Claude.args(
            &Turn {
                prompt: "x",
                session: Some("abc"),
            },
            &settings(),
        );
        assert!(resumed.windows(2).any(|w| w == ["--resume", "abc"]));
    }

    fn parse_lines(lines: &[&str]) -> (Vec<AgentEvent>, TurnResult) {
        let mut result = TurnResult::default();
        let events = lines
            .iter()
            .flat_map(|l| Claude.parse(l, &mut result))
            .collect();
        (events, result)
    }

    #[test]
    fn parses_the_stream() {
        let (events, result) = parse_lines(&[
            r#"{"type":"system","subtype":"init","session_id":"s1"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"ls -la"}}]}}"#,
            r#"not json"#,
            r#"{"type":"result","is_error":true,"result":"boom","session_id":"s1","total_cost_usd":0.5,"num_turns":3}"#,
        ]);
        assert_eq!(events[0], AgentEvent::Session("s1".into()));
        assert_eq!(
            events[1],
            AgentEvent::Tool {
                name: "Bash".into(),
                input: "ls -la".into()
            }
        );
        assert_eq!(events[2], AgentEvent::Finished);
        assert!(result.is_error);
        assert_eq!(result.cost_usd, Some(0.5));
    }

    #[test]
    fn parses_tool_results() {
        let mut result = TurnResult::default();
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"file.txt\ndir/"}]}}"#;
        let events = Claude.parse(line, &mut result);
        assert_eq!(
            events,
            vec![AgentEvent::ToolResult("file.txt\ndir/".into())]
        );
    }
}
