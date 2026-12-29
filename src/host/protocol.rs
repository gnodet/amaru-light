//! The protocol between the daemon and a remote host.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A host says hello to the daemon.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Hello {
    pub protocol: u32,
    pub name: String,
    pub instance: String,
    pub root: PathBuf,
    pub platform: String,
    pub version: String,
}

/// The daemon's answer to a hello.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Welcome {
    pub session: String,
}

/// A host asks for work.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Poll {
    pub session: String,
    pub running: Vec<String>,
}

/// The daemon's answer to a poll.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PollAnswer {
    pub calls: Vec<Call>,
    pub cancel: Vec<String>,
}

/// One operation the host should run.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Call {
    pub id: String,
    pub op: Op,
}

/// What to do.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Run(Box<RunOp>),
    Exists {
        path: PathBuf,
    },
    Read {
        path: PathBuf,
    },
    Write {
        path: PathBuf,
        data: String,
        mode: u32,
    },
    Remove {
        path: PathBuf,
    },
    MakeDir {
        path: PathBuf,
    },
    ReplaceDir {
        path: PathBuf,
        files: Vec<DirFile>,
    },
    Subdirs {
        path: PathBuf,
    },
}

/// A file in a [`Op::ReplaceDir`] call.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DirFile {
    pub name: String,
    /// Base64-encoded content.
    pub data: String,
}

/// A process to run.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RunOp {
    pub program: String,
    pub args: Vec<String>,
    pub env: std::collections::BTreeMap<String, String>,
    /// The working directory. An empty path means the host's root.
    pub cwd: PathBuf,
    pub stdin: Option<String>,
    pub timeout_ms: u64,
    /// How long the process may print nothing before the host ends it with
    /// `Exit::Stalled`. `None` means no idle limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_ms: Option<u64>,
    /// Variables the process does not get, whoever sets them: the host's
    /// own environment included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<String>,
    /// Whether output that is not UTF-8 is read with replacements instead of
    /// failing the call.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lossy: bool,
    /// The most bytes of stdout to read; the host kills a process that
    /// prints more. `None` means no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_stdout: Option<u64>,
}

/// Streaming output from a running call.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Lines {
    pub session: String,
    pub call: String,
    pub seq: u64,
    pub lines: Vec<String>,
}

/// A call finished.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Done {
    pub session: String,
    pub call: String,
    pub result: Result<Answer, String>,
}

/// The result of a call.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Exited {
        exit: crate::process::Exit,
        stderr: String,
    },
    Exists(bool),
    Data(Option<String>),
    Paths(Vec<PathBuf>),
    Unit,
}

/// The current protocol version.
pub const PROTOCOL: u32 = 1;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_hello() {
        let hello = Hello {
            protocol: PROTOCOL,
            name: "mac1".into(),
            instance: "abc123".into(),
            root: PathBuf::from("/Users/me/.amaru-host"),
            platform: "aarch64-apple-darwin".into(),
            version: "0.2.0-dev".into(),
        };
        let json = serde_json::to_string(&hello).unwrap();
        let back: Hello = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, "mac1");
        assert_eq!(back.protocol, PROTOCOL);
    }

    #[test]
    fn round_trip_call() {
        let call = Call {
            id: "c1".into(),
            op: Op::Run(Box::new(RunOp {
                program: "git".into(),
                args: vec!["status".into()],
                env: Default::default(),
                cwd: PathBuf::from("/tmp"),
                stdin: None,
                without: Vec::new(),
                lossy: false,
                max_stdout: None,
                timeout_ms: 60_000,
                idle_ms: None,
            })),
        };
        let json = serde_json::to_string(&call).unwrap();
        let back: Call = serde_json::from_str(&json).unwrap();
        assert_eq!(back.id, "c1");
    }

    #[test]
    fn round_trip_exit_variants() {
        use crate::process::Exit;

        for exit in [
            Exit::Code(0),
            Exit::Code(1),
            Exit::Signal,
            Exit::TimedOut,
            Exit::Stalled,
            Exit::Cancelled,
        ] {
            let answer = Answer::Exited {
                exit,
                stderr: "e".into(),
            };
            let json = serde_json::to_string(&answer).unwrap();
            let back: Answer = serde_json::from_str(&json).unwrap();
            assert!(
                matches!(back, Answer::Exited { exit: e, .. } if e == exit),
                "round trip failed for {exit:?}"
            );
        }
    }

    #[test]
    fn round_trip_done() {
        use crate::process::Exit;

        let done = Done {
            session: "s1".into(),
            call: "c1".into(),
            result: Ok(Answer::Exited {
                exit: Exit::Code(0),
                stderr: String::new(),
            }),
        };
        let json = serde_json::to_string(&done).unwrap();
        let back: Done = serde_json::from_str(&json).unwrap();
        assert!(back.result.is_ok());

        let done_err = Done {
            session: "s1".into(),
            call: "c1".into(),
            result: Err("boom".into()),
        };
        let json = serde_json::to_string(&done_err).unwrap();
        assert!(serde_json::from_str::<Done>(&json).unwrap().result.is_err());
    }

    #[test]
    fn round_trip_poll_answer() {
        let answer = PollAnswer {
            calls: vec![Call {
                id: "c2".into(),
                op: Op::Exists {
                    path: PathBuf::from("/tmp/file"),
                },
            }],
            cancel: vec!["c1".into()],
        };
        let json = serde_json::to_string(&answer).unwrap();
        let back: PollAnswer = serde_json::from_str(&json).unwrap();
        assert_eq!(back.calls.len(), 1);
        assert_eq!(back.cancel, vec!["c1"]);
    }

    #[test]
    fn round_trip_file_ops() {
        let write = Call {
            id: "c3".into(),
            op: Op::Write {
                path: PathBuf::from("/tmp/out.txt"),
                data: base64_encode(b"hello"),
                mode: 0o644,
            },
        };
        let json = serde_json::to_string(&write).unwrap();
        let back: Call = serde_json::from_str(&json).unwrap();
        assert!(
            matches!(&back.op, Op::Write { data, mode, .. }
                if base64_decode(data).unwrap() == b"hello" && *mode == 0o644),
            "expected Write with correct data and mode"
        );

        let replace = Call {
            id: "c4".into(),
            op: Op::ReplaceDir {
                path: PathBuf::from("/tmp/ctx"),
                files: vec![DirFile {
                    name: "a.txt".into(),
                    data: base64_encode(b"aaa"),
                }],
            },
        };
        let json = serde_json::to_string(&replace).unwrap();
        let _: Call = serde_json::from_str(&json).unwrap();
    }

    fn base64_encode(data: &[u8]) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(data)
    }

    fn base64_decode(text: &str) -> Result<Vec<u8>, base64::DecodeError> {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.decode(text)
    }
}
