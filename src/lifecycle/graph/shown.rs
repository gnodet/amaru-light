//! The state a ticket's run says it is in. The run records how far the work got:
//! whoever moves it on saves the ticket in the state that follows ([`go_on`]).
//! The stored state is what the scheduler and the page read.

use super::{human, mirror, run_graph};
use crate::{
    db::RunQuery,
    lifecycle::Services,
    ticket::{State, Ticket},
    workflow::{
        model::{Graph, Node, NodeKind, SystemAction},
        plan::{self, RunStatus, StepStatus},
        records::{Intervention, Run, StepRun},
    },
};
use anyhow::Result;
use serde_json::{Value, json};

/// What a system step does now. A step that waits for the review publishes
/// the branch first when its base moved (`Ticket::refresh`).
pub(super) const fn acting(ticket: &Ticket, action: SystemAction) -> SystemAction {
    match action {
        SystemAction::AwaitReview if ticket.refresh.is_due() => SystemAction::Publish,
        own => own,
    }
}

/// The ticket state that shows what a step does now.
pub(super) const fn own_state(ticket: &Ticket, node: &Node) -> State {
    match &node.kind {
        NodeKind::System(s) => mirror(acting(ticket, s.action)),
        _ => State::Implementing,
    }
}

/// The ticket state a step starts in: its own, or the checks when a self
/// review or publish step has to run them first (`Ticket::recheck`).
/// Guidance goes before those checks, in the step's own state: its turn needs a
/// worker slot, which remote checks do not take. It is read only for a step that
/// has checks to run first.
pub(super) fn step_state(svc: &Services, ticket: &Ticket, node: &Node) -> Result<State> {
    let own = own_state(ticket, node);
    let NodeKind::System(s) = &node.kind else {
        return Ok(own);
    };
    let rechecks = ticket.recheck.is_due()
        && matches!(
            acting(ticket, s.action),
            SystemAction::SelfReview | SystemAction::Publish
        )
        && svc.store.pending_guidance(ticket.id)?.is_empty();
    Ok(if rechecks { State::Checking } else { own })
}

/// Whether the ticket is where no step has started: queued, waiting for
/// another issue, being prepared, or blocked there. Its run, if it has one,
/// says nothing about that.
fn before_the_steps(ticket: &Ticket) -> bool {
    let at = match ticket.state {
        State::Blocked => ticket.blocked_from.unwrap_or(State::Queued),
        state => state,
    };
    matches!(at, State::Queued | State::Waiting | State::Preparing)
}

/// An active run as the store has it.
struct Active {
    graph: Graph,
    steps: Vec<StepRun>,
    open: Vec<Intervention>,
}

impl Active {
    fn read(svc: &Services, run: &Run) -> Result<Self> {
        // The run knows whether it has open requests; most idle ones have none.
        let open = if run.waiting {
            svc.store.interventions(None, Some(run.id), true)?
        } else {
            Vec::new()
        };
        Ok(Self {
            graph: run_graph(svc, run)?,
            steps: svc.store.steps(run.id)?,
            open,
        })
    }

    /// The state of the step at work or next; none when nothing is ready to run.
    fn at_work(&self, svc: &Services, ticket: &Ticket) -> Result<Option<State>> {
        let working = self.steps.iter().find(|s| s.status == StepStatus::Running);
        let planned = super::plan_steps(&self.steps);
        let Some(step) = working
            .map(StepRun::plan)
            .or_else(|| plan::eligible(&planned).first().map(|s| (*s).clone()))
        else {
            return Ok(None);
        };
        // It only has to be settled, whatever it did.
        if step.outcome.is_some() {
            return Ok(Some(State::Implementing));
        }
        let node = self.graph.node(&step.node);
        node.map(|n| step_state(svc, ticket, n)).transpose()
    }

    /// The state of the review the run waits for. A review step whose base moved
    /// has to publish first. A discussion's `await_guidance` step waits for the
    /// next message the same way.
    fn in_review(&self, svc: &Services, ticket: &Ticket) -> Result<Option<State>> {
        super::reviewing(&self.graph, &self.steps, &self.open)
            .or_else(|| super::waiting_for_message(&self.graph, &self.steps))
            .and_then(|s| self.graph.node(&s.node))
            .map(|n| step_state(svc, ticket, n))
            .transpose()
    }
}

