//! One agent turn: run, keep the session, and read the result file.

use super::{Cancelled, Job, Resolved, UsageLimited, blocked};
use crate::{
    agent::{Agent, AgentEvent, Turn, TurnResult, Workplace},
    agents::DEFAULT_ACCOUNT_PREFIX,
    contract::{self, Report, StepReport},
    db::SessionTotals,
    login,
    process::Exit,
    process::tail,
    settings::GuardInput,
    site::Site,
};
use anyhow::Result;
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    pin::Pin,
};

/// How many times a turn that ran out of time is resumed before the ticket
/// stops.
const MAX_TIMEOUT_RESUMES: u32 = 2;

/// How many times an agent that wrote no valid result file is asked for it.
const MAX_RESULT_REMINDERS: u32 = 2;

/// Told to an agent that works on after a step left part of the issue out.
pub(super) const LEFT_OUT: &str = "An earlier step reported that part of the issue is left out.";

/// Whose session a turn runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    /// The ticket's own session, resumed and kept.
    Ticket,
    /// A separate session, for example an independent reviewer.
    Separate,
}

fn event_payload(event: &AgentEvent) -> Option<(&'static str, serde_json::Value)> {
    match event {
        AgentEvent::Session(id) => Some(("AGENT_SESSION", json!({ "session": id }))),
        AgentEvent::Tool { name, input, id } => {
            let mut payload = json!({ "tool": name });
            if !input.is_empty() {
                payload["input"] = json!(input);
            }
            if let Some(id) = id {
                payload["tool_use_id"] = json!(id);
            }
            Some(("AGENT_TOOL", payload))
        }
        AgentEvent::Retry(notice) => Some(("AGENT_RETRY", json!({ "notice": tail(notice, 500) }))),
        AgentEvent::Text(text) => Some(("AGENT_TEXT", json!({ "text": text }))),
        AgentEvent::McpFailed { server, status } => Some((
            "MCP_SERVER_FAILED",
            json!({ "server": server, "reason": mcp_failure(server, status) }),
        )),
        AgentEvent::ToolResult { .. } | AgentEvent::Finished => None,
    }
}

/// Why the CLI could not reach `server`. The gateway reaches every server
/// while Wanaku is on, and a turn never falls back to the servers' own
/// addresses, which would skip the audit.
fn mcp_failure(server: &str, status: &str) -> String {
    if server == crate::wanaku::GATEWAY_KEY {
        return format!(
            "the agent's CLI reports the Wanaku gateway {status}: no MCP server reaches this turn; check that Wanaku is running (the MCP page says whether it answers)"
        );
    }
    format!(
        "the agent's CLI reports it {status}; open the server on the MCP page and press Test to see why"
    )
}

/// Whether `resolved` signs in with an account of its own on a remote host,
/// where the CLI's own sign-in is all there is.
pub(super) fn names_account_on_host(site: &dyn Site, resolved: &Resolved) -> bool {
    site.host().is_some()
        && resolved.profile.is_some()
        && !resolved.account.starts_with(DEFAULT_ACCOUNT_PREFIX)
}

/// What the agent last said about retrying, to explain a turn that never ended.
fn last_notice(result: &TurnResult) -> String {
    result
        .retry
        .as_deref()
        .map(|n| format!(" (it last said: {})", one_line(n, 300)))
        .unwrap_or_default()
}

/// The first line of `text`, cut to about `limit` bytes, for the log.
fn one_line(text: &str, limit: usize) -> String {
    let line = text.lines().next().unwrap_or_default();
    let end = (0..=limit.min(line.len()))
        .rev()
        .find(|i| line.is_char_boundary(*i))
        .unwrap_or(0);
    if end < text.len() {
        format!("{}…", &line[..end])
    } else {
        line.to_owned()
    }
}

impl<'s> Job<'s> {
    /// Where a turn of this ticket runs, what it goes without, and who its
    /// commits are by.
    async fn place<'a>(
        &self,
        cwd: &'a std::path::Path,
        without: Vec<String>,
    ) -> Result<Workplace<'a>>
    where
        's: 'a,
    {
        Ok(Workplace {
            site: self.svc.workspace.site(),
            cwd,
            timeout: self.timeout.unwrap_or(self.project.step_timeout.0),
            idle: Some(self.project.idle_timeout.0).filter(|d| !d.is_zero()),
            report: Some(contract::RESULT_FILE),
            cancel: self.cancel.clone(),
            without,
            env: self.author_env().await?,
        })
    }
}

