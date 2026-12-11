//! Keeping the ticket's branch publishable: linear, on top of the latest
//! base, and with no git operation left half done. The daemon does what it
//! can itself and gives the agent a turn for the rest; a person is the last
//! resort.

use super::{Job, blocked, turn::Session};
use crate::ticket::State;
use anyhow::Result;
use serde_json::json;

/// Turns the agent gets to rebase onto a base that moved, before the branch
/// is pushed as it is and the conflict is left to the pull request.
pub const MAX_REBASE_TURNS: u32 = 2;

impl Job<'_> {
    /// Rebase the branch onto its base when the base moved, before it is
    /// pushed. A clean rebase is pushed at once; conflicts go to the agent,
    /// and then through the checks again. Returns the state to go to
    /// instead of publishing, if any.
    pub(super) async fn freshen(&mut self) -> Result<Option<State>> {
        let worktree = self.worktree()?;
        let base = if self.ticket.stacked_on.is_some() {
            let nominal = self.base_ref()?;
            let mirror = self.svc.workspace.mirror(&self.target().upstream);
            self.svc.workspace.fetch_ref(&mirror, &nominal).await?
        } else {
            let base = self.base_ref()?;
            self.svc.workspace.sync(&self.target()).await?;
            base
        };
        if self.svc.workspace.contains(&worktree, &base).await? {
            return Ok(None);
        }
        self.remember_lease().await?;
        if self.svc.workspace.rebase(&worktree, &base).await? {
            self.log(&format!("rebased the branch onto {base}"));
            self.event("BRANCH_REBASED", &json!({ "onto": base, "by": "amaru" }))?;
            return Ok(None);
        }
        if self.ticket.rebase_turns >= MAX_REBASE_TURNS {
            self.log(&format!(
                "the branch still conflicts with {base}; pushing it as it is"
            ));
            self.event("REBASE_GIVEN_UP", &json!({ "onto": base }))?;
            return Ok(None);
        }
        Box::pin(self.rebase_turn(&base)).await.map(Some)
    }

    /// The agent rebases the branch onto a base it conflicts with; the
    /// change then goes through the checks again.
    async fn rebase_turn(&mut self, base: &str) -> Result<State> {
        self.ticket.rebase_turns += 1;
        self.log(&format!(
            "the branch conflicts with {base}: the agent rebases it"
        ));
        self.event("REBASE_CONFLICT", &json!({ "onto": base }))?;
        let branch = self.ticket.branch.clone().unwrap_or_default();
        let vars = [("base", base), ("branch", branch.as_str())];
        let prompt = self.svc.prompts.render("rebase", &vars);
        let report = self.turn(&self.agent()?, &prompt, Session::Ticket).await?;
        let next = self.accept(report, State::Checking).await?;
        Box::pin(self.repair_history()).await?;
        self.commit_leftovers("Complete the rebase").await?;
        Ok(next)
    }

    /// Keep the commit the branch has on `origin` before it is rewritten:
    /// the lease it is pushed over with. Read from the right `origin`,
    /// whatever the agent's last turn did to the remotes.
    pub(super) async fn remember_lease(&mut self) -> Result<()> {
        if self.ticket.lease.is_some() {
            return Ok(());
        }
        self.ensure_remotes().await?;
        let branch = self.ticket.branch.clone().unwrap_or_default();
        self.ticket.lease = self
            .svc
            .workspace
            .pushed(&self.worktree()?, &branch)
            .await?;
        self.save()
    }

    /// Put the branch's history in order before it is pushed: a rebase or
    /// merge left half done goes back to the agent, and is aborted when the
    /// agent does not finish it; merge commits are rebased away, by the
    /// daemon when that applies cleanly and by the agent otherwise. Blocks
    /// only when the agent leaves merge commits after its turn.
    pub(super) async fn repair_history(&mut self) -> Result<()> {
        Box::pin(self.finish_unfinished()).await?;
        let worktree = self.worktree()?;
        let base = self.base_ref()?;
        if self.merges().await? == 0 {
            return Ok(());
        }
        self.remember_lease().await?;
        if self.svc.workspace.rebase(&worktree, &base).await? {
            self.log(&format!("rebased the merge commits away onto {base}"));
            self.event("BRANCH_REBASED", &json!({ "onto": base, "by": "amaru" }))?;
            return Ok(());
        }
        let problem = "it has merge commits, and they do not rebase cleanly".to_owned();
        let fix = format!(
            "rebase it onto `{base}` with `git rebase {base}`, resolving the conflicts, so that only your own commits sit on top of `{base}`"
        );
        Box::pin(self.repair_turn(&problem, &fix)).await?;
        let merges = self.merges().await?;
        if merges > 0 {
            return Err(blocked(format!(
                "the branch has {merges} merge commit(s): rebase it onto {base} instead of merging"
            )));
        }
        Ok(())
    }

    /// A rebase or merge the agent left half done: the agent gets a turn to
    /// finish it, and the daemon aborts what is still unfinished after it.
    async fn finish_unfinished(&mut self) -> Result<()> {
        let worktree = self.worktree()?;
        let Some(what) = self.svc.workspace.unfinished(&worktree).await? else {
            return Ok(());
        };
        let problem = format!("you left {what} unfinished in the worktree");
        let fix = format!(
            "finish {what} (resolve what conflicts and continue it), or abort it and redo the change cleanly"
        );
        Box::pin(self.repair_turn(&problem, &fix)).await?;
        if let Some(what) = self.svc.workspace.unfinished(&worktree).await? {
            self.log(&format!("aborting {what} the agent left unfinished"));
            self.event("ABORTED", &json!({ "what": what }))?;
            self.svc.workspace.abort(&worktree).await?;
        }
        Ok(())
    }

    async fn merges(&self) -> Result<u64> {
        self.svc
            .workspace
            .merges(&self.worktree()?, &self.base_ref()?)
            .await
    }

    /// One agent turn to put the branch in order.
    async fn repair_turn(&mut self, problem: &str, fix: &str) -> Result<()> {
        self.log(&format!("the agent puts the branch in order: {problem}"));
        self.event("REPAIR", &json!({ "problem": problem }))?;
        let base = self.base_ref()?;
        let branch = self.ticket.branch.clone().unwrap_or_default();
        let vars = [
            ("problem", problem),
            ("fix", fix),
            ("base", base.as_str()),
            ("branch", branch.as_str()),
        ];
        let prompt = self.svc.prompts.render("repair", &vars);
        let report = self.turn(&self.agent()?, &prompt, Session::Ticket).await?;
        self.accept(report, State::Checking).await?;
        Ok(())
    }
}
