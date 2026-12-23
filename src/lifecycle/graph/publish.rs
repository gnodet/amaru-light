//! Publishing the work of a run that stopped: the operator takes what the
//! agent committed, and the run goes on to its pull request without another
//! agent turn.

use super::{follow, run_graph};
use crate::{
    agents::InUse,
    db::{Finish, RunQuery},
    lifecycle::Services,
    ticket::{Owed, Ticket},
    workflow::{
        model::{AgentStep, Edge, EdgeOn, Graph, Node, NodeKind, SystemAction},
        plan::{Advance, Outcome, OutcomeKind, StepStatus},
        records::{Run, StepRun},
    },
};
use anyhow::{Context, Result, bail};
use serde_json::json;

/// Let a stopped run go on to its publish step. A stopped agent step counts
/// as done, with what it reported; a stopped system step runs again. Refuses,
/// changing nothing, when the way to the pull request needs another agent
/// turn or an answer. A ticket no workflow drives stays as it is.
///
/// The agent did not say that this work is ready, so the branch owes a check
/// run, also in a workflow without a checks step.
pub async fn publish_stopped(svc: &Services, ticket: &mut Ticket, by: &str) -> Result<()> {
    let Some(run) = svc.store.active_run(ticket.id)? else {
        return refuse_ended(svc, ticket.id);
    };
    let graph = run_graph(svc, &run)?;
    let steps = svc.store.steps(run.id)?;
    let stopped = only_active(&graph, &steps)?;
    let node = graph
        .node(&stopped.node)
        .with_context(|| format!("no step {} in the workflow", stopped.node))?;
    match &node.kind {
        NodeKind::Agent(spec) => {
            let outcome = taken_as_done(stopped);
            let next = follow(&graph, &steps, &stopped.plan(), &outcome);
            check_next(&graph, node, &next)?;
            check_outputs(&graph, node, spec, &outcome)?;
            check_work(svc, ticket).await?;
            // Saved before the run moves on: were the daemon to stop in between,
            // the branch would be pushed without the check run it owes.
            ticket.recheck = Owed::Due;
            svc.store.save(ticket)?;
            count_as_done(svc, &run, stopped, (&outcome, &next), by)
        }
        // Unblocking the ticket runs it again. A review step that refreshes a
        // stacked branch pushes by itself.
        NodeKind::System(s) if s.action == SystemAction::AwaitReview && ticket.refresh.is_due() => {
            Ok(())
        }
        NodeKind::System(_) => check_way(&graph, node, &[&node.id]),
        _ => bail!("the workflow waits for an answer at step {}", node.name),
    }
}

/// The branch has work on it. Without any, the stopped step would count as done
/// and unblocking the ticket could never give the agent another turn at it.
async fn check_work(svc: &Services, ticket: &Ticket) -> Result<()> {
    let (Some(worktree), Some(base)) = (&ticket.worktree, ticket.base_ref()) else {
        return Ok(());
    };
    if ticket.has_pr() || !worktree.exists() {
        return Ok(());
    }
    if !svc.workspace.has_work(worktree, &base).await? {
        bail!(
            "the agent changed nothing on the branch of ticket {}: there is nothing to publish",
            ticket.id
        );
    }
    Ok(())
}

/// A run that ended starts again from its first step, which needs the agent.
fn refuse_ended(svc: &Services, ticket: i64) -> Result<()> {
    let query = RunQuery {
        ticket: Some(ticket),
        limit: 1,
        ..RunQuery::default()
    };
    if svc.store.runs(&query)?.0.is_empty() {
        return Ok(());
    }
    bail!(
        "the workflow run of ticket {ticket} has ended, so no step is left to publish its work: \
         unblocking the ticket starts a new run"
    )
}

/// The one step the run stopped at. A join that waits for it is not another.
fn only_active<'a>(graph: &Graph, steps: &'a [StepRun]) -> Result<&'a StepRun> {
    let is_join = |s: &StepRun| {
        graph
            .node(&s.node)
            .is_some_and(|n| matches!(n.kind, NodeKind::Join(_)))
    };
    let active: Vec<&StepRun> = steps
        .iter()
        .filter(|s| s.status.is_active() && !is_join(s))
        .collect();
    match active.as_slice() {
        [step] => Ok(step),
        [] => bail!("the workflow run has no step to go on from"),
        many => {
            let names: Vec<&str> = many.iter().map(|s| s.node.as_str()).collect();
            bail!(
                "the workflow is not finished with steps {}: publishing takes over from one \
                 stopped step only",
                names.join(", ")
            )
        }
    }
}

/// How a stopped agent step ends when its work is published as it is.
fn taken_as_done(step: &StepRun) -> Outcome {
    let reported = step.outcome.clone().unwrap_or_default();
    Outcome {
        kind: OutcomeKind::Completed,
        error: None,
        ..reported
    }
}

