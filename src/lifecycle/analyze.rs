//! Analyzing an issue instead of implementing it: one agent turn, whose
//! analysis is posted on the issue.

use super::{Job, blocked, turn::Session, turn::as_refs};
use crate::{site::Site, ticket::Goal};
use anyhow::{Context, Result};
use std::path::Path;

/// Where the agent writes its analysis, relative to the worktree.
pub const ANALYSIS_FILE: &str = ".amaru/analysis.md";

/// The analysis the agent wrote in `worktree` on `site`, empty when it
/// wrote none.
pub async fn read_analysis(site: &dyn Site, worktree: &Path) -> Result<String> {
    let Some(data) = site.read(&worktree.join(ANALYSIS_FILE)).await? else {
        return Ok(String::new());
    };
    String::from_utf8(data).with_context(|| format!("{ANALYSIS_FILE} is not valid UTF-8"))
}

impl Job<'_> {
    /// Run the analysis and comment with it on the issue; what the agent
    /// reported. `notes` goes on the end of the prompt: what a workflow's
    /// earlier steps reported or handed over, and what people answered.
    pub(super) async fn analyze(&mut self, notes: &str) -> Result<String> {
        let worktree = self.worktree()?;
        self.site().remove(&worktree.join(ANALYSIS_FILE)).await?;
        Box::pin(self.prepare_agent_input()).await?;
        let vars = self.issue_vars();
        let prompt = self.svc.prompts.render("analyze", &as_refs(&vars)) + notes;
        let prompt = self.with_guidance(prompt)?;
        let summary = Box::pin(self.analysis_turn(&prompt)).await?;
        let analysis = read_analysis(self.site(), &worktree).await?;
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
        let (repo, number) = (self.ticket.repo.clone(), self.ticket.number);
        self.svc.source.comment(&repo, number, &body).await
    }
}
