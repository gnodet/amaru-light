//! Where the new run of a retried or reopened ticket starts.

use super::{
    human::{self, ReviewEnd},
    mirror, run_graph, shown,
};
use crate::{
    db::RunQuery,
    lifecycle::{Job, Services},
    ticket::{State, Ticket},
    workflow::{
        entry::{before, can_start_at, leads_to},
        model::{Graph, Node, NodeKind, SystemAction},
        plan::{RunStatus, StepStatus},
        records::{Run, StepRun},
    },
};
use anyhow::Result;
use serde_json::json;

/// What the runs before the new one did.
#[derive(Default)]
struct Past {
    /// Without those that take no time.
    steps: Vec<PastStep>,
    /// The graphs of their workflow versions.
    graphs: Vec<Graph>,
}

struct PastStep {
    node: String,
    action: Option<SystemAction>,
    done: bool,
}

/// The action of a system step; none for any other step.
pub(super) fn action(graph: &Graph, id: &str) -> Option<SystemAction> {
    match graph.node(id).map(|n| &n.kind) {
        Some(NodeKind::System(s)) => Some(s.action),
        _ => None,
    }
}

/// Whether a ticket in `state` can be at a step with this action. A self review
/// or publish step that owes a check run shows the checks meanwhile.
fn shows(action: SystemAction, state: State, rechecks: bool) -> bool {
    let checks_first = matches!(action, SystemAction::SelfReview | SystemAction::Publish);
    !matches!(action, SystemAction::Implement | SystemAction::CherryPick)
        && (mirror(action) == state || (rechecks && checks_first && state == State::Checking))
}

/// The one system step whose action fits; none when several do.
fn only(graph: &Graph, fits: impl Fn(SystemAction) -> bool) -> Option<&str> {
    let mut fitting = graph
        .nodes
        .iter()
        .map(|n| n.id.as_str())
        .filter(|id| action(graph, id).is_some_and(&fits));
    match (fitting.next(), fitting.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    }
}

impl Past {
    /// Where a new run starts: the step for the ticket's `state`, or the wait for
    /// the review when only that lies before an answer the workflow asks for
    /// between the two. The next poll then brings what there is to address.
    fn start<'g>(&self, graph: &'g Graph, state: State, rechecks: bool) -> Option<&'g str> {
        self.entry(graph, state, rechecks).or_else(|| {
            let addresses = state == State::AddressingReview;
            addresses.then(|| self.entry(graph, State::AwaitingReview, false))?
        })
    }

    /// The step of `graph` that does what a ticket in `state` has to do next,
    /// when the earlier runs came that far. None starts the workflow from its
    /// first step: a ticket that is being implemented needs what the steps
    /// before it report.
    fn entry<'g>(&self, graph: &'g Graph, state: State, rechecks: bool) -> Option<&'g str> {
        let came = self
            .steps
            .iter()
            .rfind(|s| s.action.is_some_and(|a| shows(a, state, rechecks)));
        let (id, came) = match came {
            Some(step) => (graph.node(&step.node)?.id.as_str(), true),
            None => (self.first_review(graph, state)?, false),
        };
        let same = action(graph, id).is_some_and(|a| shows(a, state, rechecks));
        (same && self.passed_what_is_before(graph, id, came) && can_start_at(graph, id))
            .then_some(id)
    }

    /// The step that addresses a review, for a ticket whose run waited for one
    /// and never got any feedback.
    fn first_review<'g>(&self, graph: &'g Graph, state: State) -> Option<&'g str> {
        let waited = self
            .steps
            .iter()
            .any(|s| s.action == Some(SystemAction::AwaitReview));
        if state != State::AddressingReview || !waited {
            return None;
        }
        only(graph, |a| a == SystemAction::AddressReview)
    }

    /// Whether starting at `id` leaves out no approval or form that nobody
    /// answered, and no step that a changed graph puts before it. A run that
    /// `came` to `id` in this same graph took a way there that needed no other
    /// answer. One that a review round asks for again counts only when the run
    /// stopped right at `id`, or right after `id` when that is the review wait:
    /// whatever follows it is asked again.
    fn passed_what_is_before(&self, graph: &Graph, id: &str, came: bool) -> bool {
        let same = self.graphs.iter().all(|old| old == graph);
        let is_id = |s: &PastStep| s.node == id;
        let waited = |s: &PastStep| is_id(s) && s.action == Some(SystemAction::AwaitReview);
        let finished = self.steps.iter().rfind(|s| s.done);
        if same && (self.steps.last().is_some_and(is_id) || finished.is_some_and(waited)) {
            return true;
        }
        let ran = |n: &Node| self.steps.iter().any(|s| s.done && s.node == n.id);
        before(graph, id)
            .into_iter()
            .filter(|n| !n.kind.is_instant())
            .all(|n| match n.kind {
                NodeKind::Human(_) => !leads_to(graph, id, &n.id) && ((same && came) || ran(n)),
                _ => same || ran(n),
            })
    }
}