/// What follows the stopped step leads to the pull request.
fn check_next(graph: &Graph, stopped: &Node, next: &Advance) -> Result<()> {
    if let Some((status, why)) = &next.finish {
        let why = why.as_ref().map(|w| format!(": {w}")).unwrap_or_default();
        bail!(
            "the workflow has nothing to publish after step {}: its run would end {}{why}",
            stopped.name,
            status.as_str()
        );
    }
    let ids: Vec<&str> = next
        .create
        .iter()
        .filter(|s| s.status.is_active())
        .map(|s| s.node.as_str())
        .collect();
    let agent = ids
        .iter()
        .filter_map(|id| graph.node(id))
        .find(|n| needs_agent(n));
    if let Some(agent) = agent {
        bail!(
            "the workflow goes on with agent step {} after step {}: publishing would skip it. \
             Unblock the ticket to continue the workflow",
            agent.name,
            stopped.name
        );
    }
    check_way(graph, stopped, &ids)
}

/// A publish step can be reached from `starts` without an agent step on the
/// way, and no fork on the way starts one beside it.
fn check_way(graph: &Graph, stopped: &Node, starts: &[&str]) -> Result<()> {
    let way = before_publish(graph, starts);
    let forks_agent = way
        .iter()
        .filter(|n| matches!(n.kind, NodeKind::Fork))
        .any(|f| {
            let branches = before_publish(graph, &followers(graph, f));
            branches.iter().any(|n| needs_agent(n))
        });
    if forks_agent || !way.iter().any(|n| is_publish(n)) {
        bail!(
            "the workflow reaches no publish step after step {} without another agent step. \
             Unblock the ticket to continue the workflow",
            stopped.name
        );
    }
    Ok(())
}

/// The nodes the run can go through from `starts`, up to and with the first
/// publish or agent step on each way.
fn before_publish<'a>(graph: &'a Graph, starts: &[&'a str]) -> Vec<&'a Node> {
    let mut open = starts.to_vec();
    let mut seen: Vec<&Node> = Vec::new();
    while let Some(id) = open.pop() {
        let Some(node) = graph.node(id) else {
            continue;
        };
        if seen.iter().any(|n| n.id == node.id) {
            continue;
        }
        seen.push(node);
        if !is_publish(node) && !needs_agent(node) {
            open.extend(followers(graph, node));
        }
    }
    seen
}

fn followers<'a>(graph: &'a Graph, node: &'a Node) -> Vec<&'a str> {
    graph
        .outgoing(&node.id)
        .filter(|e| e.on == EdgeOn::Completed)
        .map(|e| e.to.as_str())
        .collect()
}

fn is_publish(node: &Node) -> bool {
    matches!(&node.kind, NodeKind::System(s) if s.action == SystemAction::Publish)
}

/// A stopped step may leave out outputs its contract requires. A condition
/// that reads one would take its default edge, and could pass by an approval.
fn check_outputs(graph: &Graph, stopped: &Node, spec: &AgentStep, outcome: &Outcome) -> Result<()> {
    let conditions: Vec<&Node> = before_publish(graph, &followers(graph, stopped))
        .into_iter()
        .filter(|n| matches!(n.kind, NodeKind::Condition))
        .collect();
    let missing = spec
        .outputs
        .iter()
        .filter(|f| f.required && !outcome.outputs.contains_key(&f.name))
        .find(|f| {
            conditions
                .iter()
                .flat_map(|c| graph.outgoing(&c.id))
                .any(|e| reads(e, &stopped.id, &f.name))
        });
    if let Some(field) = missing {
        bail!(
            "step {} stopped before it reported {}, which a condition before the publish step \
             reads. Unblock the ticket to continue the workflow",
            stopped.name,
            field.name
        );
    }
    Ok(())
}

/// Whether the edge's condition reads `field` of `node`. A CEL expression
/// that only mentions the field counts too: that refuses rather than skips.
fn reads(edge: &Edge, node: &str, field: &str) -> bool {
    let tested = edge
        .when
        .as_ref()
        .is_some_and(|p| p.tests().iter().any(|t| t.target() == Some((node, field))));
    tested || edge.cel.as_ref().is_some_and(|c| c.contains(field))
}

/// Whether running the node always takes an agent turn.
fn needs_agent(node: &Node) -> bool {
    match &node.kind {
        NodeKind::Agent(_) => true,
        NodeKind::System(s) => s.action == SystemAction::AddressReview,
        _ => false,
    }
}

/// End the stopped step and close its request. The step goes first: were the
/// request answered alone, nothing would be left to wait for or to run.
fn count_as_done(
    svc: &Services,
    run: &Run,
    step: &StepRun,
    (outcome, next): (&Outcome, &Advance),
    by: &str,
) -> Result<()> {
    let finish = Finish {
        step: step.id,
        expected: step.status,
        status: StepStatus::Done,
        outcome,
    };
    if !svc.store.finish_step(run.id, &finish, next)? {
        bail!(InUse("the workflow moved on meanwhile: try again".into()));
    }
    let at = (run.id, Some(step.id));
    let response = json!({ "published": true });
    for i in svc.store.interventions(None, Some(run.id), true)? {
        if i.step_id == step.id && svc.store.answer_intervention(i.id, &response, by)? {
            let payload = json!({ "id": i.id, "kind": i.kind, "response": response });
            svc.store
                .run_event(run.ticket_id, at, "INTERVENTION_ANSWERED", &payload)?;
        }
    }
    let payload = json!({ "node": step.node, "attempt": step.attempt, "outcome": outcome.kind,
                          "summary": outcome.summary, "published_by": by });
    svc.store
        .run_event(run.ticket_id, at, "STEP_FINISHED", &payload)
}
