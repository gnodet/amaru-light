//! What a profile adds to a turn: its role and its active instructions and
//! playbooks in the prompt, and its skills and knowledge bases as files in
//! `.amaru/context/` for the agent to read when it needs them.
//!
//! The order of precedence the agent is told: Amaru's own rules, then the
//! role, then the project's resources, then the repository's AGENTS.md or
//! CLAUDE.md, then the runtime's user-wide instructions file.

use super::{Job, ProfileUsed, Resolved, turn::Session};
use crate::{
    agents::{Resource, ResourceKind, active_resources, role_prompt},
    ticket::{PinnedResource, SessionPin},
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::path::Path;

/// Where the files for the agent go, under the worktree.
pub(super) const CONTEXT_DIR: &str = ".amaru/context";

impl Job<'_> {
    /// The prompt with the profile's role and resources before it, when
    /// `agent` is a profile; the context files are written and the
    /// `PROFILE_APPLIED` event records what the turn used.
    ///
    /// A turn of a session that started under the profile gets the role text
    /// and resource versions the session started with, so editing the role
    /// or a resource does not change a ticket already running; a new session
    /// gets the current ones, and remembers them for its pin.
    pub(super) fn with_profile(
        &mut self,
        agent: &str,
        prompt: &str,
        mode: Session,
        worktree: &Path,
    ) -> Result<String> {
        let session = match mode {
            Session::Ticket => self.ticket.session_id.as_deref(),
            Session::Separate => None,
        };
        let resolved = self.resolved(agent, session)?;
        let (Some(profile), Some(role)) = (&resolved.profile, &resolved.role) else {
            return Ok(prompt.to_owned());
        };
        let (role_text, resources) = if let Some(pin) = self.own_pin(agent, mode) {
            (
                pin.role.clone().unwrap_or_default(),
                self.pinned_resources(pin)?,
            )
        } else {
            let ids = active_resources(&role.resources, &profile.resources, &self.project.repo);
            let current = (role_prompt(&role.spec), self.current_resources(&ids)?);
            if mode == Session::Ticket {
                self.profile_used = Some(Box::new(ProfileUsed {
                    role: current.0.clone(),
                    resources: current.1.iter().map(pinned).collect(),
                }));
            }
            current
        };
        write_context(worktree, &resources)?;
        self.event("PROFILE_APPLIED", &applied(&resolved, &resources))?;
        Ok(format!(
            "{}\n\n---\n\n{prompt}",
            profile_block(&role_text, &resources)
        ))
    }

    /// The resources `ids` name, at their current versions.
    fn current_resources(&self, ids: &[String]) -> Result<Vec<Resource>> {
        let mut out = Vec::new();
        for id in ids {
            if let Some(r) = self.svc.store.resource(id)? {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// The pin of the ticket's session when the turn resumes it under
    /// `agent` and the pin holds what the session started with.
    fn own_pin(&self, agent: &str, mode: Session) -> Option<&SessionPin> {
        let t = &self.ticket;
        let resumes = mode == Session::Ticket
            && t.session_id.is_some()
            && t.session_agent.as_deref() == Some(agent);
        t.session_pin
            .as_deref()
            .filter(|p| resumes && p.role.is_some())
    }

    /// The pinned resources at their pinned versions; one deleted since is
    /// left out, and the log says so.
    fn pinned_resources(&self, pin: &SessionPin) -> Result<Vec<Resource>> {
        let mut out = Vec::new();
        for p in &pin.resources {
            match self.svc.store.resource_at(&p.id, p.version)? {
                Some(r) => out.push(r),
                None => self.log(&format!(
                    "resource {} v{} is gone: the session goes on without it",
                    p.id, p.version
                )),
            }
        }
        Ok(out)
    }

    /// The session pin for a new session of `agent`: its runtime, account
    /// and model, and the role text and resource versions its first turn
    /// used.
    pub(super) fn new_pin(&mut self, agent: &str) -> Result<SessionPin> {
        let mut pin = self.svc.resolve(agent)?.pin();
        if let Some(used) = self.profile_used.take() {
            pin.role = Some(used.role);
            pin.resources = used.resources;
        } else if let Some(old) = self
            .ticket
            .session_pin
            .as_deref()
            .filter(|_| self.ticket.session_agent.as_deref() == Some(agent))
        {
            // A lost session started again: keep what the old one used.
            pin.role.clone_from(&old.role);
            pin.resources.clone_from(&old.resources);
        }
        Ok(pin)
    }
}

fn pinned(r: &Resource) -> PinnedResource {
    PinnedResource {
        id: r.id.clone(),
        version: r.version,
    }
}

/// What a turn used, for the event log: which profile, role, runtime,
/// model and account, and each resource at its version.
fn applied(resolved: &Resolved, resources: &[Resource]) -> Value {
    let profile = resolved.profile.as_ref();
    json!({
        "profile": profile.map(|p| &p.id),
        "name": profile.map(|p| &p.name),
        "role": resolved.role.as_ref().map(|r| &r.id),
        "runtime": resolved.runtime,
        "model": resolved.settings.model,
        "account": resolved.pin().account,
        "resources": resources.iter().map(|r| json!({
            "id": r.id, "kind": r.kind, "version": r.version,
        })).collect::<Vec<_>>(),
    })
}

/// The role, the resources that go into the prompt, and where the others are.
fn profile_block(role: &str, resources: &[Resource]) -> String {
    let mut out = role.trim_end().to_owned();
    for r in resources.iter().filter(|r| r.kind.in_prompt()) {
        let title = match r.kind {
            ResourceKind::Playbook => "Playbook",
            _ => "Instructions",
        };
        out.push_str(&format!(
            "\n\n### {title}: {} (v{})\n\n{}",
            r.name,
            r.version,
            r.content.trim_end()
        ));
    }
    if resources.iter().any(|r| !r.kind.in_prompt()) {
        out.push_str(&format!(
            "\n\nSkills and knowledge bases for this work are in `{CONTEXT_DIR}/`: \
             read `{CONTEXT_DIR}/INDEX.md` when a task needs one."
        ));
    }
    out.push_str(
        "\n\nPrecedence: Amaru's rules above come first, then this role, then these \
         resources, then the repository's AGENTS.md or CLAUDE.md.",
    );
    out
}

/// Write the skills and knowledge bases, and an index of them, replacing
/// what an earlier turn wrote. Only clears the profile's own subdirectories,
/// leaving issue context files written by the context module.
fn write_context(worktree: &Path, resources: &[Resource]) -> Result<()> {
    let dir = worktree.join(CONTEXT_DIR);
    for sub in ["skills", "knowledge"] {
        let path = dir.join(sub);
        match std::fs::remove_dir_all(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("cannot clear {}", path.display()));
            }
            _ => {}
        }
    }
    let _ = std::fs::remove_file(dir.join("INDEX.md"));
    let files: Vec<&Resource> = resources.iter().filter(|r| !r.kind.in_prompt()).collect();
    if files.is_empty() {
        return Ok(());
    }
    let mut index = String::from("# Context for this work\n\n");
    for r in files {
        let path = write_one(&dir, r)?;
        index.push_str(&format!("- [{}]({path}): {}\n", r.name, r.description));
    }
    std::fs::write(dir.join("INDEX.md"), index).context("cannot write the context index")
}

/// Write one skill or knowledge base; returns its path under `dir`.
fn write_one(dir: &Path, r: &Resource) -> Result<String> {
    let sub = match r.kind {
        ResourceKind::Knowledge => "knowledge",
        _ => "skills",
    };
    std::fs::create_dir_all(dir.join(sub))
        .with_context(|| format!("cannot create {}", dir.display()))?;
    let path = format!("{sub}/{}.md", r.id);
    let source = r
        .source
        .as_ref()
        .map(|s| format!("Source: {s}\n\n"))
        .unwrap_or_default();
    let file = dir.join(&path);
    std::fs::write(&file, format!("# {}\n\n{source}{}\n", r.name, r.content))
        .with_context(|| format!("cannot write {}", file.display()))?;
    Ok(path)
}
