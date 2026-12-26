//! Claude Code: `claude -p --output-format stream-json`.

use super::{AgentEvent, Cli, Driver, Instructions, Turn, TurnResult};
use crate::mcp::{McpArgs, McpSet};
use crate::settings::AgentSettings;
use serde_json::Value;

pub struct Claude;

pub(super) const CLI: Cli = Cli {
    name: "claude",
    vendor: "Anthropic",
    package: "@anthropic-ai/claude-code",
    notice: Some(
        "Claude Code is Anthropic's software; its use is subject to Anthropic's terms \
         (https://code.claude.com/docs/en/legal-and-compliance).",
    ),
    login: &["auth", "login"],
    // It reads a key from `ANTHROPIC_API_KEY` instead.
    key_login: &[],
    status: &["auth", "status", "--text"],
    signed_out: None,
    logout: &["auth", "logout"],
    account_variable: "CLAUDE_CONFIG_DIR",
    instructions: Instructions {
        variable: Some("CLAUDE_CONFIG_DIR"),
        dir: ".claude",
        file: "CLAUDE.md",
    },
    reasoning_effort: true,
    endpoint: false,
    cloud: &["CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_BEDROCK"],
    driver: || Box::new(Claude),
};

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
                id: part["id"].as_str().map(str::to_owned),
            }),
            _ => None,
        })
        .collect()
}

fn user_events(message: &Value) -> Vec<AgentEvent> {
    let Some(content) = message["message"]["content"].as_array() else {
        return Vec::new();
    };
    content
        .iter()
        .filter_map(|part| {
            if part["type"].as_str() != Some("tool_result") {
                return None;
            }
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
            Some(AgentEvent::ToolResult {
                output: output.to_owned(),
                id: part["tool_use_id"].as_str().map(str::to_owned),
            })
        })
        .collect()
}

fn finish(message: &Value, result: &mut TurnResult) -> AgentEvent {
    if let Some(id) = message["session_id"].as_str() {
        result.session_id = Some(id.to_owned());
    }
    result.text = message["result"].as_str().unwrap_or_default().to_owned();
    result.is_error = message["is_error"].as_bool().unwrap_or(false);
    result.cost_usd = message["total_cost_usd"].as_f64();
    result.turns = message["num_turns"].as_u64();
    let usage = &message["usage"];
    result.input_tokens = usage["input_tokens"].as_u64();
    result.output_tokens = usage["output_tokens"].as_u64();
    result.cache_tokens = usage["cache_read_input_tokens"]
        .as_u64()
        .or_else(|| usage["cache_creation_input_tokens"].as_u64());
    result.model = message["model"].as_str().map(str::to_owned);
    result.duration_ms = message["duration_api_ms"].as_u64();
    // On `--resume`, `total_cost_usd` and `duration_api_ms` cover the whole
    // session so far, while `num_turns` and `usage` cover this call.
    result.session_totals = true;
    result.limit = limit(result);
    AgentEvent::Finished
}

/// The usage limit a failed result reports, either in its text or in a
/// `rate_limit_event` that came before it. A result without an error ran,
/// whatever the event said.
fn limit(result: &TurnResult) -> Option<super::UsageLimit> {
    if !result.is_error {
        return None;
    }
    let now = chrono::Utc::now();
    match (super::limit::usage_limit(&result.text, now), &result.limit) {
        (Some(found), Some(event)) => Some(super::UsageLimit {
            resets_at: event.resets_at.or(found.resets_at),
            ..found
        }),
        (Some(found), None) => Some(found),
        (None, event) => event.clone().map(|e| super::UsageLimit {
            detail: crate::process::tail(&result.text, 300),
            ..e
        }),
    }
}

/// A `rate_limit_event` that turns the request down: the account reached its
/// limit, which resets at `resetsAt` (epoch seconds) when it says.
fn rate_limit(message: &Value, result: &mut TurnResult) {
    let info = &message["rate_limit_info"];
    if info["status"] != "rejected" {
        return;
    }
    result.limit = Some(super::UsageLimit {
        resets_at: info["resetsAt"]
            .as_i64()
            .and_then(|at| chrono::DateTime::from_timestamp(at, 0)),
        detail: "the account reached its usage limit".to_owned(),
    });
}