impl Job<'_> {
    /// The settings `agent` runs with, once its account may run on this
    /// project. A refused account blocks the ticket before anything runs.
    fn allowed(&self, agent: &str, session: Option<&str>) -> Result<Box<Resolved>> {
        let resolved = self.resolved(agent, session)?;
        if names_account_on_host(self.site(), &resolved) {
            return Err(blocked(format!(
                "agent {agent} cannot run here: hosts use the CLI's own sign-in, \
                 and its profile names an account"
            )));
        }
        if let Some(why) = self.svc.account_refusal(self.project, &resolved.account)? {
            self.event(
                "ACCOUNT_NOT_ALLOWED",
                &json!({ "agent": agent, "account": resolved.account,
                         "repo": self.project.repo, "reason": why }),
            )?;
            return Err(blocked(format!("agent {agent} cannot run here: {why}")));
        }
        Ok(Box::new(resolved))
    }

    /// The variables the agents of this ticket do not get: the daemon's own
    /// tokens (`withheld_tokens`), whoever set them, the web page included.
    /// Amaru makes its GitHub and tracker calls itself, pushes the branch and
    /// opens the pull request (the prompts tell the agent not to), so a coding
    /// turn does not need them. A turn that writes tests for another repository
    /// keeps the GitHub tokens, and only those, to drive `gh`. This is no
    /// sandbox (see `secrets`): the project's checks still run with the
    /// daemon's environment, and a failed check's output reaches the agent.
    /// Other secrets stored on the web page stay, since a project's build may
    /// need them.
    fn withheld(&self) -> Vec<String> {
        self.svc.withheld_tokens(self.tested_repo().is_some())
    }

    /// Run one turn of the CLI. A login without usage left fails it with
    /// [`UsageLimited`]: before the CLI starts when the limit is known.
    async fn run_agent(
        &mut self,
        agent_name: &str,
        prompt: &str,
        session: Option<&str>,
        mode: Session,
    ) -> Result<TurnResult> {
        let resolved = self.allowed(agent_name, session)?;
        self.can_be_read_only(agent_name, resolved.settings.driver)?;
        self.within_limit(agent_name, &resolved)?;
        let agent = Agent::new(resolved.settings.clone());
        let cut_off = self.cut_off(session)?;
        let prompt = if cut_off {
            self.after_restart(prompt, session)?
        } else {
            prompt.to_owned()
        };
        // Boxed: a running process is large, and every step holds this future.
        // Its type is erased: the compiler gives up on one nested this deep.
        let run: Pin<Box<dyn Future<Output = Result<TurnResult>> + Send + '_>> =
            Box::pin(self.launch(agent_name, &agent, (&prompt, session), mode));
        let result = match run.await {
            Ok(result) => result,
            Err(e) => {
                self.record_failed_start(&e, session, cut_off)?;
                return Err(e);
            }
        };
        self.record_turn(agent_name, &result, session, cut_off)?;
        self.learn_of_login(agent_name, &resolved, &result)?;
        self.started_read_only(resolved.settings.driver, &result)?;
        Ok(result)
    }

    /// Keep what the end of a turn tells of the login it ran on: that it works,
    /// or, as an error, that it has no usage left.
    fn learn_of_login(
        &self,
        agent_name: &str,
        resolved: &Resolved,
        result: &TurnResult,
    ) -> Result<()> {
        if result.succeeded() {
            // The proof that its credentials work, also after a sign-in in a
            // terminal, which nothing else shows without a fingerprint. An agent
            // that is not ready gets no tickets, so it takes a turn of another
            // agent on the login, or a second opinion.
            let used = login::cloud_fingerprint(&resolved.settings);
            let sign_ins = &self.svc.sign_ins;
            sign_ins.accepted(&resolved.login(), used.as_deref());
        }
        if let Some(hit) = result.limited() {
            let worked = result.session_id.clone().filter(|_| result.worked());
            self.hit_limit(agent_name, resolved, hit, worked)?;
        }
        Ok(())
    }

    /// Start the CLI and follow it to its end.
    async fn launch(
        &mut self,
        agent_name: &str,
        agent: &Agent,
        (prompt, session): (&str, Option<&str>),
        mode: Session,
    ) -> Result<TurnResult> {
        let without = self.withheld();
        let mcp = self.mcp_servers(agent_name, agent, session, &without)?;
        let cwd = self.turn_cwd()?;
        let mcp = self
            .mcp_off_tracked_files(agent, self.site(), &cwd, mcp)
            .await?;
        let place = self.place(&cwd, without).await?;
        let read_only = self.read_only(&cwd);
        let how = session.map_or_else(|| "new session".to_owned(), |s| format!("session {s}"));
        self.log(&format!("{agent_name} turn started ({how})"));
        self.record_prompt(prompt, session);
        let (mut notice, mut open) = (String::new(), None);
        let result = agent
            .run(
                &Turn {
                    prompt,
                    session,
                    mcp: mcp.as_ref(),
                    read_only: read_only.as_ref(),
                },
                place,
                &mut |event| {
                    self.note(agent_name, &mut notice, event);
                    if mode == Session::Ticket {
                        self.keep_early(agent_name, &mut open, event);
                    }
                },
            )
            .await;
        self.close_read_only(&cwd).and(result)
    }

    /// Keep the session of a running turn once the agent runs a tool in it, so
    /// that a restart of the daemon resumes it. Not before: a turn refused for
    /// its usage limit opens a session too, and does no work in it. `open` is
    /// the session the CLI named and that is not kept yet.
    fn keep_early(&mut self, agent: &str, open: &mut Option<String>, event: &AgentEvent) {
        match event {
            AgentEvent::Session(id) => *open = Some(id.clone()),
            AgentEvent::Tool { .. } => {
                let Some(session) = open.take() else { return };
                // The turn goes on, and keeps its session when it ends.
                if let Err(e) = self.adopt_session(agent, &session) {
                    self.log(&format!("cannot keep the running session: {e:#}"));
                }
            }
            _ => {}
        }
    }

    /// What this call cost on its own. A CLI that reports the session's
    /// running totals (Claude Code on `--resume`) gets the totals last
    /// recorded for the resumed `session` taken off.
    fn turn_cost(&self, result: &TurnResult, session: Option<&str>) -> TurnCost {
        if !result.session_totals {
            return TurnCost {
                cost_usd: result.cost_usd,
                api_ms: result.duration_ms,
                session: None,
            };
        }
        let before = match session.map(|s| self.svc.store.session_totals(s)) {
            None | Some(Ok(None)) => SessionTotals::default(),
            Some(Ok(Some(before))) => before,
            // Only the cost figures are at stake: the turn records the
            // session's total, as before, and goes on.
            Some(Err(e)) => {
                self.log(&format!("cannot read the session's cost so far: {e:#}"));
                SessionTotals::default()
            }
        };
        TurnCost {
            cost_usd: own_share(result.cost_usd, before.cost_usd),
            api_ms: own_share(result.duration_ms, before.api_ms),
            session: Some(SessionTotals {
                cost_usd: result.cost_usd,
                api_ms: result.duration_ms,
            }),
        }
    }

    /// Log and record one event of a running turn. `notice` is the latest
    /// retry notice, so that one repeated every few seconds is noted once.
    fn note(&self, agent: &str, notice: &mut String, event: &AgentEvent) {
        match event {
            AgentEvent::Tool { name, .. } => {
                self.log(&format!("{agent} runs {}", one_line(name, 120)));
            }
            AgentEvent::Retry(text) if text == notice => return,
            AgentEvent::Retry(text) => {
                self.log(&format!("{agent}: {}", one_line(text, 200)));
                notice.clone_from(text);
            }
            _ => {}
        }
        if let AgentEvent::ToolResult { output, id } = event {
            let extra = json!({ "output": output });
            // The timeline only misses the tool's output; the turn goes on.
            if let Err(e) = self
                .svc
                .store
                .patch_tool_event(self.ticket.id, id.as_deref(), &extra)
            {
                self.log(&format!("cannot record the tool output: {e:#}"));
            }
            return;
        }
        if let Some((kind, payload)) = event_payload(event) {
            self.note_event(kind, &payload);
        }
    }

    /// Log the end of an agent turn, which resumed `session` if any, and
    /// record it as an event.
    /// `cut_off` says that a restart had cut off the turn before it in the
    /// session: a turn refused for its usage limit leaves that as it was.
    fn record_turn(
        &self,
        agent: &str,
        result: &TurnResult,
        session: Option<&str>,
        cut_off: bool,
    ) -> Result<()> {
        let own = &self.turn_cost(result, session);
        let cost = own
            .cost_usd
            .map(|c| format!(", ${c:.2}"))
            .unwrap_or_default();
        let turns = result
            .turns
            .map(|t| format!(", {t} turns"))
            .unwrap_or_default();
        let exit = result
            .exit
            .as_ref()
            .map_or_else(|| "no exit".to_owned(), |e| format!("{e:?}"));
        self.log(&format!("{agent} turn ended ({exit}{turns}{cost})"));
        self.event(
            "AGENT_TURN",
            &json!({ "exit": format!("{:?}", result.exit), "error": result.is_error,
                     "session": result.session_id, "resumed": session,
                     "worked": result.took_up_prompt(),
                     "cut_off": cut_off && result.limited().is_some() && !result.worked(),
                     "cost_usd": own.cost_usd,
                     "session_cost_usd": own.session.and_then(|s| s.cost_usd),
                     "turns": result.turns,
                     "input_tokens": result.input_tokens,
                     "output_tokens": result.output_tokens }),
        )?;
        self.record_cost(agent, result, own);
        Ok(())
    }

    /// Save a cost record for this turn: its own cost and API time, and the
    /// session's running totals when the CLI reports them. Best effort: a
    /// failure is logged but does not stop the ticket.
    fn record_cost(&self, agent: &str, result: &TurnResult, own: &TurnCost) {
        let resolved = self.resolved(agent, self.ticket.session_id.as_deref()).ok();
        let runtime = resolved
            .as_ref()
            .map_or_else(|| agent.to_owned(), |r| r.runtime.clone());
        let agent_profile = cost_profile(agent, resolved.as_ref());
        let cost = crate::db::RecordCost {
            ticket_id: Some(self.ticket.id),
            repo: self.ticket.repo.clone(),
            runtime,
            agent_profile,
            model: result.model.clone(),
            input_tokens: result.input_tokens,
            output_tokens: result.output_tokens,
            cache_tokens: result.cache_tokens,
            cost_usd: own.cost_usd,
            turns: result.turns.and_then(|t| u32::try_from(t).ok()),
            duration_secs: own.api_ms.map_or(0, |ms| ms / 1000),
            session_id: result.session_id.clone(),
            session_cost_usd: own.session.and_then(|s| s.cost_usd),
            session_api_ms: own.session.and_then(|s| s.api_ms),
        };
        if let Err(e) = self.svc.store.record_cost(&cost) {
            self.log(&format!("cannot save session cost: {e:#}"));
        }
    }

    /// Record the prompt as timeline events. When the prompt has a system
    /// part (role or profile, joined by `\n\n---\n\n`), it goes into a
    /// separate `SYSTEM_PROMPT` event so the timeline shows both. The other one
    /// names the session the turn resumes (`Store::turn_cut_off`).
    fn record_prompt(&self, prompt: &str, session: Option<&str>) {
        if let Some(pos) = prompt.rfind("\n\n---\n\n") {
            let system = &prompt[..pos];
            let user = &prompt[pos + 7..];
            self.note_event("SYSTEM_PROMPT", &json!({ "prompt": system }));
            self.note_event(
                "AGENT_PROMPT",
                &json!({ "prompt": user, "session": session }),
            );
        } else {
            self.note_event(
                "AGENT_PROMPT",
                &json!({ "prompt": prompt, "session": session }),
            );
        }
    }

    /// `prompt` for a turn in the ticket's session, as it is when there is
    /// one. A turn that starts a session, as after an escalation (#31), also
    /// gets the issue and the branch so far, and the escalation's handover
    /// note. Appended, so that an installation's own template carries it too.
    pub(super) async fn fresh_prompt(&mut self, prompt: String) -> Result<String> {
        if self.ticket.session_id.is_some() {
            return Ok(prompt);
        }
        let handover = self.escalation_handover().await?;
        self.context_pack(&(prompt + &handover)).await
    }

    /// The prompt that rebuilds context when a session cannot be resumed.
    /// The commit subjects and file names may be someone else's (an adopted
    /// branch, a contributor's commits taken in), so they are shown only when
    /// the prompt guard passes them.
    pub(super) async fn context_pack(&mut self, prompt: &str) -> Result<String> {
        Box::pin(self.screen_subject()).await?;
        let (log, stat) = self
            .svc
            .workspace
            .summary(&self.worktree()?, &self.base_ref()?)
            .await?;
        let both = format!("{log}\n{stat}");
        let shown = both.trim().is_empty()
            || Box::pin(self.passes_optional(
                GuardInput::Review,
                "the commit subjects and changed files of the branch",
                &both,
            ))
            .await?;
        let (log, stat) = if shown {
            (log, stat)
        } else {
            let withheld = "(withheld by the prompt guard)".to_owned();
            (withheld.clone(), withheld)
        };
        let mut vars = self.issue_vars();
        vars.extend([("log".to_owned(), log), ("stat".to_owned(), stat)]);
        Ok(format!(
            "{}{}{prompt}",
            self.svc.prompts.text("context", &as_refs(&vars)),
            self.conversation_so_far()?
        ))
    }

    /// For a discussion that starts a new session (its agent was switched, or
    /// the CLI lost the session): the person's messages the old session had,
    /// and the agent's replies to them in every run, oldest first. The new
    /// session would know neither: the messages went into the old session's
    /// prompts only, and a reopened discussion's run has no earlier steps.
    /// The messages are the person's own words, which the guard does not
    /// screen; the replies are summaries the agent wrote. Empty otherwise.
    fn conversation_so_far(&self) -> Result<String> {
        if !self.ticket.is_discussion() {
            return Ok(String::new());
        }
        let store = &self.svc.store;
        let mut said: Vec<(String, String)> = store
            .delivered_guidance(self.ticket.id)?
            .into_iter()
            // Without the messages this turn's prompt gives as directions:
            // they are marked as delivered already.
            .filter(|g| !self.delivered.contains(&g.id))
            .map(|g| (g.at, format!("**The person:** {}", g.text.trim())))
            .collect();
        said.extend(self.replies_so_far()?);
        if said.is_empty() {
            return Ok(String::new());
        }
        said.sort_by(|a, b| a.0.cmp(&b.0));
        let lines: Vec<String> = said.into_iter().map(|(_, line)| line).collect();
        Ok(format!(
            "\n## The conversation so far\n\nThis session is new. What the person wrote and \
             what you replied before it, oldest first; the topic is above:\n\n{}\n\n",
            lines.join("\n\n")
        ))
    }

    /// The agent's replies in every run of the ticket, by when each ended.
    fn replies_so_far(&self) -> Result<Vec<(String, String)>> {
        let store = &self.svc.store;
        let query = crate::db::RunQuery {
            ticket: Some(self.ticket.id),
            limit: 100,
            ..crate::db::RunQuery::default()
        };
        let mut replies = Vec::new();
        for run in store.runs(&query)?.0 {
            for step in store.steps(run.id)? {
                let (Some(at), Some(outcome)) = (step.finished_at, step.outcome) else {
                    continue;
                };
                let summary = outcome.summary.trim();
                if step.agent.is_some() && !summary.is_empty() {
                    replies.push((at, format!("**You replied:** {summary}")));
                }
            }
        }
        Ok(replies)
    }

    /// Screen the title and body the context pack shows, as `prepare_input`
    /// does: not every turn that starts a session ran it first, such as the
    /// first fix turn of an adopted pull request. A pull request's text, also
    /// a backport's, is review text; an issue's is issue text. Text it passed
    /// already is remembered and costs no second guard run.
    async fn screen_subject(&mut self) -> Result<()> {
        if self.ticket.is_discussion() {
            // A person wrote its title and topic directly on the page, as
            // guidance: `prepare_input` leaves them unscreened too.
            return Ok(());
        }
        let input = if self.ticket.on_pull() {
            GuardInput::Review
        } else {
            GuardInput::Issue
        };
        let text = format!("{}\n\n{}", self.ticket.title, self.ticket.body);
        self.screen_or_block(input, "what the ticket works on", &text)
            .await
    }

    /// The settings `agent` runs with in the ticket's session, and the login
    /// its sign-in is kept under.
    fn settings_and_login(&self, agent: &str) -> Result<(crate::settings::AgentSettings, String)> {
        let resolved = self.resolved(agent, self.ticket.session_id.as_deref())?;
        Ok((resolved.settings.clone(), resolved.login()))
    }

    /// After a failed turn, ask the CLI whether it is still signed in. A
    /// signed-out agent is not the ticket's fault: the error is not a block,
    /// and the scheduler starts the ticket again once the agent signs in.
    async fn signed_in(&self, agent: &str, result: &TurnResult) -> Result<()> {
        if result.succeeded() || result.exit == Some(Exit::Cancelled) {
            return Ok(());
        }
        let (settings, login) = self.settings_and_login(agent)?;
        // Asked where the turn ran, and kept under the host's key there.
        let key = crate::scheduler::sign_in_key(self.site().host(), agent);
        let found = login::readiness_at(self.site(), &settings).await?;
        let detail = if found.ready {
            // The status command can still report a cloud runtime as configured
            // after its credentials stop working. An auth error in the turn's
            // output is the proof they were rejected: treat it as a sign-out,
            // so the failure waits for a sign-in instead of being retried,
            // counted as a ticket error, or mistaken for a lost session. The
            // rejection is sticky until the credentials change, so the next
            // scheduler poll's presence check cannot undo it right away.
            let Some(detail) =
                login::auth_failure(&result.text).or_else(|| login::auth_failure(&result.stderr))
            else {
                return Ok(());
            };
            self.svc
                .sign_ins
                .reject(&key, &login, detail.clone(), found.cloud_fingerprint);
            detail
        } else {
            self.found_signed_out(&key, &login, found)
        };
        self.svc.tell_sign_ins();
        let detail = detail.lines().next().unwrap_or_default();
        self.tell_signed_out(agent, detail)?;
        anyhow::bail!("agent {agent} is not signed in: {detail}")
    }

    /// Record that `agent` is signed out, and the account to sign in to when the
    /// ticket's session uses another one than `agent` has now: the agent itself can
    /// be signed in. The account's name is for the page only, and not part of the
    /// error, which can end up on the issue.
    fn tell_signed_out(&self, agent: &str, detail: &str) -> Result<()> {
        let mut detail = detail.to_owned();
        if let Some(session) = self.svc.other_login(agent, &self.ticket)? {
            detail = self.svc.session_detail(&session, &detail)?;
        }
        let what = json!({ "agent": agent, "detail": detail });
        self.event("AGENT_SIGNED_OUT", &what)
    }

    /// Keep that `agent` is signed out, and say why. The kept answer about its
    /// `login` is about the sign-in as it was.
    fn found_signed_out(&self, agent: &str, login: &str, found: login::Readiness) -> String {
        let detail = found.detail.clone();
        self.svc.sign_ins.record(agent, login, found);
        self.svc.sign_ins.forget_account(login);
        detail
    }

    /// What `agent` runs with. The ticket's own session keeps the runtime,
    /// account and model it started with.
    pub(super) fn resolved(&self, agent: &str, session: Option<&str>) -> Result<Resolved> {
        let own = session.is_some() && self.ticket.session_agent.as_deref() == Some(agent);
        let pin = self.ticket.session_pin.as_deref().filter(|_| own);
        self.svc.resolve_pinned(agent, pin, self.site().host())
    }

    /// The agent whose session the ticket has: a session from before
    /// tickets could change agents is the project's configured agent's.
    fn session_owner(&self) -> String {
        self.ticket
            .session_agent
            .clone()
            .unwrap_or_else(|| self.project.agent.clone())
    }

    /// Run the first try of a turn, in the ticket's session when `agent`
    /// can resume it; returns the session it resumed. Another agent cannot
    /// resume it: the operator switched the ticket to `agent`, which starts
    /// a new session with the work so far.
    async fn first_try(
        &mut self,
        agent: &str,
        prompt: &str,
        mode: Session,
    ) -> Result<(TurnResult, Option<String>)> {
        let session = match mode {
            Session::Ticket => self.ticket.session_id.clone(),
            Session::Separate => None,
        };
        let owner = self.session_owner();
        if session.is_none() || owner == agent {
            let result = Box::pin(self.run_agent(agent, prompt, session.as_deref(), mode)).await?;
            return Ok((result, session));
        }
        self.event(
            "AGENT_SWITCHED",
            &json!({ "from": owner, "to": agent, "session": session }),
        )?;
        self.log(&format!("switching from {owner} to {agent}"));
        let fresh = self.context_pack(prompt).await?;
        let result = Box::pin(self.run_agent(agent, &fresh, None, mode)).await?;
        Ok((result, None))
    }

    /// Whether a restart of the daemon cut off the last turn in `session`.
    fn cut_off(&self, session: Option<&str>) -> Result<bool> {
        match session {
            Some(session) => self.svc.store.turn_cut_off(self.ticket.id, session),
            None => Ok(false),
        }
    }

    /// `prompt` with the note that a restart cut the last turn off. The task
    /// stays in it: a review may have brought more feedback in the meantime.
    fn after_restart(&self, prompt: &str, session: Option<&str>) -> Result<String> {
        self.log("a restart cut the agent's last turn off: resuming its session");
        self.event("TURN_RESUMED_AFTER_RESTART", &json!({ "session": session }))?;
        let note = self.svc.prompts.text("interrupted", &[]);
        Ok(format!("{}\n\n{note}", prompt.trim_end()))
    }

    /// Record the end of a turn whose CLI could not be run, so that it does not
    /// read as one that a restart cut off.
    fn record_failed_start(
        &self,
        error: &anyhow::Error,
        session: Option<&str>,
        cut_off: bool,
    ) -> Result<()> {
        self.event(
            "AGENT_TURN",
            &json!({ "exit": "None", "error": format!("{error:#}"), "worked": false,
                     "resumed": session, "cut_off": cut_off }),
        )
    }

    async fn attempt(&mut self, agent: &str, prompt: &str, mode: Session) -> Result<TurnResult> {
        let (mut result, session) = self.first_try(agent, prompt, mode).await?;
        self.signed_in(agent, &result).await?;
        let lost_session =
            session.is_some() && !result.succeeded() && result.exit == Some(Exit::Code(1));
        if lost_session {
            self.event("SESSION_LOST", &json!({ "stderr": result.stderr }))?;
            let fresh = self.context_pack(prompt).await?;
            result = Box::pin(self.run_agent(agent, &fresh, None, mode)).await?;
            self.signed_in(agent, &result).await?;
        }
        if mode == Session::Ticket {
            result = Box::pin(self.outlast(agent, result)).await?;
        }
        // Keep the session even when the turn failed: whatever runs next,
        // a retry or a human unblock, resumes the session the agent was in.
        if mode == Session::Ticket
            && let Some(session) = &result.session_id
        {
            // One that failed before the agent did anything leaves the ticket as
            // it was: the guidance in its prompt goes with the next try.
            if result.took_up_prompt() || self.delivered.is_empty() {
                self.keep_session(agent, session)?;
            }
        }
        self.judge(&result)?;
        Ok(result)
    }

    /// Make `session` of `agent` the ticket's, for its next turn to resume.
    pub(super) fn keep_session(&mut self, agent: &str, session: &str) -> Result<()> {
        // The session has what was in the prompt.
        self.delivered.clear();
        self.adopt_session(agent, session)
    }

    /// As [`Self::keep_session`], while the turn may still lose the session: the
    /// guidance in its prompt is not settled yet.
    fn adopt_session(&mut self, agent: &str, session: &str) -> Result<()> {
        let fresh = self.ticket.session_id.as_deref() != Some(session)
            || self.ticket.session_agent.as_deref() != Some(agent)
            || self.ticket.session_pin.is_none();
        if fresh {
            self.ticket.session_pin = Some(Box::new(self.new_pin(agent)?));
        }
        self.ticket.session_id = Some(session.to_owned());
        self.ticket.session_agent = Some(agent.to_owned());
        self.save()
    }

    /// A turn of the ticket's session that ran out of time is resumed, up to
    /// `MAX_TIMEOUT_RESUMES` times: the agent commits what is ready and goes
    /// on, as an engineer would after an interruption. When the agent never did
    /// anything, guidance in the prompt goes with the next try, and the ticket
    /// has the session it had before.
    async fn outlast(&mut self, agent: &str, result: TurnResult) -> Result<TurnResult> {
        let ticket = &self.ticket;
        let before = (ticket.session_id.clone(), ticket.session_agent.clone());
        let pin = ticket.session_pin.clone();
        let result = Box::pin(self.resume_in_time(agent, result)).await;
        let took_up = matches!(&result, Ok(r) if r.took_up_prompt());
        if !took_up && !self.delivered.is_empty() && self.ticket.session_id != before.0 {
            (self.ticket.session_id, self.ticket.session_agent) = before;
            self.ticket.session_pin = pin;
            self.save()?;
        }
        result
    }

    async fn resume_in_time(&mut self, agent: &str, mut result: TurnResult) -> Result<TurnResult> {
        let mut resumes = 0;
        while result.exit == Some(Exit::TimedOut) && resumes < MAX_TIMEOUT_RESUMES {
            let Some(session) = result.session_id.clone() else {
                break;
            };
            resumes += 1;
            // The resumed turn may hit a usage limit before it does anything.
            if result.took_up_prompt() {
                self.keep_session(agent, &session)?;
            } else {
                self.adopt_session(agent, &session)?;
            }
            let limit = self.project.step_timeout.to_string();
            self.log(&format!("the agent ran out of time ({limit}): resuming it"));
            self.event(
                "TIMEOUT_RESUMED",
                &json!({ "timeout": limit, "round": resumes }),
            )?;
            let prompt = self.svc.prompts.render("timeout", &[("timeout", &limit)]);
            result =
                Box::pin(self.run_agent(agent, &prompt, Some(&session), Session::Ticket)).await?;
            // Before the sign-in check, which can fail a turn that did work.
            if result.took_up_prompt()
                && let Some(session) = &result.session_id
            {
                self.keep_session(agent, session)?;
            }
            self.signed_in(agent, &result).await?;
        }
        Ok(result)
    }

    /// Turn a failed run into the right stop.
    fn judge(&self, result: &TurnResult) -> Result<()> {
        match result.exit {
            Some(Exit::Cancelled) => Err(Cancelled.into()),
            // Kimi Code and Grok Build name their session only at the end of a turn.
            Some(Exit::TimedOut) if result.session_id.is_none() => Err(blocked(format!(
                "the agent did not finish within {}, and could not be resumed: its CLI had not named a session yet{}",
                self.project.step_timeout,
                last_notice(result)
            ))),
            Some(Exit::TimedOut) => Err(blocked(format!(
                "the agent did not finish within {}, even after being resumed {MAX_TIMEOUT_RESUMES} times{}",
                self.project.step_timeout,
                last_notice(result)
            ))),
            // Not blocked: the daemon retries in the same session, which is
            // what gets an agent past a dropped connection, and blocks the
            // ticket after a few stalls in a row.
            Some(Exit::Stalled) => Err(anyhow::anyhow!(
                "the agent made no progress for {} and was stopped{}",
                self.project.idle_timeout,
                last_notice(result)
            )),
            _ if !result.succeeded() => {
                let detail = if result.text.is_empty() {
                    &result.stderr
                } else {
                    &result.text
                };
                // Not blocked either: a crash or an error the CLI reports is
                // most often passing (a network or API error), so the
                // scheduler retries it after a pause and blocks the ticket
                // only when it keeps failing.
                Err(anyhow::anyhow!("the agent failed: {}", tail(detail, 1_000)))
            }
            _ => Ok(()),
        }
    }

    /// Run a turn and return the validated result file.
    pub(super) async fn turn(
        &mut self,
        agent: &str,
        prompt: &str,
        mode: Session,
    ) -> Result<Report> {
        self.know_the_source().await?;
        let mut prompt = self.with_role(prompt, mode);
        if mode == Session::Ticket && self.left_out()? {
            prompt.push_str(&format!(
                "\n{LEFT_OUT} Report \"complete\": true only if that part is done too.\n"
            ));
        }
        let report = self
            .turn_reading(
                agent,
                &prompt,
                mode,
                contract::Reader::Result(contract::read),
            )
            .await?;
        Ok(self.with_files(report))
    }

    /// Whether a step of the ticket's current run left part of the issue out.
    fn left_out(&self) -> Result<bool> {
        let Some(run) = self.ticket.partial_in else {
            return Ok(false);
        };
        let active = self.svc.store.active_run(self.ticket.id)?;
        Ok(active.is_some_and(|r| r.id == run))
    }

    /// Run a turn of a session of its own in `dir`, a worktree that is not
    /// the ticket's (the temporary worktree of a merge of its parents), and
    /// return the result file. Nothing of the ticket's session is kept.
    pub(super) async fn turn_in(
        &mut self,
        dir: std::path::PathBuf,
        agent: &str,
        prompt: &str,
    ) -> Result<Report> {
        let saved = self.turn_dir.replace(dir);
        let report = self
            .turn_reading(
                agent,
                prompt,
                Session::Separate,
                contract::Reader::Result(contract::read),
            )
            .await;
        self.turn_dir = saved;
        report
    }

    /// Refuse a turn in `dir` before the agent starts, for the reasons any
    /// turn would: an account this project may not use, an `attribution`
    /// that names a GitHub account that does not exist, or remotes that
    /// cannot be set there. A caller that takes a turn that stopped for work
    /// left undone runs this first, so that a refusal is not taken for one.
    pub(super) async fn can_turn_in(&mut self, dir: &std::path::Path, agent: &str) -> Result<()> {
        self.allowed(agent, None)?;
        // GitHub is asked once for each login while the daemon runs.
        self.author_env().await?;
        let saved = self.turn_dir.replace(dir.to_path_buf());
        let ready = self.ensure_remotes().await;
        self.turn_dir = saved;
        ready
    }

    /// Where a turn runs: the ticket's worktree, unless `turn_in` runs it
    /// elsewhere.
    fn turn_cwd(&self) -> Result<std::path::PathBuf> {
        match &self.turn_dir {
            Some(dir) => Ok(dir.clone()),
            None => self.worktree(),
        }
    }

    /// Run a workflow step's turn and return its validated step report.
    /// The role comes from the step's profile, not the engineer's prompt.
    pub(super) async fn step_turn(
        &mut self,
        agent: &str,
        prompt: &str,
        mode: Session,
    ) -> Result<StepReport> {
        let report = self
            .turn_reading(
                agent,
                prompt,
                mode,
                contract::Reader::Result(contract::read_step),
            )
            .await?;
        self.remember_files(&report.files);
        Ok(report)
    }

    /// A triage turn (#29): a separate session that reads a contract-2 result
    /// with the effort it judged. A missing field is challenged through the
    /// same re-ask path as a missing result.
    pub(super) async fn triage_turn(&mut self, agent: &str, prompt: &str) -> Result<StepReport> {
        let report = self
            .turn_reading(
                agent,
                prompt,
                Session::Separate,
                contract::Reader::Result(contract::read_triage),
            )
            .await?;
        self.remember_files(&report.files);
        Ok(report)
    }

    /// A review-triage turn (#30): a separate session that judges how much
    /// review a change needs and reads a contract-2 result with its `level`.
    pub(super) async fn review_triage_turn(
        &mut self,
        agent: &str,
        prompt: &str,
    ) -> Result<StepReport> {
        let report = self
            .turn_reading(
                agent,
                prompt,
                Session::Separate,
                contract::Reader::Result(contract::read_review_triage),
            )
            .await?;
        self.remember_files(&report.files);
        Ok(report)
    }

    /// A planner turn (#29): a separate session that reads a contract-2 result
    /// with the plan it wrote.
    pub(super) async fn plan_turn(&mut self, agent: &str, prompt: &str) -> Result<StepReport> {
        let report = self
            .turn_reading(
                agent,
                prompt,
                Session::Separate,
                contract::Reader::Result(contract::read_step),
            )
            .await?;
        self.remember_files(&report.files);
        Ok(report)
    }

    /// A reviewer's turn on a pull request: a separate session that reads its
    /// review and verdict.
    pub(super) async fn review_turn(
        &mut self,
        agent: &str,
        prompt: &str,
    ) -> Result<contract::Reviewed> {
        self.turn_reading(
            agent,
            prompt,
            Session::Separate,
            contract::Reader::Review(contract::read_review),
        )
        .await
    }

    /// Run a turn and read its result file with `read`, asking the agent
    /// again when the file is missing or invalid. A turn stopped by a usage
    /// limit leaves the ticket as it was, or with the session it worked in.
    async fn turn_reading<T>(
        &mut self,
        agent: &str,
        prompt: &str,
        mode: Session,
        read: contract::Reader<T>,
    ) -> Result<T> {
        let ran = self.turn_and_read(agent, prompt, mode, read).await;
        match &ran {
            Ok(_) => self.drop_handover(prompt).await?,
            Err(e) => match e.downcast_ref::<UsageLimited>() {
                Some(limited) => self.keep_after_limit(agent, mode, limited)?,
                None => self.take_back_guidance()?,
            },
        }
        self.delivered.clear();
        ran
    }

    async fn turn_and_read<T>(
        &mut self,
        agent: &str,
        prompt: &str,
        mode: Session,
        read: contract::Reader<T>,
    ) -> Result<T> {
        let (worktree, prompt) = self.prepare_turn(agent, prompt, mode).await?;
        let first = self.attempt(agent, &prompt, mode).await?;
        let mut error = match contract::load(self.site(), &worktree, read).await? {
            Ok(report) => return Ok(report),
            Err(error) => error,
        };
        let session = first.session_id.clone();
        for _ in 0..MAX_RESULT_REMINDERS {
            let ask = self
                .svc
                .prompts
                .render("missing_result", &[("error", &format!("{error:#}"))]);
            let retry = Box::pin(self.run_agent(agent, &ask, session.as_deref(), mode)).await?;
            self.signed_in(agent, &retry).await?;
            match contract::load(self.site(), &worktree, read).await? {
                Ok(report) => return Ok(report),
                Err(e) => error = e,
            }
        }
        Err(blocked(format!(
            "the agent did not report its result: {error:#}{}",
            self.no_result_hint()
        )))
    }

    /// Make the worktree ready for a turn of `agent`: its remotes, no result
    /// left from an earlier turn, and the context where the agent runs. The
    /// worktree, and the prompt with the agent's profile.
    async fn prepare_turn(
        &mut self,
        agent: &str,
        prompt: &str,
        mode: Session,
    ) -> Result<(PathBuf, String)> {
        self.know_the_source().await?;
        let worktree = self.turn_cwd()?;
        self.ensure_remotes().await?;
        contract::clear(self.site(), &worktree).await?;
        let root = self.context_root()?;
        let prompt = self.with_profile(agent, prompt, mode, &root)?;
        self.send_context(&worktree, &root).await?;
        Ok((worktree, prompt))
    }

    /// On a remote host, copy the context staged on the server to the
    /// host's worktree; see [`super::context::send`].
    async fn send_context(&self, worktree: &Path, root: &Path) -> Result<()> {
        super::context::send(self.site(), worktree, root).await
    }

    /// The ticket's own turns while implementing start with the agent's role:
    /// what it owns and decides, and what Amaru does for it. Analysis and
    /// independent reviews are not the ticket's engineer, and get none.
    fn with_role(&self, prompt: &str, mode: Session) -> String {
        if mode != Session::Ticket || !self.ticket.goal().writes_code() {
            return prompt.to_owned();
        }
        let role = self.svc.prompts.text("role", &as_refs(&self.issue_vars()));
        format!("{}\n\n---\n\n{prompt}", role.trim_end())
    }

    /// `#42`, the Jira key, or `owner/name#42` when the tickets come from
    /// another repository, for prompts.
    pub(super) fn issue_name(&self) -> String {
        self.ticket.subject().short()
    }

    /// The other repository whose issue or pull request the ticket writes
    /// tests for: set when the ticket comes from the project's
    /// `tickets_from` and the project tests its tickets.
    pub(super) fn tested_repo(&self) -> Option<&str> {
        match &self.ticket.kind {
            crate::ticket::Kind::External(repo) if self.project.tests_for().is_some() => Some(repo),
            _ => None,
        }
    }

    /// The issue as it is now, for a ticket that follows its text. For the
    /// others, the manifest in `{{context_manifest}}` tells the agent what
    /// files to read. Comments are in those files for every tracker.
    fn latest(&self) -> String {
        let t = &self.ticket;
        if t.subject().follows_issue_text() {
            return format!(
                "The issue's description as it reads now (the comments for you to read, if any, are in `.amaru/context/`):\n\n{}",
                t.body
            );
        }
        String::new()
    }

    /// What the agent must know when the ticket's item is in another
    /// repository: that it writes the tests for it, or that it implements
    /// it here. What a backport is, or what a failed build asks for, for a ticket
    /// about one. Empty for the project's own issues.
    fn elsewhere(&self) -> String {
        if self.ticket.kind == crate::ticket::Kind::Build {
            return format!("\n\n{}", super::build::TASK);
        }
        if let Some(onto) = self.ticket.backport_to() {
            return format!(
                "\n\n{} is a merged pull request, and your work is its backport to `{onto}`: the same change on that branch, adapted only where the branch differs. Amaru opens the pull request against `{onto}`.",
                self.issue_name()
            );
        }
        let (repo, issue) = (&self.ticket.repo, self.issue_name());
        match (self.ticket.subject().external_repo(), self.tested_repo()) {
            (_, Some(from)) => format!(
                "\n\n{repo} holds the tests for {from}, and you write the tests that {issue} asks for. When {issue} is a pull request, its head is the code under test: it is normally open and not merged into {from}'s default branch, because the tests verify it before it merges. Amaru's checks build {from} from that head, and Amaru opens the pull request in {repo} that links {issue}. That the change is not merged, or that {from}'s default branch does not have it yet, is never a reason to stop, report \"blocked\" or wait for the merge."
            ),
            (Some(from), None) => format!(
                "\n\n{issue} is an issue of {from}, and its change belongs in {repo}: make it in this worktree, and do not change {from}. Amaru opens the pull request in {repo}, and it closes {issue} when it merges."
            ),
            (None, None) => String::new(),
        }
    }

    /// The rules of the project and the branch the agent's commits follow,
    /// as more items of the prompt's list: the project's rule for commit
    /// messages, and on an integration branch, that committing nothing is
    /// fine.
    fn conventions(&self, subject: &crate::ticket::Subject) -> String {
        let mut text = subject
            .commit_rule()
            .map_or_else(String::new, |rule| format!("\n- {rule}"));
        if self.ticket.on_integration() {
            text.push_str(
                "\n- The branch already merges the open pull requests this issue depends on. If the issue needs nothing more than that, commit nothing and finish: Amaru then opens a pull request that only merges them.",
            );
        }
        text
    }

    /// Placeholders that describe the ticket's issue and branch.
    pub(super) fn issue_vars(&self) -> Vec<(String, String)> {
        let t = &self.ticket;
        let subject = t.subject();
        let latest = self.latest();
        let conventions = self.conventions(&subject);
        let context_manifest = super::context::manifest(&self.context_files);
        vec![
            ("repo".into(), t.repo.clone()),
            ("source".into(), self.project.tickets_repo().to_owned()),
            ("elsewhere".into(), self.elsewhere()),
            ("number".into(), t.number.to_string()),
            ("issue".into(), self.issue_name()),
            ("work".into(), subject.noun()),
            ("latest".into(), latest),
            ("context_manifest".into(), context_manifest),
            ("conventions".into(), conventions),
            ("title".into(), t.title.clone()),
            ("body".into(), t.body.clone()),
            ("branch".into(), t.branch.clone().unwrap_or_default()),
            ("base".into(), self.base_ref().unwrap_or_default()),
        ]
    }
}

