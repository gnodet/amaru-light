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

use super::{AgentEvent, Driver, Turn, TurnResult};
use crate::settings::AgentSettings;
use serde_json::Value;

pub struct OpenCode;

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
        args.extend(settings.args.iter().cloned());
        args
    }

    #[allow(clippy::too_many_lines)]
    fn parse(&self, line: &str, result: &mut TurnResult) -> Vec<AgentEvent> {
        let Some(message) = serde_json::from_str::<Value>(line).ok() else {
            return vec![];
        };
        let Some(kind) = message["type"].as_str() else {
            return vec![];
        };
        match kind {
            "step_start" => session(&message, result).into_iter().collect(),
            "text" => {
                let Some(t) = message["part"]["text"].as_str() else {
                    return vec![];
                };
                let text = t.to_owned();
                result.text.clone_from(&text);
                vec![AgentEvent::Text(text)]
            }
            "tool_use" => message["part"]["tool"]
                .as_str()
                .map(|t| AgentEvent::Tool {
                    name: t.to_owned(),
                    input: String::new(),
                })
                .into_iter()
                .collect(),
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
            },
            &settings(),
        );
        assert!(resumed.windows(2).any(|w| w == ["--session", "ses_1"]));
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
