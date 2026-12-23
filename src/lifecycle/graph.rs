//! Running a ticket through its project's workflow.
//!
//! The engine owns the run. It picks the next eligible step, records that
//! the step started, runs it, validates how it ended and asks the planner
//! what follows. All of this is saved before anything else happens, so a
//! restarted daemon picks the run up where it was. The agent of a step owns
//! the work inside the step and nothing else: it reports an outcome, never
//! the next step.

mod agent;
mod human;
mod publish;
mod system;

use super::{Blocked, Cancelled, Job, Services, blocked, review::release};
use crate::{
    db::Finish,
    ticket::{State, Ticket},
    workflow::{
        model::{Graph, Node, NodeKind, SystemAction},
        plan::{self, Advance, Outcome, OutcomeKind, RunStatus, Step, StepStatus},
        records::{Run, StepRun},
    },
};
use anyhow::{Context, Result};
use serde_json::json;

pub use human::{answer, promotion_blocked, request_promotion, sync_run, waits_on_page};
pub use publish::publish_stopped;

/// What running a step came to.
enum Exec {
    /// It ended; the planner decides what follows.
    Ended(Box<Outcome>),
    /// It waits for something outside the daemon: a review.
    Wait,
    /// It needs a worker slot the job does not hold, or the other way
    /// round: the step goes back to the queue and the scheduler runs it.
    Yield,
}

/// Whether the driver goes on with the next step.
enum Flow {
    Next,
    Stop,
}

/// The ticket state that shows a system step on the page and tells the scheduler
/// whether it needs a worker slot.
const fn mirror(action: SystemAction) -> State {
    match action {
        SystemAction::Plan => State::Planning,
        SystemAction::RunChecks => State::Checking,
        SystemAction::SelfReview => State::SelfReview,
        SystemAction::Publish | SystemAction::PostAnalysis | SystemAction::Promote => {
            State::Publishing
        }
        SystemAction::AwaitReview => State::AwaitingReview,
        SystemAction::AddressReview => State::AddressingReview,
    }
}

/// The graph of the version a run started with.
pub fn run_graph(svc: &Services, run: &Run) -> Result<Graph> {
    let version = svc
        .store
        .version(&run.workflow_id, run.version)?
        .with_context(|| format!("no version {} of {}", run.version, run.workflow_id))?;
    Ok(version.graph)
}

/// Start a run of a published version on a ticket, with its first steps.
pub fn start(svc: &Services, ticket: i64, workflow: &str, version: i64) -> Result<Run> {
    let graph = published(svc, workflow, version)?;
    let run = svc
        .store
        .start_run(ticket, workflow, version, &plan::start(&graph))?;
    started(svc, &run, &graph)?;
    Ok(run)
}

/// Start a run as [`start`] does for the ticket a job holds, only while
/// nobody saved the ticket since the job read it (`Store::start_run_at`).
fn start_held(svc: &Services, ticket: &Ticket, workflow: &str, version: i64) -> Result<Run> {
    let graph = published(svc, workflow, version)?;
    let first = plan::start(&graph);
    let run = svc.store.start_run_at(ticket, workflow, version, &first)?;
    started(svc, &run, &graph)?;
    Ok(run)
}

/// The graph of a published version.
fn published(svc: &Services, workflow: &str, version: i64) -> Result<Graph> {
    Ok(svc
        .store
        .version(workflow, version)?
        .filter(|v| v.published_at.is_some())
        .with_context(|| format!("{workflow} has no published version {version}"))?
        .graph)
}

/// Record a run that started, and open its first requests to a person.
fn started(svc: &Services, run: &Run, graph: &Graph) -> Result<()> {
    let (ticket, workflow, version) = (run.ticket_id, &run.workflow_id, run.version);
    svc.store.run_event(
        ticket,
        (run.id, None),
        "RUN_STARTED",
        &json!({ "workflow": workflow, "name": run.workflow_name, "version": version }),
    )?;
    human::open_for_new_steps(svc, run, graph)
}

/// The steps of a run as the planner sees them.
fn plan_steps(steps: &[StepRun]) -> Vec<Step> {
    steps.iter().map(StepRun::plan).collect()
}