/// What one call cost, and the session's running totals after it when the
/// CLI reports them.
#[derive(Clone, Copy, Debug)]
struct TurnCost {
    cost_usd: Option<f64>,
    api_ms: Option<u64>,
    session: Option<SessionTotals>,
}

/// This call's share of a running `total`: the difference from the total
/// `before` it, or the whole total for a new session or when the total
/// went down (the CLI did not carry the session's totals over).
fn own_share<T: Copy + PartialOrd + std::ops::Sub<Output = T>>(
    total: Option<T>,
    before: Option<T>,
) -> Option<T> {
    match (total, before) {
        (Some(total), Some(before)) if total >= before => Some(total - before),
        (total, _) => total,
    }
}

/// The profile a turn's cost is recorded under: the resolved one, else the
/// profile `agent` names when it could not be resolved (deleted during the
/// turn), so its cost does not fall on the "no profile" row.
fn cost_profile(agent: &str, resolved: Option<&Resolved>) -> Option<String> {
    match resolved {
        Some(r) => r
            .profile
            .as_ref()
            .map(|p| crate::agents::profile_key(&p.id)),
        None => match crate::agents::AgentKey::parse(agent) {
            crate::agents::AgentKey::Profile(id) => Some(crate::agents::profile_key(id)),
            crate::agents::AgentKey::Runtime(_) => None,
        },
    }
}

