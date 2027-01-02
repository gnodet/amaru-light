//! Escalation (#31): when the implementation fails at an effort level — the fix
//! rounds run out, or the agent is challenged to exhaustion — redo the
//! implementation at the next level in a fresh session, before the second
//! opinion.
//!
//! The level only ever goes up, at most once per level, and never past the
//! project's ceiling. It skips a level whose implement agent is the one that
//! just struggled, and does not escalate when no level in reach has another:
//! the same agent again would only repeat the attempt. When the review raised
//! the level while the session kept a lower level's agent, the level's own
//! agent first gets a fresh session at that level. An agent a workflow step
//! named is never taken for a lower level's: the ticket climbs past it.
//!
//! The stronger agent starts from the branch as it is and a
//! handover note of what was tried, kept in `.amaru/handover.md` (out of the
//! branch, like the plan). The first turn whose prompt carries it removes it
//! once it ends with a report, so no later step reads it. A ticket whose agent
//! a person chose, a workflow step with an explicit agent, a terminal ticket,
//! or a level a person set are never escalated: the choice wins.

use super::{Job, Phase, guide::directions};
use crate::{
    checks::Failure,
    db::{AgentScope, Note},
    settings::Level,
    ticket::{EffortSource, State},
};
use anyhow::{Context, Result};
use serde_json::json;

/// The heading of the handover note in a prompt: a turn whose prompt has it
/// read the note.
pub(super) const HANDOVER_HEADING: &str = "## Earlier attempt (handover)";

/// The handover note, in the worktree but outside the branch, like the plan.
const HANDOVER_FILE: &str = ".amaru/handover.md";

/// What made the level struggle, for the handover note.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Struggle<'a> {
    /// The signal, as the event and the note name it.
    pub signal: &'a str,
    /// The failing check, only when the guard has already passed its output.
    pub failure: Option<&'a Failure>,
    /// A report Amaru refused, and why, when it is not on the ticket yet (a
    /// workflow agent step records its report only once it is accepted).
    pub refused: Option<(&'a str, &'a str)>,
}

impl<'a> Struggle<'a> {
    pub(super) fn new(signal: &'a str) -> Self {
        Self {
            signal,
            ..Self::default()
        }
    }
}

/// The level above `from`, within the project's ceiling, or `None` when `from`
/// is already at the top of the configured range.
const fn next_level(from: Level, max: Level) -> Option<Level> {
    let next = match from {
        Level::Lite => Level::Balanced,
        Level::Balanced => Level::Max,
        Level::Max => return None,
    };
    // `Level` is ordered `Lite < Balanced < Max`; stay within the ceiling.
    if (next as u8) <= (max as u8) {
        Some(next)
    } else {
        None
    }
}

