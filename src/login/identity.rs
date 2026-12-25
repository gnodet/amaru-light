//! Who an agent CLI is signed in as: the email, organization and plan, or
//! the last characters of an API key, for the page to tell accounts apart.
//!
//! The identity is for display only: nothing decides on access by it. Only
//! the fields of [`Identity`] leave this module; the tokens and keys it reads
//! are dropped here and never reach the page, the log or an event.

use super::{STATUS_TIMEOUT, command};
use crate::{agent::IdentitySource, settings::AgentSettings};
use serde::Serialize;
use serde_json::Value;
use std::{path::PathBuf, process::Stdio};

/// The longest value kept of each field.
const MAX_FIELD: usize = 200;
/// How many characters of an API key the page sees.
const KEY_HINT: usize = 4;

/// Who an account is signed in as. It has no field that could hold a token.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Identity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// The last characters of the API key it signed in with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_hint: Option<String>,
}

impl Identity {
    /// `None` when it says nothing.
    fn or_none(self) -> Option<Self> {
        (self != Self::default()).then_some(self)
    }
}

/// Read who `agent` is signed in as, the way its CLI tells. `None` when it
/// cannot tell, or the answer cannot be read: the page then shows the
/// account as it would without.
pub async fn identity(agent: &AgentSettings) -> Option<Identity> {
    match agent.driver.cli().identity.as_ref()? {
        IdentitySource::StatusJson {
            args,
            email,
            organization,
            plan,
        } => {
            let json = status_json(agent, args).await?;
            Identity {
                email: field(&json, email).filter(|e| e.contains('@')),
                organization: field(&json, organization),
                plan: field(&json, plan),
                key_hint: None,
            }
            .or_none()
        }
        IdentitySource::AuthFile {
            file,
            token,
            email,
            plan,
            key,
        } => {
            let json = auth_file(agent, file).await?;
            from_auth_file(&json, token, email, plan, key)
        }
    }
}

/// The JSON a status command prints.
async fn status_json(agent: &AgentSettings, args: &[&str]) -> Option<Value> {
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let run = command(agent, &args).stdin(Stdio::null()).output();
    let out = tokio::time::timeout(STATUS_TIMEOUT, run).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    parsed(&out.stdout, agent)
}

/// The JSON in the CLI's sign-in file. A missing file says nothing.
async fn auth_file(agent: &AgentSettings, file: &str) -> Option<Value> {
    let path = config_dir(agent)?.join(file);
    match tokio::fs::read(&path).await {
        Ok(bytes) => parsed(&bytes, agent),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            amaru_support::log(&format!(
                "cannot read the {} sign-in identity: {}",
                agent.command,
                e.kind()
            ));
            None
        }
    }
}

/// `bytes` as JSON. On failure the log says so, without the contents.
fn parsed(bytes: &[u8], agent: &AgentSettings) -> Option<Value> {
    let parsed = serde_json::from_slice(bytes);
    if parsed.is_err() {
        amaru_support::log(&format!(
            "cannot read the {} sign-in identity: not JSON",
            agent.command
        ));
    }
    parsed.ok()
}

/// The directory the CLI keeps its files in, as it sees it.
fn config_dir(agent: &AgentSettings) -> Option<PathBuf> {
    crate::setup::instructions_path(agent)
        .ok()?
        .parent()
        .map(PathBuf::from)
}

/// The identity in a sign-in file: the claims of its identity token, or the
/// last characters of its API key when it has no token.
fn from_auth_file(
    json: &Value,
    token: &str,
    email: &str,
    plan: &str,
    key: &str,
) -> Option<Identity> {
    if let Some(claims) = json.pointer(token).and_then(Value::as_str).and_then(claims) {
        let found = Identity {
            email: field(&claims, email).filter(|e| e.contains('@')),
            organization: None,
            plan: field(&claims, plan),
            key_hint: None,
        };
        if let Some(found) = found.or_none() {
            return Some(found);
        }
    }
    let key = json.pointer(key)?.as_str()?.trim();
    // A key too short to hide most of shows nothing.
    if key.chars().count() < 4 * KEY_HINT {
        return None;
    }
    let skip = key.chars().count() - KEY_HINT;
    Some(Identity {
        key_hint: Some(key.chars().skip(skip).collect()),
        ..Identity::default()
    })
}

/// The string at `pointer`, trimmed and capped; `None` when empty.
fn field(json: &Value, pointer: &str) -> Option<String> {
    let value = json.pointer(pointer)?.as_str()?.trim();
    (!value.is_empty()).then(|| value.chars().take(MAX_FIELD).collect())
}

/// The claims of a JSON Web Token, without checking its signature: they are
/// only shown, never trusted.
fn claims(jwt: &str) -> Option<Value> {
    let mut parts = jwt.split('.');
    let (_header, payload, _signature) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    serde_json::from_slice(&base64url(payload)?).ok()
}

/// Decode unpadded (or padded) base64url.
fn base64url(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests;