/// Where a cancelled ticket stopped, as the run cancelled with it recorded it:
/// the state of the system step that was not done, or of the review it waited
/// for. A person asked about what a review brought is asked again after that
/// review. None when a new run cannot go on there: no run was cancelled with the
/// ticket, it stopped at a step that needs what came before it (any that has an
/// agent work on the issue, any other human step, `post_analysis`), or this build
/// cannot read the run's workflow.
pub fn stopped_in(svc: &Services, ticket: &Ticket) -> Result<Option<State>> {
    let query = RunQuery {
        ticket: Some(ticket.id),
        limit: 1,
        ..RunQuery::default()
    };
    let last = svc.store.runs(&query)?.0.pop();
    let Some(last) = last.filter(|r| r.status == RunStatus::Cancelled) else {
        return Ok(None);
    };
    if human::rejected(svc, &last)? {
        return Ok(None);
    }
    let Some(graph) = readable_graph(svc, &last)? else {
        return Ok(None);
    };
    let steps = svc.store.steps(last.id)?;
    let stopped = stopped_at(&graph, &steps, ticket.promoted());
    Ok(stopped.map(|node| shown::own_state(ticket, node)))
}

/// The system step a cancelled run stopped at, when a new run can go on there.
/// A run stopped at an approval right after a review wait goes on at that
/// wait. A run cancelled anywhere after Promote was pressed, before the
/// upstream pull request opened (while the drafts are written, wait for
/// approval or are promoted), goes on at the review wait where it was
/// pressed: a new run has none of the drafts, so Promote is pressed again.
/// Once the upstream pull request is open, `promote` only finishes what it
/// started.
fn stopped_at<'g>(graph: &'g Graph, steps: &[StepRun], promoted: bool) -> Option<&'g Node> {
    let stopped = steps
        .iter()
        .filter(|s| s.status == StepStatus::Cancelled || closed_review(graph, s))
        .max_by_key(|s| s.id)?;
    if !promoted && let Some(wait) = promoting(graph, steps, stopped) {
        return Some(wait);
    }
    if matches!(graph.node(&stopped.node)?.kind, NodeKind::Human(_)) {
        return review_before(graph, steps, stopped);
    }
    match action(graph, &stopped.node)? {
        SystemAction::Plan
        | SystemAction::Implement
        | SystemAction::Analyze
        | SystemAction::PostAnalysis
        | SystemAction::Review
        | SystemAction::PostReview
        | SystemAction::CherryPick
        | SystemAction::RetryBuild
        | SystemAction::ReportBuild => None,
        _ => graph.node(&stopped.node),
    }
}

/// The review wait where Promote was pressed, if the last review wait that
/// ended before `stopped` ended with it.
fn promoting<'g>(graph: &'g Graph, steps: &[StepRun], stopped: &StepRun) -> Option<&'g Node> {
    let promote = json!(ReviewEnd::Promote.result());
    let waited = |s: &&StepRun| {
        s.id < stopped.id && action(graph, &s.node) == Some(SystemAction::AwaitReview)
    };
    let wait = steps.iter().filter(waited).max_by_key(|s| s.id)?;
    let pressed = wait.outcome.as_ref()?.outputs.get("result") == Some(&promote);
    graph.node(&wait.node).filter(|_| pressed)
}