/// The state a ticket goes on in now that its run moved. None when the run does
/// not say: the ticket has no active run, no step of it has started, the run
/// waits for a person, or for a job to begin a review wait. The next job
/// settles those.
fn next_state(svc: &Services, ticket: &Ticket) -> Result<Option<State>> {
    if before_the_steps(ticket) {
        return Ok(None);
    }
    let Some(run) = svc.store.active_run(ticket.id)? else {
        return Ok(None);
    };
    let run = Active::read(svc, &run)?;
    match run.at_work(svc, ticket)? {
        Some(state) => Ok(Some(state).filter(|s| s.needs_slot())),
        None => run.in_review(svc, ticket),
    }
}

/// Save a ticket that goes on: `move_run` moves its run, and the run says in
/// which state (see [`next_state`]; the ticket's own stands when it does not). The
/// event `kind` gets that state as `to`. All is saved or nothing is.
pub fn go_on(
    svc: &Services,
    ticket: &mut Ticket,
    (kind, mut payload): (&str, Value),
    move_run: impl FnOnce(&Ticket) -> Result<()>,
) -> Result<()> {
    svc.store.together(|| {
        move_run(ticket)?;
        if let Some(state) = next_state(svc, ticket)? {
            ticket.state = state;
        }
        payload["to"] = json!(ticket.state);
        svc.store.save_with_event(ticket, None, kind, &payload)
    })
}

/// The state a run that ended with `status` leaves its ticket in; none while it
/// is active. A run that failed, or that a person ended by rejecting a step,
/// stops the ticket for a person.
pub(super) const fn left_by(status: RunStatus, rejected: bool) -> Option<State> {
    match status {
        RunStatus::Succeeded => Some(State::Done),
        RunStatus::Failed => Some(State::Blocked),
        RunStatus::Cancelled if rejected => Some(State::Blocked),
        RunStatus::Cancelled => Some(State::Cancelled),
        RunStatus::Running | RunStatus::Suspended => None,
    }
}

/// The ticket's active run, else its newest one.
fn latest_run(svc: &Services, ticket: i64) -> Result<Option<Run>> {
    if let Some(run) = svc.store.active_run(ticket)? {
        return Ok(Some(run));
    }
    let query = RunQuery {
        ticket: Some(ticket),
        limit: 1,
        ..RunQuery::default()
    };
    Ok(svc.store.runs(&query)?.0.pop())
}

/// Whether a blocked ticket stopped for a request of its run, and not for a
/// reason of its own (an error, a review that makes no headway): the reason is
/// then the request's (`Job::rest`).
fn stopped_for_request(svc: &Services, ticket: &Ticket, run: &Run) -> Result<bool> {
    let requests = svc.store.interventions(None, Some(run.id), false)?;
    let reason = ticket.reason.as_deref();
    Ok(requests.iter().any(|i| reason == Some(&human::reason(i))))
}

/// The state the ticket's latest run says the ticket is in; none when it says
/// nothing about that. A ticket may be blocked for a reason of its own, whatever
/// its run was doing. One that is blocked for a request stays so only while a
/// request is open and nothing is ready to run. One that a person took up again
/// after its run ended gets a new run from its next job.
fn run_state(svc: &Services, ticket: &Ticket) -> Result<Option<State>> {
    let stopped = ticket.state == State::Blocked;
    if before_the_steps(ticket) {
        return Ok(None);
    }
    let Some(run) = latest_run(svc, ticket.id)? else {
        return Ok(None);
    };
    if !run.status.is_active() {
        let left = left_by(run.status, human::rejected(svc, &run)?);
        return Ok(left.filter(|_| !ticket.state.needs_slot()));
    }
    if stopped && !stopped_for_request(svc, ticket, &run)? {
        return Ok(None);
    }
    let active = Active::read(svc, &run)?;
    let state = match active.at_work(svc, ticket)? {
        Some(state) => Some(state),
        None => active.in_review(svc, ticket)?,
    };
    let waits = !active.open.is_empty();
    // Nothing is left of what stopped it: a job has to look at the run.
    let left = stopped.then_some(State::Implementing);
    Ok(state.or(if waits { Some(State::Blocked) } else { left }))
}

/// The state the ticket's run says it is in, when that is not the one stored
/// on the ticket.
pub fn disagreement(svc: &Services, ticket: &Ticket) -> Result<Option<State>> {
    Ok(run_state(svc, ticket)?.filter(|s| *s != ticket.state))
}