/// Borrow owned placeholder pairs for `Prompts`.
pub(super) fn as_refs(vars: &[(String, String)]) -> Vec<(&str, &str)> {
    vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

#[cfg(test)]
mod tests {
    use super::one_line;
    use crate::agent::AgentEvent;

    #[test]
    fn a_resumed_turn_records_its_own_share() {
        use super::own_share;
        // A new session: the whole total.
        assert_eq!(own_share(Some(0.02417), None), Some(0.02417));
        assert_eq!(own_share(Some(2821_u64), None), Some(2821));
        // Resumed: the difference from the session's previous total.
        let share: f64 = own_share(Some(0.02837), Some(0.02417)).unwrap();
        assert!((share - 0.0042).abs() < 1e-9);
        assert_eq!(own_share(Some(3670_u64), Some(2821)), Some(849));
        // A smaller total: the CLI started over, so the total is this call's.
        assert_eq!(own_share(Some(0.01), Some(0.5)), Some(0.01));
        assert_eq!(own_share(Some(100_u64), Some(2821)), Some(100));
        // No total: nothing to record.
        assert_eq!(own_share(None, Some(0.5)), None);
        assert_eq!(own_share::<u64>(None, None), None);
    }

    #[test]
    fn an_unresolved_profile_keeps_its_cost() {
        assert_eq!(
            super::cost_profile("profile:gone", None).as_deref(),
            Some("profile:gone")
        );
        assert_eq!(super::cost_profile("claude", None), None);
    }

    #[test]
    fn log_lines_keep_the_first_line_only() {
        assert_eq!(one_line("cargo test", 120), "cargo test");
        assert_eq!(
            one_line("apply_patch <<EOF\n*** Begin", 120),
            "apply_patch <<EOF…"
        );
        assert_eq!(one_line("abcdef", 3), "abc…");
        assert_eq!(one_line("é", 1), "…");
    }

    #[test]
    fn agent_text_preserves_markdown_up_to_32k() {
        let markdown =
            "## Summary\n\nThis is a **long** message with [links](https://example.com).\n"
                .repeat(100);
        assert!(markdown.len() < 32_000);
        let (kind, payload) = super::event_payload(&AgentEvent::Text(markdown.clone())).unwrap();
        assert_eq!(kind, "AGENT_TEXT");
        assert_eq!(payload["text"].as_str().unwrap(), markdown);
    }
}
