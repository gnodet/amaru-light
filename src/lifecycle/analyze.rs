//! Analyzing an issue instead of implementing it: one agent turn, whose
//! analysis is posted on the issue.

use super::{Job, blocked, review::release, turn::Session, turn::as_refs};
use crate::ticket::State;
use anyhow::{Context, Result};
use std::path::Path;

/// Where the agent writes its analysis, relative to the worktree.
pub const ANALYSIS_FILE: &str = ".amaru/analysis.md";

/// The analysis the agent wrote in `worktree`, empty when it wrote none.
pub fn read_analysis(worktree: &Path) -> Result<String> {
    match std::fs::read_to_string(worktree.join(ANALYSIS_FILE)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        read => read.with_context(|| format!("cannot read {ANALYSIS_FILE}")),
    }
}

impl Job<'_> {
    /// Run the analysis, comment with it on the issue, and finish.
    pub(super) async fn analyze(&mut self) -> Result<State> {
        let worktree = self.worktree()?;
        let file = worktree.join(ANALYSIS_FILE);
        if file.exists() {
            std::fs::remove_file(&file)?;
        }
        Box::pin(self.prepare_agent_input()).await?;
        let prompt = self
            .svc
            .prompts
            .render("analyze", &as_refs(&self.issue_vars()));
        let prompt = self.with_guidance(prompt)?;
        let agent = self.agent()?;
        let report = self.turn(&agent, &prompt, Session::Ticket).await?;
        self.accept(report).await?;
        let analysis = read_analysis(&worktree)?;
        if analysis.trim().is_empty() {
            return Err(blocked(format!(
                "the agent finished without writing {ANALYSIS_FILE}"
            )));
        }
        let body = format!("Amaru's analysis of this issue:\n\n{}", analysis.trim());
        super::comment_on(self.svc, self.ticket.forge_item().as_ref(), &body).await?;
        release(self.svc, &mut self.ticket).await?;
        Ok(State::Done)
    }
}
