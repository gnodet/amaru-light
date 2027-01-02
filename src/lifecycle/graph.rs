//! Running a ticket through its project's workflow.
//!
//! The engine owns the run. It picks the next eligible step, records that
//! the step started, runs it, validates how it ended and asks the planner
//! what follows. All of this is saved before anything else happens, so a
//! restarted daemon picks the run up where it was. The agent of a step owns
//! the work inside the step and nothing else: it reports an outcome, never
//! the next step.

mod agent;
mod entry;
mod human;
mod older;
mod plugin;
mod publish;
mod shown;
mod system;

use super::{Answer, Blocked, Cancelled, Job, Services, Why, blocked, review::release, say_why};
use crate::{
    db::Finish,
    ticket::{Goal, State, Ticket},
    workflow::{
        model::{Graph, Node, NodeKind, SystemAction},
        plan::{self, Advance, Handover, Outcome, OutcomeKind, RunStatus, Step, StepStatus},
        records::{Intervention, Item, Run, StepRun, item_of},
    },
};
use anyhow::{Context, Result};
use serde_json::json;

pub use entry::stopped_in;
pub(crate) use human::rejection_comment;
pub use human::{
    ReviewEnd, answer, deliver_guidance, end_retry, end_review, promotion_blocked,
    request_promotion, resume_run, suspend_for, waits_on_page,
};
pub use older::give_runs;
pub use publish::{Taken, take_stopped};
#[cfg(test)]
pub use shown::disagreement;
pub use shown::{go_on, next_agents, workflow_agents};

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
    /// The step ended the run, and the ticket with it.
    Ended,
}