/// The MCP servers that did not connect, from the `init` message.
fn mcp_failures(init: &Value) -> Vec<AgentEvent> {
    let Some(servers) = init["mcp_servers"].as_array() else {
        return Vec::new();
    };
    servers
        .iter()
        .filter(|s| s["status"] != "connected" && s["status"] != "pending")
        .filter_map(|s| {
            Some(AgentEvent::McpFailed {
                server: s["name"].as_str()?.to_owned(),
                status: s["status"].as_str().unwrap_or("unknown").to_owned(),
            })
        })
        .collect()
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
        args.extend(super::mcp_args(self, turn));
        args.extend(settings.args.iter().cloned());
        // After the runtime's own args, so the profile's effort wins over one
        // a runtime set in `args`. Claude Code takes `--effort <level>`.
        if let Some(effort) = settings.reasoning_effort {
            args.extend(["--effort".into(), effort.as_str().to_owned()]);
        }
        args
    }

    fn mcp(&self, set: &McpSet) -> McpArgs {
        super::mcp::claude(&set.launches, set.exclusive)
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
                let mut events = vec![AgentEvent::Session(id.to_owned())];
                events.extend(mcp_failures(&message));
                events
            }
            Some("assistant") => assistant_events(&message),
            Some("user") => user_events(&message),
            Some("result") => vec![finish(&message, result)],
            Some("rate_limit_event") => {
                rate_limit(&message, result);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{DriverKind, ReasoningEffort};

    fn settings() -> AgentSettings {
        AgentSettings {
            driver: DriverKind::Claude,
            command: "claude".into(),
            args: vec!["--permission-mode".into(), "bypassPermissions".into()],
            model: Some("sonnet".into()),
            reasoning_effort: None,
            env: std::collections::BTreeMap::new(),
            login: None,
            login_with_key: None,
            login_status: None,
            setup: Vec::new(),
            instructions: None,
            install: None,
            uninstall: None,
            logout: None,
            endpoint: None,
        }
    }

    #[test]
    fn builds_new_and_resumed_turns() {
        let new = Claude.args(
            &Turn {
                prompt: "x",
                session: None,
                mcp: None,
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
                mcp: None,
            },
            &settings(),
        );
        assert!(resumed.windows(2).any(|w| w == ["--resume", "abc"]));
    }

    #[test]
    fn passes_the_reasoning_effort_as_a_flag() {
        let turn = Turn {
            prompt: "x",
            session: None,
            mcp: None,
        };
        // None: no --effort flag.
        assert!(
            !Claude
                .args(&turn, &settings())
                .contains(&"--effort".to_owned())
        );
        // Set: the level rides as `--effort <level>`, verbatim.
        let mut s = settings();
        s.reasoning_effort = Some(ReasoningEffort::Xhigh);
        let args = Claude.args(&turn, &s);
        assert!(
            args.windows(2).any(|w| w == ["--effort", "xhigh"]),
            "{args:?}"
        );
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
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"tu_1","name":"Bash","input":{"command":"ls -la"}}]}}"#,
            r#"not json"#,
            r#"{"type":"result","is_error":true,"result":"boom","session_id":"s1","total_cost_usd":0.5,"num_turns":3,"duration_api_ms":12345,"usage":{"input_tokens":100,"output_tokens":50,"cache_read_input_tokens":30}}"#,
        ]);
        assert_eq!(events[0], AgentEvent::Session("s1".into()));
        assert_eq!(
            events[1],
            AgentEvent::Tool {
                name: "Bash".into(),
                input: "ls -la".into(),
                id: Some("tu_1".into()),
            }
        );
        assert_eq!(events[2], AgentEvent::Finished);
        assert!(result.is_error);
        assert_eq!(result.cost_usd, Some(0.5));
        assert_eq!(result.input_tokens, Some(100));
        assert_eq!(result.output_tokens, Some(50));
        assert_eq!(result.cache_tokens, Some(30));
        assert_eq!(result.duration_ms, Some(12345));
        assert!(result.session_totals);
    }

    #[test]
    fn reports_a_resumed_sessions_running_totals() {
        // Claude Code 2.1.353: the second call resumes the first one's
        // session and reports the session's totals, not its own.
        let (_, first) = parse_lines(&[
            r#"{"type":"result","is_error":false,"result":"one","session_id":"s1","total_cost_usd":0.02417,"num_turns":1,"duration_api_ms":2821,"usage":{"input_tokens":10,"output_tokens":5}}"#,
        ]);
        let (_, second) = parse_lines(&[
            r#"{"type":"result","is_error":false,"result":"two","session_id":"s1","total_cost_usd":0.02837,"num_turns":1,"duration_api_ms":3670,"usage":{"input_tokens":12,"output_tokens":6}}"#,
        ]);
        assert_eq!(first.cost_usd, Some(0.02417));
        assert_eq!(first.duration_ms, Some(2821));
        assert_eq!(second.cost_usd, Some(0.02837));
        assert_eq!(second.duration_ms, Some(3670));
        assert_eq!(second.turns, Some(1));
        assert_eq!(second.input_tokens, Some(12));
        assert!(first.session_totals && second.session_totals);
    }

    /// The line Claude Code printed on `rluders/cohors` (#313).
    const LIMITED: &str = r#"{"type":"result","is_error":true,"result":"You've hit your 5-hour limit · resets 8:40pm (UTC)","session_id":"s2","total_cost_usd":3.2,"num_turns":1}"#;

    #[test]
    fn reports_a_usage_limit_and_its_reset() {
        let (_, result) = parse_lines(&[LIMITED]);
        let limit = result.limit.unwrap();
        assert_eq!(
            limit.detail,
            "You've hit your 5-hour limit · resets 8:40pm (UTC)"
        );
        // 20:40 UTC next, or in a few minutes when it passed just now.
        let reset = limit.resets_at.unwrap();
        let now = chrono::Utc::now();
        assert!(reset > now && reset <= now + chrono::Duration::days(1));
        // An ordinary error is no limit.
        let (_, boom) = parse_lines(&[r#"{"type":"result","is_error":true,"result":"boom"}"#]);
        assert_eq!(boom.limit, None);
    }

    #[test]
    fn takes_the_reset_of_a_rejected_rate_limit_event() {
        let event = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1766700000,"rateLimitType":"five_hour"}}"#;
        let (events, result) = parse_lines(&[event, LIMITED]);
        assert_eq!(events, [AgentEvent::Finished]);
        let limit = result.limit.unwrap();
        assert_eq!(
            limit.resets_at,
            chrono::DateTime::from_timestamp(1_766_700_000, 0)
        );
        // An allowed request, or a result that ran, is no limit.
        let allowed = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1766700000}}"#;
        let (_, fine) = parse_lines(&[allowed, LIMITED]);
        assert_ne!(
            fine.limit.unwrap().resets_at,
            chrono::DateTime::from_timestamp(1_766_700_000, 0)
        );
        let ran = r#"{"type":"result","is_error":false,"result":"done"}"#;
        assert_eq!(parse_lines(&[event, ran]).1.limit, None);
    }

    #[test]
    fn reports_mcp_servers_that_did_not_connect() {
        let (events, _) = parse_lines(&[
            r#"{"type":"system","subtype":"init","session_id":"s1","mcp_servers":[{"name":"github","status":"failed"},{"name":"fetch","status":"connected"},{"name":"slow","status":"pending"}]}"#,
        ]);
        assert_eq!(
            events,
            [
                AgentEvent::Session("s1".into()),
                AgentEvent::McpFailed {
                    server: "github".into(),
                    status: "failed".into()
                }
            ]
        );
    }

    #[test]
    fn parses_tool_results() {
        let mut result = TurnResult::default();
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"file.txt\ndir/"}]}}"#;
        let events = Claude.parse(line, &mut result);
        assert_eq!(
            events,
            vec![AgentEvent::ToolResult {
                output: "file.txt\ndir/".into(),
                id: Some("t1".into()),
            }]
        );
    }

    #[test]
    fn parses_all_tool_results_from_a_user_message() {
        let mut result = TurnResult::default();
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"one"},{"type":"tool_result","tool_use_id":"t2","content":"two"}]}}"#;
        let events = Claude.parse(line, &mut result);
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0],
            AgentEvent::ToolResult {
                output: "one".into(),
                id: Some("t1".into()),
            }
        );
        assert_eq!(
            events[1],
            AgentEvent::ToolResult {
                output: "two".into(),
                id: Some("t2".into()),
            }
        );
    }
}
