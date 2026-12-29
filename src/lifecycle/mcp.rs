//! The MCP servers a turn's agent gets: those its profile uses on this
//! project, enabled, with every secret they name set; or, while Wanaku is
//! on, the one gateway entry through which it reaches every enabled HTTP
//! server.
//!
//! A turn takes the servers as they are when it starts, so a server added,
//! changed or disabled on the page counts from the next turn on, also in a
//! ticket already running. Cron agent jobs get their profile's servers the
//! same way, except that no token is withheld from them, so a server that names
//! one of the daemon's own is not left out.

use super::{Job, Resolved, Services};
use crate::{
    agent::Agent,
    mcp::{McpLaunch, McpServerSpec, McpSet, McpTransport, active_servers},
    process,
    settings::WanakuSettings,
    wanaku,
};
use anyhow::Result;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;

/// A server's headers, by name.
type Headers = BTreeMap<String, String>;
/// The headers the gateway entry sends, by lowercase name: the name as
/// written, the value, and the server that sends it.
type Sent = BTreeMap<String, (String, String, String)>;

/// The servers a turn starts, and why each other one it names is left out.
#[derive(Debug, Default)]
pub struct McpChoice {
    pub set: McpSet,
    /// `(server, reason)`: gone servers and disabled ones are not listed.
    pub left_out: Vec<(String, String)>,
    /// The servers the turn reaches through Wanaku's gateway; empty while
    /// Wanaku is off.
    pub through_gateway: Vec<String>,
}

impl Services {
    /// The servers for a turn of `resolved` on `repo`. While Wanaku is on,
    /// that is its gateway, for every turn ([`Self::gateway_choice`]).
    /// Otherwise it is the profile's servers, and `None` when the turn has no
    /// profile: the CLI keeps whatever its own configuration has (except omp,
    /// which `--only-mcp` restricts to none — see `Turn::mcp`). A server
    /// that names a secret that is not set or one of `withheld`, or that
    /// `agent`'s driver cannot start, is left out; the turn goes on without it.
    pub fn mcp_choice(
        &self,
        resolved: &Resolved,
        agent: &Agent,
        repo: &str,
        withheld: &[String],
    ) -> Result<Option<McpChoice>> {
        if let Some(wanaku) = self.settings.daemon.wanaku.on() {
            return self.gateway_choice(wanaku, resolved, agent, withheld);
        }
        let (Some(profile), Some(role)) = (&resolved.profile, &resolved.role) else {
            return Ok(None);
        };
        let ids = active_servers(&role.mcp_servers, &profile.mcp_servers, repo);
        self.profile_choice(ids, agent, withheld).map(Some)
    }

    /// The servers `ids` of a profile, exactly.
    fn profile_choice(
        &self,
        ids: Vec<String>,
        agent: &Agent,
        withheld: &[String],
    ) -> Result<McpChoice> {
        let mut choice = McpChoice {
            set: McpSet {
                exclusive: true,
                ..McpSet::default()
            },
            ..McpChoice::default()
        };
        for id in ids {
            let Some(server) = self.store.mcp_server(&id)? else {
                continue;
            };
            if !server.spec.enabled {
                continue;
            }
            if let Some(why) = missing_secret(&server.spec, withheld) {
                choice.left_out.push((id, why));
                continue;
            }
            choice.set.launches.push(McpLaunch {
                key: id,
                spec: server.spec,
            });
        }
        for (key, why) in agent.mcp(&choice.set).skipped {
            choice.set.launches.retain(|l| l.key != key);
            choice.left_out.push((key, why));
        }
        Ok(choice)
    }

    /// While Wanaku is on, a turn gets one entry, the gateway, whatever its
    /// profile: Wanaku forwards every enabled HTTP server into one shared
    /// namespace, so every turn sees every one of them. This is on purpose
    /// (#365): role and profile links do not narrow it, and filtering them
    /// here would not either, since the gateway serves the whole namespace.
    /// Narrowing waits for a namespace per profile or a tool allowlist in
    /// Wanaku (#317). The entry carries
    /// the servers' headers, which Wanaku passes on to each server's calls.
    /// A server is left out when Wanaku cannot forward it (stdio), when a
    /// secret it names is not set, when the CLI cannot send its headers, or
    /// when another server sends a header of the same name with another
    /// value. A turn with a profile gets only the gateway; one without keeps
    /// the CLI's own servers too, except for omp, which is always strict
    /// (`mcp::omp`) so it never reaches a server around the gateway's audit or
    /// a project's own `.omp/mcp.json`. `None` for a runtime that takes no
    /// servers from Amaru, in a turn without a profile, as before Wanaku.
    fn gateway_choice(
        &self,
        wanaku: &WanakuSettings,
        resolved: &Resolved,
        agent: &Agent,
        withheld: &[String],
    ) -> Result<Option<McpChoice>> {
        let exclusive = resolved.profile.is_some() && resolved.role.is_some();
        let gateway = |headers: BTreeMap<String, String>| McpSet {
            launches: vec![gateway_launch(wanaku, headers)],
            exclusive,
            gateway: true,
        };
        let mut choice = McpChoice::default();
        let mut sent = Sent::new();
        for server in self.store.mcp_servers()? {
            let id = server.id;
            if !server.spec.enabled {
                continue;
            }
            let takes = |headers: &Headers| {
                let skipped = agent.mcp(&gateway(headers.clone())).skipped;
                skipped.into_iter().next().map(|(_, why)| why)
            };
            if let Some(why) = gateway_refusal(&server.spec, &sent, withheld, &takes) {
                choice.left_out.push((id, why));
                continue;
            }
            for (name, value) in server.spec.headers {
                sent.insert(name.to_lowercase(), (name, value, id.clone()));
            }
            choice.through_gateway.push(id);
        }
        let headers = sent.into_values().map(|(n, v, _)| (n, v)).collect();
        choice.set = gateway(headers);
        Ok(runtime_takes(choice, agent))
    }
}

