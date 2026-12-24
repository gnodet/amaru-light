//! Tickets that an older daemon ran without a workflow run. Each gets the run it
//! would have had, up to the step it is at.

use super::{entry::action, human, mirror, plan_steps, run_graph, shown, start_newest};
use crate::{
    db::{Finish, RunQuery},
    lifecycle::Services,
    ticket::{Goal, Kind, Origin, State, Ticket},
    workflow::{
        builtin::{
            ADOPT_ID, ANALYSIS_ID, BACKPORT_ID, CONTRIBUTOR_ID, DEFAULT_ID, DISCUSS_ID,
            FIX_BUILD_ID, REVIEW_ID,
        },
        model::{Graph, SystemAction},
        plan::{Outcome, OutcomeKind, Step, StepStatus, eligible},
        records::Run,
    },
};
use anyhow::{Context, Result, bail};
use serde_json::json;

/// Give each unfinished ticket without a run one, when the daemon starts. One
/// that fails is logged, and gets its run from its next job.
pub fn give_runs(svc: &Services) -> Result<()> {
    for ticket in svc.store.unfinished()? {
        crate::scheduler::log_err(
            give_missing(svc, ticket.id),
            &format!("{}: cannot give it a workflow run", ticket.reference()),
        );
    }
    Ok(())
}

/// A ticket no step of which has started gets its run when it is prepared. Read
/// again: a person may have cancelled or unblocked it since it was listed.
fn give_missing(svc: &Services, id: i64) -> Result<()> {
    let query = RunQuery {
        ticket: Some(id),
        limit: 1,
        ..RunQuery::default()
    };
    svc.store.together(|| {
        let mut ticket = svc.store.get(id)?.context("no such ticket")?;
        let started = !ticket.state.is_terminal() && !shown::before_the_steps(&ticket);
        if started && svc.store.runs(&query)?.0.is_empty() {
            give_run(svc, &ticket)?;
            // Whoever read the ticket before knows of no run: their save conflicts.
            svc.store.save(&mut ticket)?;
        }
        Ok(())
    })
}

/// Start the built-in workflow that does what the older daemon did, and bring it
/// to the ticket's state: the steps before that are done.
pub(super) fn give_run(svc: &Services, ticket: &Ticket) -> Result<Run> {
    let workflow = match (ticket.origin, ticket.goal()) {
        _ if ticket.kind == Kind::Build => FIX_BUILD_ID,
        // A discussion only ever runs the Discuss workflow, never one that
        // implements, pushes and opens a pull request.
        _ if ticket.kind == Kind::Discussion => DISCUSS_ID,
        (Origin::Adopted, _) => ADOPT_ID,
        (_, Goal::Analyze) => ANALYSIS_ID,
        (_, Goal::Review) => REVIEW_ID,
        (_, Goal::Backport) => BACKPORT_ID,
        // Default would publish upstream: only Contributor promotes.
        (_, Goal::Implement) if ticket.fork_first() => CONTRIBUTOR_ID,
        (_, Goal::Implement) => DEFAULT_ID,
    };
    svc.store.together(|| {
        let (run, _) = start_newest(svc, ticket, workflow, &|_| None)?;
        catch_up(svc, ticket, &run)?;
        svc.store.run(run.id)?.context("the run is gone")
    })
}

fn catch_up(svc: &Services, ticket: &Ticket, run: &Run) -> Result<()> {
    let graph = run_graph(svc, run)?;
    let blocked = ticket.state == State::Blocked;
    let at = ticket.blocked_from.filter(|_| blocked);
    let at = at.unwrap_or(ticket.state);
    let mut step = next_step(svc, run)?;
    // A workflow without a step for that state starts from its beginning.
    if graph.nodes.iter().any(|n| shows(&graph, &n.id, at)) {
        while !shows(&graph, &step.node, at) {
            end_step(svc, run, &graph, &step, &done(&graph, &step, ticket))?;
            step = next_step(svc, run)?;
        }
    }
    if at == State::AwaitingReview {
        let (from, to) = (StepStatus::Pending, StepStatus::Waiting);
        svc.store.move_step(step.id, from, to)?;
    } else if blocked {
        let stopped = Outcome {
            summary: ticket.summary.clone().unwrap_or_default(),
            error: ticket.reason.clone(),
            ..Outcome::of(OutcomeKind::Blocked)
        };
        end_step(svc, run, &graph, &step, &stopped)?;
    }
    Ok(())
}

fn next_step(svc: &Services, run: &Run) -> Result<Step> {
    let steps = plan_steps(&svc.store.steps(run.id)?);
    let next = eligible(&steps).first().map(|s| (*s).clone());
    next.with_context(|| format!("run {} ended before the ticket's step", run.id))
}

fn shows(graph: &Graph, id: &str, state: State) -> bool {
    action(graph, id).is_some_and(|a| mirror(a) == state)
}

/// How a step before the ticket's own ended. Only a review that brought changes
/// leads on to another step.
fn done(graph: &Graph, step: &Step, ticket: &Ticket) -> Outcome {
    let mut outcome = Outcome::of(OutcomeKind::Completed);
    match action(graph, &step.node) {
        Some(SystemAction::Implement) => {
            outcome.summary = ticket.summary.clone().unwrap_or_default();
        }
        Some(SystemAction::AwaitReview) => {
            let changes = json!(human::ReviewEnd::Changes.result());
            outcome.outputs.insert("result".into(), changes);
        }
        _ => {}
    }
    outcome
}

/// End a step that is ready to run with `outcome`. One that stopped asks a person.
fn end_step(
    svc: &Services,
    run: &Run,
    graph: &Graph,
    step: &Step,
    outcome: &Outcome,
) -> Result<()> {
    let next = super::follow(graph, &svc.store.steps(run.id)?, step, outcome);
    if next.finish.is_some() {
        bail!("run {} ends at {}", run.id, step.node);
    }
    let finish = Finish {
        step: step.id,
        expected: StepStatus::Running,
        status: if next.suspend {
            StepStatus::Waiting
        } else {
            StepStatus::Done
        },
        outcome,
    };
    svc.store.begin_step(step.id, None)?;
    svc.store.finish_step(run.id, &finish, &next)?;
    if next.suspend {
        human::suspend(svc, run, step, outcome)?;
    }
    Ok(())
}