/// The review wait right before `stopped`, if the step before it is one.
fn review_before<'g>(graph: &'g Graph, steps: &[StepRun], stopped: &StepRun) -> Option<&'g Node> {
    let earlier = |s: &&StepRun| {
        s.id < stopped.id && graph.node(&s.node).is_some_and(|n| !n.kind.is_instant())
    };
    let before = steps.iter().filter(earlier).max_by_key(|s| s.id)?;
    let reviewed = action(graph, &before.node) == Some(SystemAction::AwaitReview);
    graph.node(&before.node).filter(|_| reviewed)
}

/// Whether the step waited for a review when its ticket was cancelled.
fn closed_review(graph: &Graph, step: &StepRun) -> bool {
    let closed = json!(ReviewEnd::Closed.result());
    action(graph, &step.node) == Some(SystemAction::AwaitReview)
        && step
            .outcome
            .as_ref()
            .is_some_and(|o| o.outputs.get("result") == Some(&closed))
}

/// The graph of an earlier run, or none when this build cannot read it: after a
/// downgrade, a version may have a step this build does not know. Trying again
/// would not help then, so the caller starts over. Any other error goes to the
/// caller.
pub(super) fn readable_graph(svc: &Services, run: &Run) -> Result<Option<Graph>> {
    match run_graph(svc, run) {
        Ok(graph) => Ok(Some(graph)),
        Err(e)
            if e.chain()
                .any(|c| c.downcast_ref::<serde_json::Error>().is_some()) =>
        {
            crate::scheduler::log(&format!(
                "cannot read the workflow of run {}, so its work starts over: {e:#}",
                run.id
            ));
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

impl Job<'_> {
    /// What the ticket's run `last` did, with the runs before it that it went
    /// on from. Nothing when this build cannot read one of them.
    fn past(&self, last: &Run) -> Result<Option<Past>> {
        let query = RunQuery {
            ticket: Some(self.ticket.id),
            workflow: Some(last.workflow_id.clone()),
            limit: 20,
            ..RunQuery::default()
        };
        let mut past = Past::default();
        for run in self.svc.store.runs(&query)?.0 {
            let Some(graph) = readable_graph(self.svc, &run)? else {
                return Ok(None);
            };
            let steps = self.svc.store.steps(run.id)?;
            let midway = steps.first().is_some_and(|s| s.node != graph.start);
            let takes_time = |s: &StepRun| {
                let node = graph.node(&s.node);
                node.is_none_or(|n| !n.kind.is_instant())
            };
            let steps = steps.into_iter().filter(takes_time).map(|s| PastStep {
                action: action(&graph, &s.node),
                done: s.status == StepStatus::Done,
                node: s.node,
            });
            past.steps.splice(0..0, steps);
            past.graphs.push(graph);
            if !midway {
                break;
            }
        }
        Ok(Some(past))
    }

    /// Start a new run of the workflow whose run `last` ended without success,
    /// at the step that matches the ticket's state.
    pub(super) fn run_again(&mut self, last: &Run) -> Result<Run> {
        let past = self.past(last)?;
        let (state, rechecks) = (self.ticket.state, self.ticket.recheck.is_due());
        let at = |graph: &Graph| {
            let step = past.as_ref()?.start(graph, state, rechecks);
            step.map(str::to_owned)
        };
        let before = (self.ticket.version, self.ticket.partial_in);
        let store = &self.svc.store;
        let started = store.together(|| {
            let (run, picked) = self.start_run_at(&last.workflow_id, &at)?;
            // The run goes on with the same work: what it left out still counts.
            if picked && self.ticket.partial_in == Some(last.id) {
                self.ticket.partial_in = Some(run.id);
                self.save()?;
            }
            Ok(run)
        });
        if started.is_err() {
            (self.ticket.version, self.ticket.partial_in) = before;
        }
        started
    }
}