/// The ticket state that shows a system step on the page and tells the scheduler
/// whether it needs a worker slot.
const fn mirror(action: SystemAction) -> State {
    match action {
        SystemAction::Plan => State::Planning,
        SystemAction::Implement | SystemAction::CherryPick => State::Implementing,
        SystemAction::Analyze | SystemAction::Review => State::Analyzing,
        SystemAction::RunChecks => State::Checking,
        SystemAction::SelfReview => State::SelfReview,
        SystemAction::Publish | SystemAction::PostAnalysis | SystemAction::PostReview => {
            State::Publishing
        }
        SystemAction::AwaitReview | SystemAction::AwaitGuidance => State::AwaitingReview,
        SystemAction::AddressReview => State::AddressingReview,
        SystemAction::RetryBuild => State::Waiting,
        SystemAction::ReportBuild | SystemAction::Promote => State::Publishing,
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

/// Start a run of a published version on a ticket, from its first step.
pub fn start(svc: &Services, ticket: i64, workflow: &str, version: i64) -> Result<Run> {
    start_at(svc, On::Id(ticket), (workflow, version), &|_| None).map(|(run, _)| run)
}

/// Refuse a workflow without a Promote step for a fork-first ticket that
/// implements: its work would stay inside the fork, with nothing to take it
/// upstream. Also for a workflow chosen when the ticket is claimed.
fn refuse_unpromoting(graph: &Graph, ticket: &Ticket, workflow: &str) -> Result<()> {
    if ticket.fork_first() && ticket.goal() == Goal::Implement && !graph.promotes() {
        anyhow::bail!(
            "{} works on the fork first, and the workflow {workflow} has no Promote step to take it upstream",
            ticket.reference()
        );
    }
    Ok(())
}

/// Picks the step of a graph a run starts at; none for its first step.
type Entry<'a> = &'a dyn Fn(&Graph) -> Option<String>;

/// The ticket a run starts on.
#[derive(Clone, Copy)]
enum On<'a> {
    /// Any ticket, by its id.
    Id(i64),
    /// The ticket a job holds: the run starts only while nobody saved the
    /// ticket since the job read it (`Store::start_run_at`).
    Held(&'a Ticket),
}

impl<'a> On<'a> {
    /// The ticket the checks before a run look at: the one a job holds, as
    /// it decided on that copy (a newer save makes the start give way), or
    /// the stored one.
    fn ticket(self, svc: &Services) -> Result<std::borrow::Cow<'a, Ticket>> {
        Ok(match self {
            Self::Id(id) => std::borrow::Cow::Owned(svc.store.get(id)?.context("no such ticket")?),
            Self::Held(ticket) => std::borrow::Cow::Borrowed(ticket),
        })
    }

    fn start_run(self, svc: &Services, wf: (&str, i64), first: &Advance) -> Result<Run> {
        let ((workflow, version), store) = (wf, &svc.store);
        match self {
            Self::Id(ticket) => store.start_run(ticket, workflow, version, first),
            Self::Held(ticket) => store.start_run_at(ticket, workflow, version, first),
        }
    }
}

/// Start a run at the step `at` picks, and say whether it picked one.
fn start_at(
    svc: &Services,
    on: On<'_>,
    (workflow, version): (&str, i64),
    at: Entry<'_>,
) -> Result<(Run, bool)> {
    let graph = svc
        .store
        .version(workflow, version)?
        .filter(|v| v.published_at.is_some())
        .with_context(|| format!("{workflow} has no published version {version}"))?
        .graph;
    let of = on.ticket(svc)?;
    refuse_other_item(&graph, item_of(&of))?;
    refuse_other_talk(&graph, &of)?;
    refuse_unpromoting(&graph, &of, workflow)?;
    let picked = at(&graph);
    let first = picked.as_ref().unwrap_or(&graph.start);
    let advance = plan::start_at(&graph, first);
    let run = svc.store.together(|| {
        let run = on.start_run(svc, (workflow, version), &advance)?;
        svc.store.run_event(
            run.ticket_id,
            (run.id, None),
            "RUN_STARTED",
            &json!({ "workflow": workflow, "name": run.workflow_name, "version": version,
                 "node": first }),
        )?;
        human::open_for_new_steps(svc, &run, &graph)?;
        Ok(run)
    })?;
    Ok((run, picked.is_some()))
}

/// Start a run of the workflow's newest published version, as [`start_at`] does,
/// only while nobody saved `ticket` since it was read (`On::Held`).
fn start_newest(
    svc: &Services,
    ticket: &Ticket,
    workflow: &str,
    at: Entry<'_>,
) -> Result<(Run, bool)> {
    let flow = svc
        .store
        .workflow(workflow)?
        .with_context(|| format!("no workflow {workflow}"))?;
    let version = flow
        .published
        .with_context(|| format!("{} has no published version", flow.name))?;
    let started = start_at(svc, On::Held(ticket), (workflow, version), at)?;
    crate::scheduler::log(&format!(
        "{}: runs workflow {} v{version}",
        ticket.reference(),
        flow.name
    ));
    Ok(started)
}

/// Refuse a workflow that is not for what the ticket works on. One that reviews
/// pull requests changes no code, any other would change a branch that is not
/// Amaru's, one that backports needs a merged pull request, and one for failed
/// builds a CI run.
fn refuse_other_item(graph: &Graph, item: Item) -> Result<()> {
    let runs_on = Item::run_by(graph);
    if runs_on == item {
        return Ok(());
    }
    Err(blocked(match (item, runs_on) {
        (Item::PullRequest, _) => {
            "the ticket reviews a pull request, and this workflow does something else"
        }
        (Item::Backport, _) => {
            "the ticket backports a pull request, and this workflow does something else"
        }
        (Item::BrokenBuild, _) => {
            "the ticket is about a failed build, and this workflow does not retry or report one"
        }
        (_, Item::Backport) => {
            "this workflow backports pull requests, and the ticket is not there to backport one"
        }
        (_, Item::BrokenBuild) => {
            "this workflow is for failed builds, and the ticket is not about one"
        }
        _ => "this workflow reviews pull requests, and the ticket is not there to review one",
    }))
}

/// Refuse a workflow that waits for messages on a ticket that is not a
/// discussion, where no message ever reaches the step, and any other workflow
/// on a discussion, which must never push, open a pull request or touch an
/// issue.
fn refuse_other_talk(graph: &Graph, ticket: &Ticket) -> Result<()> {
    match (graph.discusses(), ticket.is_discussion()) {
        (true, false) => Err(blocked(
            "this workflow waits for messages, which only a discussion gets",
        )),
        (false, true) => Err(blocked(
            "the ticket is a discussion, and this workflow does something else",
        )),
        _ => Ok(()),
    }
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

/// The steps that wait for the second try of a failed build.
fn waiting_retries<'a>(
    graph: &'a Graph,
    steps: &'a [StepRun],
) -> impl Iterator<Item = &'a StepRun> {
    steps.iter().filter(|s| {
        s.status == StepStatus::Waiting
            && entry::action(graph, &s.node) == Some(SystemAction::RetryBuild)
    })
}

/// The step that waits for the pull request's review. A review step that
/// stopped on the way to a push has an open request: it waits for a person.
fn reviewing<'a>(
    graph: &'a Graph,
    steps: &'a [StepRun],
    open: &[Intervention],
) -> Option<&'a StepRun> {
    waiting_reviews(graph, steps).find(|s| !open.iter().any(|i| i.step_id == s.id))
}

