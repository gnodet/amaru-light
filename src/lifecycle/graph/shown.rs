//! The state a ticket's run says it is in. The run records how far the work got:
//! whoever moves it on saves the ticket in the state that follows ([`go_on`]).
//! The stored state is what the scheduler and the page read.

use super::{mirror, run_graph};
use crate::{
    lifecycle::{Phase, Services},
    settings::ProjectSettings,
    ticket::{Goal, State, Ticket},
    workflow::{
        model::{Graph, Node, NodeKind, SystemAction},
        plan::{self, RunStatus, Step, StepStatus},
        records::{Intervention, Run, StepRun, item_of},
    },
};
use anyhow::Result;
use serde_json::{Value, json};

#[cfg(test)]
mod compared;
#[cfg(test)]
pub use compared::disagreement;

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

/// Whether a self review step takes a turn for the ticket as it is.
pub(super) fn self_reviews(svc: &Services, ticket: &Ticket) -> bool {
    let project = svc.settings.project(&ticket.repo);
    !ticket.self_reviewed && project.is_none_or(|p| p.review.self_review.is_on())
}

/// Whether the ticket is where no step has started: queued, waiting for
/// another issue, being prepared, or blocked there. Its run, if it has one,
/// says nothing about that.
pub(super) fn before_the_steps(ticket: &Ticket) -> bool {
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

    /// The step at work or next; none when nothing is ready to run.
    fn current(&self) -> Option<Step> {
        let working = self.steps.iter().find(|s| s.status == StepStatus::Running);
        let planned = super::plan_steps(&self.steps);
        working
            .map(StepRun::plan)
            .or_else(|| plan::eligible(&planned).first().map(|s| (*s).clone()))
    }

    /// The state of the step at work or next.
    fn at_work(&self, svc: &Services, ticket: &Ticket) -> Result<Option<State>> {
        let Some(step) = self.current() else {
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

/// The agents the ticket's next turn could be, going by the step its run is
/// at. None when that step may need no agent, or when only the step itself
/// can tell: planning may be skipped, checks may pass. Before the steps, it is
/// the first one that counts, and where that names nobody the agent that
/// implements or reviews: no ticket is prepared only to wait right after.
pub fn next_agents(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
) -> Result<Vec<String>> {
    let run = svc.store.active_run(ticket.id)?;
    let at_a_step = run.is_some() && !before_the_steps(ticket);
    let node = match run {
        Some(run) => {
            let run = Active::read(svc, &run)?;
            let step = run.current().filter(|s| s.outcome.is_none());
            step.and_then(|s| run.graph.node(&s.node).cloned())
        }
        None => first_node(svc, project, ticket)?,
    };
    let agents = match node {
        Some(node) => node_agents(svc, project, ticket, &node)?,
        None => Vec::new(),
    };
    if at_a_step || !agents.is_empty() {
        return Ok(agents);
    }
    if ticket.goal() == Goal::Review {
        return svc.reviewers(project, ticket);
    }
    Ok(vec![svc.phase_agent(project, ticket, Phase::Implement)?])
}

/// The agents the ticket's workflow names, and those at work on its steps: its
/// run's, or without one those of the workflow it is going to get.
pub fn workflow_agents(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let graph = match svc.store.active_run(ticket.id)? {
        Some(run) => {
            let run = Active::read(svc, &run)?;
            let working = run.steps.into_iter();
            let working = working.filter(|s| s.status == StepStatus::Running);
            names.extend(working.filter_map(|s| s.agent));
            Some(run.graph)
        }
        None => svc
            .store
            .workflow_for(project, (item_of(ticket), &ticket.facets()), ticket.goal())?
            .map(|(_, graph)| graph),
    };
    let nodes = graph.iter().flat_map(|g| &g.nodes);
    names.extend(nodes.filter_map(|n| n.kind.named_agent().map(str::to_owned)));
    Ok(names)
}

/// The first step of the workflow that a new ticket is going to get, when the
/// project assigns it one.
fn first_node(svc: &Services, project: &ProjectSettings, ticket: &Ticket) -> Result<Option<Node>> {
    if !before_the_steps(ticket) {
        return Ok(None);
    }
    let assigned =
        svc.store
            .workflow_for(project, (item_of(ticket), &ticket.facets()), ticket.goal())?;
    Ok(assigned.and_then(|(_, graph)| graph.node(&graph.start).cloned()))
}

/// [`next_agents`] of one step.
fn node_agents(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    node: &Node,
) -> Result<Vec<String>> {
    let implementer = || Ok(vec![svc.phase_agent(project, ticket, Phase::Implement)?]);
    let named = node.kind.named_agent();
    match node.kind.action() {
        Some(action) => acting_agents(svc, project, ticket, (acting(ticket, action), named)),
        None if !matches!(node.kind, NodeKind::Agent(_)) => Ok(Vec::new()),
        None => named.map_or_else(implementer, |agent| Ok(vec![agent.to_owned()])),
    }
}

/// [`next_agents`] of a system step, by what it does and the agent it names.
fn acting_agents(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    step: (SystemAction, Option<&str>),
) -> Result<Vec<String>> {
    let implementer = || Ok(vec![svc.phase_agent(project, ticket, Phase::Implement)?]);
    match step {
        (SystemAction::Review, named) => svc.step_reviewers(project, ticket, named),
        (SystemAction::Implement | SystemAction::Analyze, Some(agent)) => {
            Ok(vec![agent.to_owned()])
        }
        (SystemAction::Implement | SystemAction::AddressReview, _) => implementer(),
        (SystemAction::Analyze, None) => Ok(vec![svc.ticket_agent(project, ticket)?]),
        (SystemAction::RunChecks, _) if ticket.fixing_checks() => implementer(),
        (SystemAction::SelfReview, _) if !ticket.recheck.is_due() && self_reviews(svc, ticket) => {
            Ok(vec![svc.phase_agent(project, ticket, Phase::Review)?])
        }
        _ => Ok(Vec::new()),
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