/// The steps that wait for the pull request's review.
fn waiting_reviews<'a>(
    graph: &'a Graph,
    steps: &'a [StepRun],
) -> impl Iterator<Item = &'a StepRun> {
    steps.iter().filter(|s| {
        s.status == StepStatus::Waiting
            && matches!(graph.node(&s.node).map(|n| &n.kind),
                        Some(NodeKind::System(sys)) if sys.action == SystemAction::AwaitReview)
    })
}

/// What follows when `step` ends with `outcome`.
fn follow(graph: &Graph, steps: &[StepRun], step: &Step, outcome: &Outcome) -> Advance {
    let mut ended = step.clone();
    ended.status = StepStatus::Done;
    ended.outcome = Some(outcome.clone());
    let mut planned = plan_steps(steps);
    if let Some(s) = planned.iter_mut().find(|s| s.id == step.id) {
        *s = ended.clone();
    }
    plan::advance(graph, &planned, &ended)
}

impl Job<'_> {
    /// The run that drives this ticket, if a workflow does: its active run,
    /// its last run when that succeeded or when the ticket has not stopped
    /// for its end yet, or a new run of the same workflow when a person let
    /// a ticket go on after its run ended without success.
    pub(super) fn graph_run(&self) -> Result<Option<Run>> {
        let store = &self.svc.store;
        if let Some(run) = store.active_run(self.ticket.id)? {
            return Ok(Some(run));
        }
        let query = crate::db::RunQuery {
            ticket: Some(self.ticket.id),
            limit: 1,
            ..crate::db::RunQuery::default()
        };
        let Some(last) = store.runs(&query)?.0.pop() else {
            return Ok(None);
        };
        // A run that succeeded while the ticket waited (a person answered
        // its last request) ends the ticket the next time it is driven.
        if last.status == RunStatus::Succeeded {
            return Ok(Some(last));
        }
        // A run that ended while no job ran it (a person rejected a step,
        // or an answer led to an end step) stops the ticket first: the
        // job's `end_ticket` settles it. Starting over is for a person to
        // decide, after that.
        let pending = human::ending(self.svc, &last)?.is_some_and(|e| !e.stopped_since);
        if pending {
            return Ok(Some(last));
        }
        self.start_run(&last.workflow_id).map(Some)
    }

    /// Start a run of the workflow's newest published version.
    pub(super) fn start_run(&self, workflow: &str) -> Result<Run> {
        let flow = self
            .svc
            .store
            .workflow(workflow)?
            .with_context(|| format!("no workflow {workflow}"))?;
        let version = flow
            .published
            .with_context(|| format!("{} has no published version", flow.name))?;
        let run = start_held(self.svc, &self.ticket, workflow, version)?;
        self.log(&format!("runs workflow {} v{version}", flow.name));
        Ok(run)
    }

    /// Run the workflow's steps until the run waits, ends or needs another
    /// kind of worker slot.
    pub(super) async fn drive_graph(&mut self, run: Run) -> Result<()> {
        let graph = run_graph(self.svc, &run)?;
        self.svc.store.requeue_running(run.id)?;
        self.take_up(&run, &graph)?;
        loop {
            if self.is_cancelled() {
                return Box::pin(self.halt()).await;
            }
            let Some(current) = self.svc.store.run(run.id)? else {
                return Ok(());
            };
            if !current.status.is_active() {
                return Box::pin(self.end_ticket(&current)).await;
            }
            let steps = self.svc.store.steps(run.id)?;
            let planned = plan_steps(&steps);
            let Some(next) = plan::eligible(&planned).first().map(|s| (*s).clone()) else {
                return Box::pin(self.rest(&run, &graph, &steps)).await;
            };
            if let Flow::Stop = Box::pin(self.next_step(&run, &graph, &next)).await? {
                return Ok(());
            }
        }
    }

    /// What a system step does now. A step that waits for the review publishes
    /// the branch first when its base moved (`Ticket::refresh`).
    const fn acting(&self, action: SystemAction) -> SystemAction {
        match action {
            SystemAction::AwaitReview if self.ticket.refresh.is_due() => SystemAction::Publish,
            own => own,
        }
    }

    /// The ticket state that shows what a step does now.
    const fn mirror(&self, node: &Node) -> State {
        match &node.kind {
            NodeKind::System(s) => mirror(self.acting(s.action)),
            _ => State::Implementing,
        }
    }

    /// The ticket state a step starts in: its own, or the checks when a self
    /// review or publish step has to run them first (`Ticket::recheck`).
    /// Guidance goes before those checks, in the step's own state: its turn
    /// needs a worker slot, which remote checks do not take.
    fn step_state(&self, node: &Node) -> Result<State> {
        let own = self.mirror(node);
        let NodeKind::System(s) = &node.kind else {
            return Ok(own);
        };
        let rechecks = self.ticket.recheck.is_due()
            && matches!(
                self.acting(s.action),
                SystemAction::SelfReview | SystemAction::Publish
            )
            && self.pending_guidance()?.is_empty();
        Ok(if rechecks { State::Checking } else { own })
    }

    /// The ticket state a step stopped in: its own, or the checks when those
    /// stopped it. A step may owe a check run (`Ticket::recheck`) and have been
    /// stopped by the agent before it: there are no failed checks to skip then.
    fn stopped_state(&self, node: &Node) -> State {
        match self.mirror(node) {
            State::SelfReview | State::Publishing
                if self.ticket.recheck.is_due() && self.ticket.state == State::Checking =>
            {
                State::Checking
            }
            own => own,
        }
    }

    async fn next_step(&mut self, run: &Run, graph: &Graph, step: &Step) -> Result<Flow> {
        let node = graph
            .node(&step.node)
            .with_context(|| format!("no step {} in the workflow", step.node))?;
        let state = self.step_state(node)?;
        let moved = state != self.ticket.state;
        if moved {
            self.transition(state)?;
        }
        // A review wait does no work: any job marks it waiting at once, so
        // that the next poll's feedback or guidance can end it.
        if state.needs_slot() && !self.slot_fits() {
            return Ok(Flow::Stop);
        }
        // A waiting ticket nearer done gets the slot first; this one starts
        // again at its new step.
        if moved && state.needs_slot() && self.outranked() {
            self.log("gives its worker slot to a ticket nearer done");
            return Ok(Flow::Stop);
        }
        if let Err(e) = self.ensure_worktree().await {
            self.stop(e).await?;
            return Ok(Flow::Stop);
        }
        Box::pin(self.run_step(run, graph, node, step)).await
    }

    async fn run_step(
        &mut self,
        run: &Run,
        graph: &Graph,
        node: &Node,
        step: &Step,
    ) -> Result<Flow> {
        let agent = self.step_agent(node)?;
        if !self.svc.store.begin_step(step.id, agent.as_deref())? {
            return Ok(Flow::Next);
        }
        self.step = Some((run.id, step.id));
        let payload = json!({ "node": node.id, "name": node.name, "kind": node.kind.name(),
                              "attempt": step.attempt, "agent": agent });
        self.event("STEP_STARTED", &payload)?;
        let ran = Box::pin(self.execute(run, graph, node, step)).await;
        let flow = self.after_execute(run, graph, step, ran).await;
        self.step = None;
        self.timeout = None;
        flow
    }

    async fn execute(
        &mut self,
        run: &Run,
        graph: &Graph,
        node: &Node,
        step: &Step,
    ) -> Result<Exec> {
        match &node.kind {
            NodeKind::Agent(spec) => {
                let task = agent::Task {
                    run,
                    graph,
                    node,
                    spec,
                    step,
                };
                Box::pin(self.agent_step(&task)).await
            }
            NodeKind::System(s) if s.action == SystemAction::Promote => {
                Box::pin(self.guide()).await?;
                Box::pin(self.promote_step(run, graph)).await
            }
            NodeKind::System(s) => Box::pin(self.system_step(s.action)).await,
            _ => Ok(Exec::Ended(Box::default())),
        }
    }

    /// Settle a step by how running it went. An error that is not a block
    /// puts the step back in the queue and goes to the scheduler, which
    /// retries the ticket after a pause.
    async fn after_execute(
        &mut self,
        run: &Run,
        graph: &Graph,
        step: &Step,
        ran: Result<Exec>,
    ) -> Result<Flow> {
        let store = &self.svc.store;
        match ran {
            Ok(Exec::Ended(outcome)) => self.settle_step(run, graph, step, &outcome),
            Ok(Exec::Wait) => {
                store.move_step(step.id, StepStatus::Running, StepStatus::Waiting)?;
                // Steps on parallel branches may still be ready to run.
                Ok(Flow::Next)
            }
            Ok(Exec::Yield) => {
                store.move_step(step.id, StepStatus::Running, StepStatus::Pending)?;
                Ok(Flow::Stop)
            }
            Err(e) if e.is::<Cancelled>() || self.is_cancelled() => {
                store.move_step(step.id, StepStatus::Running, StepStatus::Pending)?;
                Box::pin(self.halt()).await?;
                Ok(Flow::Stop)
            }
            Err(e) => self.after_error(run, graph, step, e),
        }
    }

    /// A step that stopped with a block ends blocked; any other error puts
    /// it back in the queue.
    fn after_error(
        &mut self,
        run: &Run,
        graph: &Graph,
        step: &Step,
        e: anyhow::Error,
    ) -> Result<Flow> {
        match e.downcast::<Blocked>() {
            Ok(Blocked(reason)) => {
                let outcome = Outcome {
                    error: Some(reason),
                    ..Outcome::of(OutcomeKind::Blocked)
                };
                self.settle_step(run, graph, step, &outcome)
            }
            Err(other) => {
                let store = &self.svc.store;
                store.move_step(step.id, StepStatus::Running, StepStatus::Pending)?;
                Err(other)
            }
        }
    }

    /// Record how a step ended and what follows, in one transaction.
    fn settle_step(
        &mut self,
        run: &Run,
        graph: &Graph,
        step: &Step,
        outcome: &Outcome,
    ) -> Result<Flow> {
        let steps = self.svc.store.steps(run.id)?;
        let next = follow(graph, &steps, step, outcome);
        let status = match (next.suspend, outcome.kind) {
            (true, _) => StepStatus::Waiting,
            (false, OutcomeKind::Failed) => StepStatus::Failed,
            _ => StepStatus::Done,
        };
        let finish = Finish {
            step: step.id,
            expected: StepStatus::Running,
            status,
            outcome,
        };
        if !self.svc.store.finish_step(run.id, &finish, &next)? {
            return Ok(Flow::Next);
        }
        self.record_end(step, outcome, &next)?;
        if next.suspend {
            human::suspend(self.svc, run, step, outcome)?;
        }
        human::open_for_new_steps(self.svc, run, graph)?;
        Ok(Flow::Next)
    }

    fn record_end(&self, step: &Step, outcome: &Outcome, next: &Advance) -> Result<()> {
        self.event(
            "STEP_FINISHED",
            &json!({ "node": step.node, "attempt": step.attempt, "outcome": outcome.kind,
                     "summary": outcome.summary, "error": outcome.error,
                     "suspended": next.suspend }),
        )?;
        if let Some(h) = outcome
            .handover
            .as_ref()
            .filter(|_| outcome.kind == OutcomeKind::Handover)
        {
            self.log(&format!(
                "{} hands over to {}: {}",
                step.node, h.to, h.reason
            ));
            self.event(
                "HANDOVER",
                &json!({ "from": step.node, "to": h.to, "reason": h.reason, "context": h.context }),
            )?;
        }
        Ok(())
    }

    /// Nothing is ready to run: wait for the review, or for a person.
    async fn rest(&mut self, run: &Run, graph: &Graph, steps: &[StepRun]) -> Result<()> {
        let open = self.svc.store.interventions(None, Some(run.id), true)?;
        // A review step that stopped on the way to a push waits for a person.
        let reviewing =
            waiting_reviews(graph, steps).any(|s| !open.iter().any(|i| i.step_id == s.id));
        if reviewing {
            if self.ticket.state != State::AwaitingReview {
                self.transition(State::AwaitingReview)?;
            }
            return Ok(());
        }
        let Some((first, answer)) = human::blocking(&open) else {
            anyhow::bail!("run {} has nothing to run and nothing to wait for", run.id);
        };
        self.svc
            .store
            .set_run_status(run.id, RunStatus::Suspended, None)?;
        let reason = human::reason(first);
        // Where unblocking resumes, and what the actions on a blocked ticket
        // go by: the state of the step that waits, not of the last one to
        // run, which may be on another branch.
        self.ticket.state = match graph.node(&first.node) {
            Some(node) => self.stopped_state(node),
            None => State::Implementing,
        };
        self.block_for(&reason, answer).await?;
        Box::pin(self.block_if_rejected(run.id)).await
    }

    /// A person may have rejected the request while `block` waited on the
    /// forge, before the ticket was saved as blocked: say why it stays
    /// blocked now. The run ended, so unblocking starts a new run, from a
    /// step state.
    async fn block_if_rejected(&mut self, run: i64) -> Result<()> {
        let ended = self.svc.store.run(run)?.filter(|r| !r.status.is_active());
        if let Some(ended) = ended
            && human::ending(self.svc, &ended)?.is_some_and(|e| e.rejected)
        {
            let why = ended.error.unwrap_or_default();
            self.ticket.state = State::Implementing;
            return self.block(&why).await;
        }
        Ok(())
    }

    /// Settle what the run waited for, as far as the ticket says it is over.
    fn take_up(&self, run: &Run, graph: &Graph) -> Result<()> {
        sync_run(self.svc, &self.ticket)?;
        // A moved base starts a refresh by itself: nobody answered what a
        // parallel branch asks.
        if !self.refreshes_unasked(run, graph)? {
            human::resume(self.svc, run, graph)?;
        }
        if run.status == RunStatus::Suspended {
            self.svc
                .store
                .set_run_status(run.id, RunStatus::Running, None)?;
        }
        Ok(())
    }

    /// The base of a stacked branch moved during the review wait: the step that
    /// waits runs again, to publish the branch and wait on. False when no refresh
    /// is owed, or when a person unblocked one that stopped on the way: that
    /// step has a request, and `human::resume` tries it again.
    fn refreshes_unasked(&self, run: &Run, graph: &Graph) -> Result<bool> {
        if !self.ticket.refresh.is_due() {
            return Ok(false);
        }
        let store = &self.svc.store;
        let open = store.interventions(None, Some(run.id), true)?;
        for step in waiting_reviews(graph, &store.steps(run.id)?) {
            if open.iter().any(|i| i.step_id == step.id) {
                return Ok(false);
            }
            store.move_step(step.id, StepStatus::Waiting, StepStatus::Pending)?;
        }
        Ok(true)
    }

    /// The run ended: so does the ticket, unless the run failed, which
    /// stops it for a person. A run a person rejected stops the ticket for a
    /// person too, with the rejection as the reason (`end_cancelled_run`).
    async fn end_ticket(&mut self, run: &Run) -> Result<()> {
        self.log(&format!(
            "workflow run {} ended: {}",
            run.id,
            run.status.as_str()
        ));
        match run.status {
            RunStatus::Succeeded if !self.ticket.state.is_terminal() => {
                self.transition(State::Done)?;
                release(self.svc, &mut self.ticket).await
            }
            RunStatus::Cancelled if !self.ticket.state.is_terminal() => {
                Box::pin(self.end_cancelled_run(run)).await
            }
            RunStatus::Failed => {
                let why = run
                    .error
                    .clone()
                    .unwrap_or_else(|| "the workflow failed".into());
                self.ticket.state = State::Implementing;
                Err(blocked(format!("the workflow ended in failure: {why}")))
            }
            _ => Ok(()),
        }
    }

    /// The run was cancelled. A person who rejected a step stops the ticket
    /// for a person, with the rejection as the reason; any other cancel
    /// (the ticket's, or a `cancelled` end step) ends the ticket.
    async fn end_cancelled_run(&mut self, run: &Run) -> Result<()> {
        let stored = self.svc.store.get(self.ticket.id)?;
        let cancelled = stored.is_some_and(|t| t.state == State::Cancelled);
        let rejected = human::ending(self.svc, run)?.is_some_and(|e| e.rejected);
        if cancelled || !rejected {
            return Box::pin(self.end_cancelled()).await;
        }
        let why = run
            .error
            .clone()
            .unwrap_or_else(|| "the workflow run was cancelled".into());
        // Unblocking starts a new run: it goes back to a step state.
        self.ticket.state = State::Implementing;
        Err(blocked(why))
    }

    /// The agent of an agent step: its own, else the ticket's implement agent.
    fn step_agent(&self, node: &Node) -> Result<Option<String>> {
        match &node.kind {
            NodeKind::Agent(a) if !a.agent.is_empty() => Ok(Some(a.agent.clone())),
            NodeKind::Agent(_) => self.phase_agent(super::Phase::Implement).map(Some),
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod promote_tests;

#[cfg(test)]
mod fork_issue_tests;