impl Job<'_> {
    /// Move the ticket up an effort level and redo the implementation from a
    /// fresh session. Returns the state to resume at when it escalates, or
    /// `None` when escalation does not apply and the caller goes on as today.
    ///
    /// The guidance of the guidance turn under way, if any, goes back to
    /// waiting for the stronger agent, with the new level and the event in one
    /// transaction: a stop right after cannot lose it.
    ///
    /// A workflow step with an explicit `agent` must not reach here: its caller
    /// escalates only for a step whose agent follows the level.
    pub(super) async fn escalate(&mut self, why: Struggle<'_>) -> Result<Option<State>> {
        let Some((from, to)) = self.escalation_target()? else {
            return Ok(None);
        };
        let signal = why.signal;
        let reason = if to == from {
            format!("escalated: {signal} at {from}, before the agent of {from} had tried")
        } else {
            format!("escalated: {signal} at {from}")
        };
        if !self.move_to(from, to, &reason) {
            return Ok(None);
        }
        self.start_fresh_session();
        let give_back = std::mem::take(&mut self.guiding);
        self.write_handover(why, &reason, &give_back).await?;
        let payload = json!({ "from": from, "to": to, "signal": signal, "reason": reason });
        self.save_escalation(&payload, &give_back)?;
        self.log(&format!("escalating from {from} to {to}: {signal}"));
        // Resume where the signal fired: the fix loop keeps the failing check's
        // context, an implement turn starts the stronger agent afresh otherwise.
        Ok(Some(if self.ticket.state == State::Checking {
            State::Checking
        } else {
            State::Implementing
        }))
    }

    /// Put the ticket at `to`, and record that it left `from`. Returns false
    /// when a person set the level: their choice is final here too.
    /// `raise_effort` refuses to touch it; a fresh session at the same level
    /// keeps the level and does not count as leaving it, so that its agent can
    /// still climb.
    fn move_to(&mut self, from: Level, to: Level, reason: &str) -> bool {
        if to == from {
            let source = self.ticket.effort.as_ref().map(|e| e.source);
            return source != Some(EffortSource::User);
        }
        let why = vec![reason.to_owned()];
        if !self
            .ticket
            .raise_effort(to, EffortSource::Escalated, false, why)
        {
            return false;
        }
        if let Some(effort) = self.ticket.effort.as_mut() {
            effort.escalations.push(from);
        }
        true
    }

    /// Save the escalated ticket, its `EFFORT_ESCALATED` event and the guidance
    /// that goes back to waiting in one transaction, before the next turn: a
    /// daemon restarted right after resumes at the new level, does not
    /// escalate twice, and still has the guidance to give.
    fn save_escalation(&mut self, payload: &serde_json::Value, give_back: &[i64]) -> Result<()> {
        let note = Note {
            run: self.step.map(|(run, step)| (run, Some(step))),
            kind: "EFFORT_ESCALATED",
            payload,
        };
        let svc = self.svc;
        svc.store.save_with(&mut self.ticket, Some(&note), |_| {
            svc.store.take_back_guidance(give_back)
        })
    }

    /// Clear the session so the next turn starts afresh with the stronger
    /// agent — a session cannot change its model or runtime — and reset the fix
    /// budget and the second opinion. The branch and its commits are kept.
    pub(super) fn start_fresh_session(&mut self) {
        self.ticket.session_id = None;
        self.ticket.session_agent = None;
        self.ticket.session_pin = None;
        self.ticket.fix_rounds = 0;
        self.ticket.second_opinion = None;
    }

    /// The levels to escalate from and to, or `None` when escalation does not
    /// apply: it is off, the ticket is terminal, a person chose its agent, the
    /// level was already left once, or no level in reach has another agent.
    ///
    /// `to` is `from` itself when the agent that struggled is a lower level's
    /// and not the level's own: the review raised the level and the session
    /// kept the weaker agent, so the level's agent gets its turn before the
    /// climb.
    fn escalation_target(&self) -> Result<Option<(Level, Level)>> {
        if !self.project.effort.escalate || self.ticket.state.is_terminal() {
            return Ok(None);
        }
        // A person who chose the ticket's agent keeps it: the choice wins over
        // the level, so the ticket does not escalate onto another agent.
        let chosen = self
            .svc
            .store
            .chosen_agent(&AgentScope::Ticket(self.ticket.id))?;
        if let Some(agent) = chosen
            && self.svc.knows_agent(&agent)?
        {
            return Ok(None);
        }
        let from = self.ticket.effort_level(self.project);
        let ran = self.phase_agent(Phase::Implement)?;
        if self.ran_below(from, &ran)? {
            return Ok(Some((from, from)));
        }
        // At most once per level, so a hopeless ticket does not run every model.
        if self
            .ticket
            .effort
            .as_deref()
            .is_some_and(|e| e.escalations.contains(&from))
        {
            return Ok(None);
        }
        Ok(self.climb(from, &ran)?.map(|to| (from, to)))
    }

    /// Whether `ran` is the implement agent of a level below `from` and not
    /// that of `from`: the review raised the level while the session stayed
    /// with a weaker agent. An agent a workflow step named is not taken for a
    /// weaker one: the ticket climbs past it instead.
    fn ran_below(&self, from: Level, ran: &str) -> Result<bool> {
        if self.svc.level_agent(self.project, from)? == ran || self.stayed_at(from)? {
            return Ok(false);
        }
        for lower in [Level::Lite, Level::Balanced] {
            if lower < from && self.svc.level_agent(self.project, lower)? == ran {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the ticket already had a fresh session at `from` without
    /// leaving it: once per level, as for a climb, so a workflow that loops
    /// back to a step naming a lower level's agent does not start one on every
    /// pass. Read from the events only here, when a level struggles.
    fn stayed_at(&self, from: Level) -> Result<bool> {
        let level = serde_json::to_value(from)?;
        let events = self
            .svc
            .store
            .events_of_kind(self.ticket.id, "EFFORT_ESCALATED")?;
        Ok(events
            .iter()
            .any(|e| e.payload["from"] == level && e.payload["to"] == level))
    }

    /// The first level above `from`, within the ceiling, whose agent is not
    /// `ran`: a fresh session of the same agent, with the same settings, would
    /// only repeat the attempt at the cost of another set of fix rounds.
    fn climb(&self, from: Level, ran: &str) -> Result<Option<Level>> {
        let mut level = from;
        while let Some(next) = next_level(level, self.project.effort.max) {
            if self.svc.level_agent(self.project, next)? != ran {
                return Ok(Some(next));
            }
            level = next;
        }
        Ok(None)
    }

    /// Write the handover note the stronger agent reads: why it was escalated,
    /// what the earlier attempt reported and decided, the check that kept
    /// failing, the operator's directions, and the plan if there is one. Kept
    /// in `.amaru/handover.md`, outside the branch like the plan, so it never
    /// ships. The caller passes only a failure the guard has already passed.
    /// `again` is the guidance that waits for the stronger agent again, which
    /// gets it in its prompt, not in the note.
    async fn write_handover(&self, why: Struggle<'_>, reason: &str, again: &[i64]) -> Result<()> {
        let Some(path) = self.handover_file().await? else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            self.site().make_dir(dir).await?;
        }
        let note = format!(
            "# Handover from an earlier attempt\n\nAnother agent worked on this before you, and \
             did not succeed ({}). Amaru gave the work to you in this fresh session. The branch \
             is kept as it is, with its commits: build on it, and undo what is wrong with new \
             commits. Never reset it or drop commits: some may be someone else's.\n\n\
             ## Why it was escalated\n\n- {reason}\n{}",
            why.signal,
            self.attempt_details(why, again).await?
        );
        self.site().write(&path, note.as_bytes(), 0o644).await
    }

    /// Where the handover note lives, or `None` when the branch has that path
    /// as its own: a tracked file, or a parent directory linked elsewhere, as
    /// a pull request someone else wrote can have. That file is not Amaru's
    /// note: it is never read into a prompt, written or removed.
    async fn handover_file(&self) -> Result<Option<std::path::PathBuf>> {
        let worktree = self.worktree()?;
        if crate::worktree::tracks(self.site(), &worktree, HANDOVER_FILE).await? {
            self.log(&format!(
                "the branch has its own {HANDOVER_FILE}: no handover note"
            ));
            return Ok(None);
        }
        Ok(Some(worktree.join(HANDOVER_FILE)))
    }

    /// What the earlier attempt reported and decided, the check that kept
    /// failing, the operator's directions, and the plan if there is one, for
    /// the handover note.
    async fn attempt_details(&self, why: Struggle<'_>, again: &[i64]) -> Result<String> {
        let mut note = self.what_it_reported(why);
        if let Some(f) = why.failure {
            let output = f.output.trim();
            note.push_str(&format!(
                "\n## The check that kept failing\n\n`{}`:\n\n```\n{output}\n```\n",
                f.command
            ));
        }
        note.push_str(&self.directions_given(again)?);
        // A plan the branch tracks is someone else's file, not Amaru's plan:
        // it never goes into the note as Amaru's own text.
        let worktree = self.worktree()?;
        let tracked =
            crate::worktree::tracks(self.site(), &worktree, super::plan::PLAN_FILE).await?;
        let plan = if tracked {
            String::new()
        } else {
            self.read_plan().await?
        };
        if !plan.trim().is_empty() {
            note.push_str(&format!("\n## The plan\n\n{}\n", plan.trim()));
        }
        Ok(note)
    }

    /// What the earlier attempt reported, why Amaru refused it if it did, and
    /// the decisions it made.
    fn what_it_reported(&self, why: Struggle<'_>) -> String {
        let mut note = String::new();
        let reported = why
            .refused
            .map_or(self.ticket.summary.as_deref(), |r| Some(r.0));
        let summary = reported.unwrap_or_default().trim();
        if !summary.is_empty() {
            note.push_str(&format!(
                "\n## What the earlier attempt reported\n\n{summary}\n"
            ));
        }
        if let Some((_, objection)) = why.refused {
            note.push_str(&format!(
                "\n## Why Amaru did not accept its report\n\n{}\n",
                objection.trim()
            ));
        }
        if !self.ticket.assumptions.is_empty() {
            let items: String = self
                .ticket
                .assumptions
                .iter()
                .map(|a| format!("- {}\n", a.trim()))
                .collect();
            note.push_str(&format!("\n## Decisions it made\n\n{items}"));
        }
        note
    }

    /// The guidance the earlier sessions were given: it went into their
    /// prompts only, so the fresh session would not know it otherwise. Text a
    /// person gave directly, which the guard does not screen. Leaves out
    /// `again`, which the stronger agent gets in its prompt.
    fn directions_given(&self, again: &[i64]) -> Result<String> {
        let mut given = self.svc.store.delivered_guidance(self.ticket.id)?;
        given.retain(|g| !again.contains(&g.id));
        if given.is_empty() {
            return Ok(String::new());
        }
        Ok(format!(
            "\n## Directions from the person who runs Amaru\n\nThey were given to the earlier \
             attempt, and still take precedence:\n\n{}\n",
            directions(&given)
        ))
    }

    /// The `## Earlier attempt` section for an implement, fix, guidance or step
    /// prompt after an escalation: only for a turn without a session, as a
    /// resumed one already has it, and only until a turn that had it ends with
    /// a report ([`Self::drop_handover`]). Empty otherwise, or when there is no
    /// handover note.
    pub(super) async fn escalation_handover(&self) -> Result<String> {
        if self.ticket.session_id.is_some() {
            return Ok(String::new());
        }
        let Some(path) = self.handover_file().await? else {
            return Ok(String::new());
        };
        let note = match self.site().read(&path).await {
            Ok(note) => note
                .map(|n| String::from_utf8_lossy(&n).into_owned())
                .unwrap_or_default(),
            // A lost host is not a missing note: the turn cannot run there.
            Err(e) if e.is::<crate::site::HostGone>() => return Err(e),
            Err(e) => {
                // The note helps the agent but is not needed to go on.
                self.log(&format!("cannot read {}: {e}", path.display()));
                String::new()
            }
        };
        if note.trim().is_empty() {
            return Ok(String::new());
        }
        Ok(format!(
            "\n{HANDOVER_HEADING}\n\n{}\n\nRead this before you start; it is kept in \
             `.amaru/handover.md`.\n",
            note.trim()
        ))
    }

    /// Remove the handover note once a turn whose prompt had it ended with a
    /// report: that session has it now, and a later step must not be told that
    /// the work failed. A turn that fails keeps it for its retry.
    pub(super) async fn drop_handover(&self, prompt: &str) -> Result<()> {
        if !prompt.contains(HANDOVER_HEADING) {
            return Ok(());
        }
        let Some(path) = self.handover_file().await? else {
            return Ok(());
        };
        // A note that is not there any more is fine.
        self.site()
            .remove(&path)
            .await
            .with_context(|| format!("cannot remove {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::next_level;
    use crate::settings::Level;

    #[test]
    fn next_level_climbs_within_the_ceiling() {
        assert_eq!(next_level(Level::Lite, Level::Max), Some(Level::Balanced));
        assert_eq!(next_level(Level::Balanced, Level::Max), Some(Level::Max));
        assert_eq!(next_level(Level::Max, Level::Max), None);
        // The ceiling stops the climb.
        assert_eq!(
            next_level(Level::Lite, Level::Balanced),
            Some(Level::Balanced)
        );
        assert_eq!(next_level(Level::Balanced, Level::Balanced), None);
        assert_eq!(next_level(Level::Lite, Level::Lite), None);
    }
}