/// `choice`, if `agent`'s runtime takes the gateway. One that cannot gets
/// none: in a turn with a profile it says why; one without keeps its own
/// configuration (`None`), as before Wanaku. (Kimi Code takes none; IBM
/// Bob keeps it in its own settings file.)
fn runtime_takes(mut choice: McpChoice, agent: &Agent) -> Option<McpChoice> {
    if let Some((key, why)) = agent.mcp(&choice.set).skipped.into_iter().next() {
        if !choice.set.exclusive {
            return None;
        }
        choice.set.launches.clear();
        choice.through_gateway.clear();
        choice.left_out.push((key, why));
    }
    Some(choice)
}

/// Why a server is left out for a secret it names, if one is not set or is one
/// of `withheld`.
fn missing_secret(spec: &McpServerSpec, withheld: &[String]) -> Option<String> {
    let kept = spec.missing(&|n| !withheld.iter().any(|w| w == n));
    if let Some(name) = kept.first() {
        return Some(format!(
            "the agent does not get the daemon's own {name}: store a token for this server under another name, and use that name in its headers or variables"
        ));
    }
    let missing = spec.missing(&|n| process::env_var(n).is_some());
    missing
        .first()
        .map(|name| format!("the secret {name} is not set"))
}

/// Why `spec` cannot reach agents through the gateway, if it cannot: Wanaku
/// cannot forward it, a secret it names is not set or `withheld`, the CLI
/// refuses its headers (`refusal`), or they clash with those already `sent`.
fn gateway_refusal(
    spec: &McpServerSpec,
    sent: &Sent,
    withheld: &[String],
    refusal: &dyn Fn(&Headers) -> Option<String>,
) -> Option<String> {
    if let Some(why) = wanaku::unsupported(spec) {
        return Some(why.to_owned());
    }
    missing_secret(spec, withheld)
        .or_else(|| refusal(&spec.headers))
        .or_else(|| header_clash(spec, sent))
}

/// Why a server's headers cannot join those already `sent` to the gateway:
/// one name, two values.
fn header_clash(spec: &McpServerSpec, sent: &Sent) -> Option<String> {
    spec.headers.iter().find_map(|(name, value)| {
        let (_, other_value, other) = sent.get(&name.to_lowercase())?;
        (other_value != value).then(|| {
            format!(
                "its header {name} differs from the one {other} sends, and both go through Wanaku's one entry"
            )
        })
    })
}

/// The gateway entry: Wanaku's namespace endpoint, with `headers`.
pub fn gateway_launch(wanaku: &WanakuSettings, headers: BTreeMap<String, String>) -> McpLaunch {
    McpLaunch {
        key: wanaku::GATEWAY_KEY.to_owned(),
        spec: McpServerSpec {
            name: "Wanaku".to_owned(),
            description: "Amaru's MCP servers, through the Wanaku gateway".to_owned(),
            transport: McpTransport::Http,
            url: wanaku.gateway_url(),
            headers,
            ..McpServerSpec::default()
        },
    }
}

