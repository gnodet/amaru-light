//! Where the run of a ticket that already worked starts: a new run of a retried
//! or reopened ticket, or the first run of a ticket from before every ticket
//! had one.

use super::{
    human::{self, ReviewEnd},
    mirror, run_graph, shown,
};
use crate::{
    db::RunQuery,
    lifecycle::{Job, Services},
    ticket::{Goal, Origin, State, Ticket},
    workflow::{
        builtin::{ADOPT_ID, ANALYSIS_ID, DEFAULT_ID, DISCUSS_ID},
        entry::{before, can_start_at, leads_to},
        model::{Graph, Node, NodeKind, SystemAction},
        plan::{RunStatus, StepStatus},
        records::{Run, StepRun},
    },
};
use anyhow::Result;
use serde_json::json;

/// What the runs before the new one did; nothing for a ticket's first run.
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
fn action(graph: &Graph, id: &str) -> Option<SystemAction> {
    match graph.node(id).map(|n| &n.kind) {
        Some(NodeKind::System(s)) => Some(s.action),
        _ => None,
    }
}

/// Whether a ticket in `state` can be at a step with this action. A self review
/// or publish step that owes a check run shows the checks meanwhile.
fn shows(action: SystemAction, state: State, rechecks: bool) -> bool {
    let checks_first = matches!(action, SystemAction::SelfReview | SystemAction::Publish);
    action != SystemAction::Implement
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
            // No workflow ran the ticket yet: an older daemon's pipeline
            // brought it to its state. That one ran the checks it owed as a step.
            None if self.graphs.is_empty() => (only(graph, |a| shows(a, state, false))?, false),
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
    Ok(stopped_at(&graph, &steps).map(|node| shown::own_state(ticket, node)))
}

/// The system step a cancelled run stopped at, when a new run can go on there.
fn stopped_at<'g>(graph: &'g Graph, steps: &[StepRun]) -> Option<&'g Node> {
    let stopped = steps
        .iter()
        .filter(|s| s.status == StepStatus::Cancelled || closed_review(graph, s))
        .max_by_key(|s| s.id)?;
    if matches!(graph.node(&stopped.node)?.kind, NodeKind::Human(_)) {
        let earlier = |s: &&StepRun| {
            s.id < stopped.id && graph.node(&s.node).is_some_and(|n| !n.kind.is_instant())
        };
        let before = steps.iter().filter(earlier).max_by_key(|s| s.id)?;
        let reviewed = action(graph, &before.node) == Some(SystemAction::AwaitReview);
        return graph.node(&before.node).filter(|_| reviewed);
    }
    match action(graph, &stopped.node)? {
        SystemAction::Plan
        | SystemAction::Implement
        | SystemAction::Analyze
        | SystemAction::PostAnalysis => None,
        _ => graph.node(&stopped.node),
    }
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

    /// Start the ticket's first run, when none was started while it was
    /// prepared: an older daemon ran it without a workflow. It goes on at the
    /// step that matches its state. A discussion only ever runs the Discuss
    /// workflow: one picked up before `start_discussion` started its run gets
    /// that run here, from its first step, never the Default workflow, which
    /// would implement, push and open a pull request.
    pub(super) fn run_first(&self) -> Result<Run> {
        if self.ticket.is_discussion() {
            return self.start_run(DISCUSS_ID);
        }
        let past = Past::default();
        let (state, rechecks) = (self.ticket.state, self.ticket.recheck.is_due());
        let at = |graph: &Graph| past.entry(graph, state, rechecks).map(str::to_owned);
        let workflow = match (self.ticket.origin, self.ticket.goal()) {
            (Origin::Adopted, _) => ADOPT_ID,
            (_, Goal::Analyze) => ANALYSIS_ID,
            (_, Goal::Implement) => DEFAULT_ID,
        };
        self.start_run_at(workflow, &at).map(|(run, _)| run)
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