/// Whom a step that ended with a handover gives its work to.
fn handover(outcome: &Outcome) -> Option<&Handover> {
    let given = outcome.kind == OutcomeKind::Handover;
    outcome.handover.as_ref().filter(|_| given)
}

/// The `await_guidance` step of a discussion that waits for the next message.
fn waiting_for_message<'a>(graph: &'a Graph, steps: &'a [StepRun]) -> Option<&'a StepRun> {
    steps.iter().find(|s| {
        s.status == StepStatus::Waiting
            && matches!(graph.node(&s.node).map(|n| &n.kind),
                        Some(NodeKind::System(sys)) if sys.action == SystemAction::AwaitGuidance)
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
    /// The run that drives this ticket: its active run, a new run of the same
    /// workflow when a person took up a ticket whose run ended, or the run of
    /// one that an older daemon ran without any (`older`).
    pub(super) fn graph_run(&mut self) -> Result<Run> {
        let store = &self.svc.store;
        if let Some(run) = store.active_run(self.ticket.id)? {
            return Ok(run);
        }
        let query = crate::db::RunQuery {
            ticket: Some(self.ticket.id),
            limit: 1,
            ..crate::db::RunQuery::default()
        };
        match store.runs(&query)?.0.pop() {
            Some(last) => self.run_again(&last),
            None => older::give_run(self.svc, &self.ticket),
        }
    }

    /// Start a run of the workflow's newest published version.
    pub(super) fn start_run(&self, workflow: &str) -> Result<Run> {
        self.start_run_at(workflow, &|_| None).map(|(run, _)| run)
    }

    fn start_run_at(&self, workflow: &str, at: Entry<'_>) -> Result<(Run, bool)> {
        start_newest(self.svc, &self.ticket, workflow, at)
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
                // This job ends a run together with its ticket (`end_ticket`).
                // Somebody else ended this one, and stopped the ticket.
                return Box::pin(self.give_way("its workflow run ended")).await;
            }
            let steps = self.svc.store.steps(run.id)?;
            let planned = plan_steps(&steps);
            let Some(next) = plan::eligible(&planned).first().map(|s| (*s).clone()) else {
                return Box::pin(self.rest(&run, &graph, &steps)).await;
            };
            match Box::pin(self.next_step(&run, &graph, &next)).await? {
                Flow::Next => {}
                Flow::Stop => return Ok(()),
                Flow::Ended => return Box::pin(self.let_go()).await,
            }
        }
    }

    /// The ticket state a step starts in (`shown::step_state`). A self review
    /// with nothing to do leaves the ticket in the state of the work before it:
    /// the job neither gives its slot away there nor waits for one.
    fn step_state(&self, node: &Node) -> Result<State> {
        let state = shown::step_state(self.svc, &self.ticket, node)?;
        let working = matches!(
            self.ticket.state,
            State::Implementing | State::Checking | State::AddressingReview
        );
        let passes = working
            && state == State::SelfReview
            && !shown::self_reviews(self.svc, &self.ticket)
            && self.pending_guidance()?.is_empty();
        Ok(if passes { self.ticket.state } else { state })
    }

    /// The ticket state a step stopped in: its own, or the checks when those
    /// stopped it. A step may owe a check run (`Ticket::recheck`) and have been
    /// stopped by the agent before it: there are no failed checks to skip then.
    fn stopped_state(&self, node: &Node) -> State {
        match shown::own_state(&self.ticket, node) {
            State::SelfReview | State::Publishing
                if self.ticket.recheck.is_due() && self.ticket.state == State::Checking =>
            {
                State::Checking
            }
            own => own,
        }
    }

    async fn next_step(&mut self, run: &Run, graph: &Graph, step: &Step) -> Result<Flow> {
        if let Some(outcome) = &step.outcome {
            self.step = Some((run.id, step.id));
            let settled = self.settle_step(run, graph, step, outcome);
            self.step = None;
            return settled;
        }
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
        let payload = json!({ "node": node.id, "name": node.name, "kind": node.kind.name(),
                              "attempt": step.attempt, "agent": agent });
        let store = &self.svc.store;
        let begun = store.together(|| {
            let begun = store.begin_step(step.id, agent.as_deref())?;
            if begun {
                let at = (run.id, Some(step.id));
                store.run_event(run.ticket_id, at, "STEP_STARTED", &payload)?;
            }
            Ok(begun)
        })?;
        if !begun {
            return Ok(Flow::Next);
        }
        self.step = Some((run.id, step.id));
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
        let task = agent::Task {
            run,
            graph,
            node,
            step,
        };
        match &node.kind {
            NodeKind::Agent(spec) => Box::pin(self.agent_step(&task, spec)).await,
            NodeKind::System(s) if s.action == SystemAction::Promote => {
                Box::pin(self.guide("")).await?;
                Box::pin(self.promote_step(run, graph)).await
            }
            NodeKind::System(s) => Box::pin(self.system_step(&task, s)).await,
            NodeKind::Plugin(p) => Box::pin(self.plugin_step(&task, p)).await,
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

    /// Whether `step` stopped on a reviewer's feedback that the guard rejected.
    /// A person decides about it, also in a workflow with a `blocked` edge
    /// there: down that edge the feedback would stop the next round again, with
    /// nobody asked.
    fn holds_feedback(&self, graph: &Graph, step: &Step, outcome: &Outcome) -> bool {
        let action = graph.node(&step.node).and_then(|n| n.kind.action());
        self.ticket.guard_held.is_some()
            && outcome.kind == OutcomeKind::Blocked
            && action == Some(SystemAction::AddressReview)
    }

    /// Settle a step that ended with `outcome`: what follows, or the end of the
    /// run. What follows is planned in the transaction that saves it: a person
    /// may answer another step until then.
    fn settle_step(
        &mut self,
        run: &Run,
        graph: &Graph,
        step: &Step,
        outcome: &Outcome,
    ) -> Result<Flow> {
        let store = &self.svc.store;
        let settled = store.together(|| {
            let next = match self.holds_feedback(graph, step, outcome) {
                true => Advance::suspended(),
                false => follow(graph, &store.steps(run.id)?, step, outcome),
            };
            let saved = self.save_end((run, graph), step, outcome, &next)?;
            Ok(saved.then_some(next))
        })?;
        let Some(next) = settled else {
            return Ok(Flow::Next);
        };
        self.pass_by_rejected(outcome, &next)?;
        if let Some(h) = handover(outcome) {
            self.log(&format!(
                "{} hands over to {}: {}",
                step.node, h.to, h.reason
            ));
        }
        Ok(if next.finish.is_some() {
            Flow::Ended
        } else {
            Flow::Next
        })
    }

    /// Forget the text the guard stopped a step on when the workflow has an edge
    /// for that and goes on: no person decides about it.
    fn pass_by_rejected(&mut self, outcome: &Outcome, next: &Advance) -> Result<()> {
        let goes_on = !next.suspend && next.finish.is_none();
        if outcome.kind == OutcomeKind::Blocked && goes_on && self.ticket.guard_rejected.is_some() {
            self.ticket.forget_rejected();
            self.save()?;
        }
        Ok(())
    }

    /// Record how a step ended, and what follows for the run, for the people it
    /// asks and, when it ends the run, for the ticket. False when the step was
    /// settled already. For [`crate::db::Store::together`].
    fn save_end(
        &mut self,
        (run, graph): (&Run, &Graph),
        step: &Step,
        outcome: &Outcome,
        next: &Advance,
    ) -> Result<bool> {
        let svc = self.svc;
        let finish = Finish {
            step: step.id,
            // A step that a person answered waits for the job to settle it.
            expected: if step.outcome.is_some() {
                StepStatus::Pending
            } else {
                StepStatus::Running
            },
            status: match (next.suspend, outcome.kind) {
                (true, _) => StepStatus::Waiting,
                (false, OutcomeKind::Failed) => StepStatus::Failed,
                _ => StepStatus::Done,
            },
            outcome,
        };
        if !svc.store.finish_step(run.id, &finish, next)? {
            return Ok(false);
        }
        self.record_end(step, outcome, next)?;
        if next.suspend {
            human::suspend(svc, run, step, outcome)?;
        }
        human::open_for_new_steps(svc, run, graph)?;
        // Last: a ticket saved here is at a version that is gone when a later
        // write fails.
        self.end_ticket(run, next).map(|()| true)
    }

    fn record_end(&self, step: &Step, outcome: &Outcome, next: &Advance) -> Result<()> {
        self.event(
            "STEP_FINISHED",
            &json!({ "node": step.node, "attempt": step.attempt, "outcome": outcome.kind,
                     "summary": outcome.summary, "error": outcome.error,
                     "suspended": next.suspend }),
        )?;
        if let Some(h) = handover(outcome) {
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
        // A discussion's `await_guidance` rests like a review, until a message.
        if reviewing(graph, steps, &open).is_some() || waiting_for_message(graph, steps).is_some() {
            if self.ticket.state != State::AwaitingReview {
                self.transition(State::AwaitingReview)?;
            }
            return Ok(());
        }
        if waiting_retries(graph, steps).next().is_some() {
            return Ok(());
        }
        let Some((first, answer)) = human::blocking(&open) else {
            anyhow::bail!("run {} has nothing to run and nothing to wait for", run.id);
        };
        let reason = first.reason();
        // Where unblocking resumes, and what the actions on a blocked ticket
        // go by: the state of the step that waits, not of the last one to
        // run, which may be on another branch.
        self.ticket.state = match graph.node(&first.node) {
            Some(node) => self.stopped_state(node),
            None => State::Implementing,
        };
        let why = Why {
            reason: &reason,
            answer,
            request: Some(first),
        };
        self.block_for(&why).await
    }

    /// Bring the run in step with what happened to the ticket while no job ran
    /// it.
    /// All in one transaction.
    fn take_up(&self, run: &Run, graph: &Graph) -> Result<()> {
        self.svc.store.together(|| {
            self.refresh_review(run, graph)?;
            // What the run asks for stays open: only a person who answers it or
            // unblocks the ticket settles it (`answer`, `resume_run`). A step that
            // waits for a person without a request, as an older daemon left it
            // after a publish, gets one.
            human::open_for_new_steps(self.svc, run, graph)?;
            if run.status == RunStatus::Suspended {
                self.svc
                    .store
                    .set_run_status(run.id, RunStatus::Running, None)?;
            }
            Ok(())
        })
    }

    /// The base of a stacked branch moved during the review wait: the step that
    /// waits runs again, to publish the branch and wait on. One that stopped on
    /// the way has a request, and waits for a person.
    fn refresh_review(&self, run: &Run, graph: &Graph) -> Result<()> {
        if !self.ticket.refresh.is_due() {
            return Ok(());
        }
        let store = &self.svc.store;
        let open = store.interventions(None, Some(run.id), true)?;
        for step in waiting_reviews(graph, &store.steps(run.id)?) {
            if !open.iter().any(|i| i.step_id == step.id) {
                store.move_step(step.id, StepStatus::Waiting, StepStatus::Pending)?;
            }
        }
        Ok(())
    }

    /// The run ended: so does the ticket, in the same save, unless a person has
    /// to look at it (`shown::left_by`). Unblocking a ticket that stops here
    /// starts a new run, so it goes back to a step state.
    fn end_ticket(&mut self, run: &Run, next: &Advance) -> Result<()> {
        let Some((status, why)) = &next.finish else {
            return Ok(());
        };
        let rejection = next.rejection();
        self.log(&format!(
            "workflow run {} ended: {}",
            run.id,
            status.as_str()
        ));
        let ended = json!({ "status": status, "why": why, "rejected": rejection.is_some() });
        human::finished(self.svc, run, &ended)?;
        let to = shown::left_by(*status, rejection.is_some());
        if to == Some(State::Done) && self.ticket.goal() == Goal::Review {
            // The pull request stays open and listed: only what brings it back
            // to the intake asks for another review.
            self.svc.store.hold(self.ticket.id)?;
            super::review::expire_guidance(self.svc, self.ticket.id, "the review is over")?;
        }
        if to != Some(State::Blocked) {
            return to.map_or(Ok(()), |to| self.transition(to));
        }
        let reason = rejection.map_or_else(
            || {
                let why = why.as_deref().unwrap_or("the workflow failed");
                format!("the workflow ended in failure: {why}")
            },
            str::to_owned,
        );
        self.ticket.state = State::Implementing;
        self.save_blocked(&Why::anywhere(&reason))
    }

    /// Do outside the store what the end of the run means for the ticket: tell
    /// people why it stopped, or let go of the issue and the worktree.
    async fn let_go(&mut self) -> Result<()> {
        if self.ticket.state == State::Blocked {
            // Why a review came to nothing is for the page, not for the author
            // of the pull request.
            let answer = match self.ticket.goal() {
                Goal::Review => Answer::OnPage,
                _ => Answer::Anywhere,
            };
            return say_why(self.svc, self.project, &mut self.ticket, answer).await;
        }
        release(self.svc, &mut self.ticket).await
    }

    /// The agent that works on a step: the one it names, else the ticket's agent
    /// for that work. None for a step the daemon runs itself, and for a review by
    /// the project's reviewers, who may be several.
    fn step_agent(&self, node: &Node) -> Result<Option<String>> {
        if let Some(named) = node.kind.named_agent() {
            return Ok(Some(named.to_owned()));
        }
        match &node.kind {
            NodeKind::Agent(_) => self.phase_agent(super::Phase::Implement).map(Some),
            NodeKind::System(s) if s.action == SystemAction::Implement => {
                self.phase_agent(super::Phase::Implement).map(Some)
            }
            NodeKind::System(s) if s.action == SystemAction::Analyze => self.agent().map(Some),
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