impl Job<'_> {
    /// The servers for a turn of `agent` (`Services::mcp_choice`). Each
    /// server left out gets an `MCP_SERVER_FAILED` event that says why.
    /// On a host, the gateway is left out when its `mcp_url` is a loopback
    /// address, since the host cannot reach `127.0.0.1` on the server.
    pub(super) fn mcp_servers(
        &self,
        agent_name: &str,
        agent: &Agent,
        session: Option<&str>,
        withheld: &[String],
    ) -> Result<Option<McpSet>> {
        let resolved = self.resolved(agent_name, session)?;
        let Some(mut choice) =
            self.svc
                .mcp_choice(&resolved, agent, &self.project.repo, withheld)?
        else {
            return Ok(None);
        };
        self.drop_loopback_gateway(&mut choice);
        for (key, why) in &choice.left_out {
            self.mcp_failed(key, why);
        }
        if !choice.set.launches.is_empty() {
            let keys: Vec<&str> = choice.set.launches.iter().map(|l| l.key.as_str()).collect();
            let mut payload = json!({ "agent": agent_name, "servers": keys });
            if !choice.through_gateway.is_empty() {
                payload["through_gateway"] = json!(choice.through_gateway);
            }
            self.note_event("MCP_SERVERS", &payload);
        }
        Ok(Some(choice.set))
    }

    /// Leave the turn's MCP servers out when the worktree at `cwd` (on the ticket's site) already
    /// tracks a file the driver would write for them, outside Amaru's own
    /// `.amaru/`: a repository's `.omp/mcp.json` or `.grok/config.toml` (or, for an adopted pull
    /// request, one its author committed). Amaru must neither overwrite that
    /// file nor let the turn reach its servers, so each is recorded as left out
    /// and the CLI gets an empty set. `Agent::run` also drops the set this way
    /// for every caller (so a cron job is covered too); this records the
    /// `MCP_SERVER_FAILED` events on the ticket, which only the lifecycle has.
    /// `.amaru/` files stay Amaru's, always written, so they are not guarded.
    pub(super) async fn mcp_off_tracked_files(
        &self,
        agent: &Agent,
        cwd: &Path,
        set: Option<McpSet>,
    ) -> Result<Option<McpSet>> {
        let Some(set) = set else {
            return Ok(None);
        };
        // The same check `Agent::run` makes, shared so the two cannot drift.
        let tracked = agent
            .tracked_mcp_files(self.site(), cwd, Some(&set))
            .await?;
        if tracked.is_empty() {
            return Ok(Some(set));
        }
        let reason = format!(
            "the repository tracks {}, so Amaru left its servers out of this turn rather than overwrite the file",
            tracked.join(", ")
        );
        for launch in &set.launches {
            self.mcp_failed(&launch.key, &reason);
        }
        Ok(Some(McpSet {
            launches: Vec::new(),
            ..set
        }))
    }

    /// On a host, remove the gateway entry when its `mcp_url` is a loopback
    /// address the host cannot reach.
    fn drop_loopback_gateway(&self, choice: &mut McpChoice) {
        if self.site().host().is_none() {
            return;
        }
        let Some(wanaku) = self.svc.settings.daemon.wanaku.on() else {
            return;
        };
        if !is_loopback_url(&wanaku.mcp_url) {
            return;
        }
        choice.set.launches.retain(|l| l.key != wanaku::GATEWAY_KEY);
        choice.through_gateway.clear();
        choice.left_out.push((
            wanaku::GATEWAY_KEY.to_owned(),
            format!(
                "the Wanaku gateway at {} is a loopback address that the host \
                 cannot reach; set wanaku.mcp_url to an address the hosts can reach",
                wanaku.mcp_url
            ),
        ));
    }

    fn mcp_failed(&self, server: &str, reason: &str) {
        self.log(&format!("MCP server {server} left out: {reason}"));
        self.note_event(
            "MCP_SERVER_FAILED",
            &json!({ "server": server, "reason": reason }),
        );
    }
}

/// Whether `url` names a loopback address: `127.x.x.x`, `[::1]`, or
/// `localhost`.
fn is_loopback_url(url: &str) -> bool {
    let authority = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    // `[::1]:8080` keeps its brackets; `127.0.0.1:8080` loses its port.
    let host = match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod loopback_tests {
    use super::is_loopback_url;

    #[test]
    fn tells_a_loopback_address_from_one_a_host_can_reach() {
        for url in [
            "http://127.0.0.1:18081/amaru/mcp",
            "http://localhost:18081",
            "https://LOCALHOST/mcp",
            "http://[::1]:18081/mcp",
            "http://127.1.2.3",
        ] {
            assert!(is_loopback_url(url), "{url}");
        }
        for url in [
            "http://192.168.1.100:18081",
            "https://wanaku.example.com/mcp",
            "http://[2001:db8::1]:18081",
        ] {
            assert!(!is_loopback_url(url), "{url}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_that_needs_a_withheld_token_is_left_out() {
        let spec = McpServerSpec {
            transport: McpTransport::Http,
            url: "https://github.example.test/mcp".into(),
            headers: [("Authorization".into(), "Bearer ${GH_TOKEN}".into())].into(),
            ..McpServerSpec::default()
        };
        let why = missing_secret(&spec, &["GH_TOKEN".into()]).unwrap();
        assert_eq!(
            why,
            "the agent does not get the daemon's own GH_TOKEN: store a token for this server under another name, and use that name in its headers or variables"
        );
    }
}
