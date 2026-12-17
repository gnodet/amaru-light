//! Analyzing an issue instead of implementing it: one agent turn, whose
//! analysis is posted on the issue.

use super::{Job, blocked, turn::Session, turn::as_refs};
use crate::ticket::Goal;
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
    /// Run the analysis and comment with it on the issue; what the agent
    /// reported. `notes` goes on the end of the prompt: what a workflow's
    /// earlier steps reported or handed over, and what people answered.
    pub(super) async fn analyze(&mut self, notes: &str) -> Result<String> {
        let worktree = self.worktree()?;
        let file = worktree.join(ANALYSIS_FILE);
        if file.exists() {
            std::fs::remove_file(&file)?;
        }
        Box::pin(self.prepare_agent_input()).await?;
        let vars = self.issue_vars();
        let prompt = self.svc.prompts.render("analyze", &as_refs(&vars)) + notes;
        let prompt = self.with_guidance(prompt)?;
        let summary = Box::pin(self.analysis_turn(&prompt)).await?;
        let analysis = read_analysis(&worktree)?;
        if analysis.trim().is_empty() {
            return Err(blocked(format!(
                "the agent finished without writing {ANALYSIS_FILE}"
            )));
        }
        self.comment_analysis(&analysis).await?;
        Ok(summary)
    }

    /// The agent's turn, and the summary it reported. In a workflow that also
    /// changes code it is an independent look: it has a session of its own, and
    /// its report says nothing about the change on the ticket.
    async fn analysis_turn(&mut self, prompt: &str) -> Result<String> {
        let agent = self.agent()?;
        if self.ticket.goal() == Goal::Analyze {
            let report = self.turn(&agent, prompt, Session::Ticket).await?;
            let summary = report.summary.clone();
            self.accept(report).await?;
            return Ok(summary);
        }
        let report = self.turn(&agent, prompt, Session::Separate).await?;
        let summary = report.summary.clone();
        self.verdict(report, 0).await?;
        Ok(summary)
    }

    /// Post `analysis` on the issue.
    pub(super) async fn comment_analysis(&self, analysis: &str) -> Result<()> {
        let body = format!("Amaru's analysis of this issue:\n\n{}", analysis.trim());
        super::comment_on(self.svc, self.ticket.forge_item().as_ref(), &body).await
    }
}
