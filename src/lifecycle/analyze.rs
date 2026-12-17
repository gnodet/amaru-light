//! Analyzing an issue instead of implementing it: one agent turn, whose
//! analysis is posted on the issue.

use super::{Job, blocked, review::release, turn::Session, turn::as_refs};
use crate::{site::Site, ticket::State};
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
    /// Run the analysis, comment with it on the issue, and finish.
    pub(super) async fn analyze(&mut self) -> Result<State> {
        let worktree = self.worktree()?;
        self.site().remove(&worktree.join(ANALYSIS_FILE)).await?;
        Box::pin(self.prepare_agent_input()).await?;
        let prompt = self
            .svc
            .prompts
            .render("analyze", &as_refs(&self.issue_vars()));
        let prompt = self.with_guidance(prompt)?;
        let agent = self.agent()?;
        let report = self.turn(&agent, &prompt, Session::Ticket).await?;
        self.accept(report).await?;
        let analysis = read_analysis(&*self.site(), &worktree).await?;
        if analysis.trim().is_empty() {
            return Err(blocked(format!(
                "the agent finished without writing {ANALYSIS_FILE}"
            )));
        }
        let body = format!("Amaru's analysis of this issue:\n\n{}", analysis.trim());
        let (repo, number) = (self.ticket.repo.clone(), self.ticket.number);
        self.svc.source.comment(&repo, number, &body).await?;
        release(self.svc, &mut self.ticket).await?;
        Ok(State::Done)
    }
}
