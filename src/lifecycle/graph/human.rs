//! Where a run waits for people: human steps, essential questions, and
//! steps that stopped with no edge for their outcome. Also where a run
//! learns what happened to its pull request.

use super::{
    follow, plan_steps, run_graph, shown, system::rejection_is_guidance, waiting_retries,
    waiting_reviews,
};
use crate::{
    db::{Conflict, Finish},
    lifecycle::{Answer, BLOCKED_LABEL, Services, unblock},
    ticket::{State, Ticket},
    workflow::{
        model::{Graph, HumanKind, HumanStep, NodeKind, SystemAction},
        plan::{self, Advance, NewStep, Outcome, OutcomeKind, RunStatus, StepStatus},
        records::{Intervention, InterventionKind, InterventionStatus, Run, StepRun},
    },
};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

/// Ask a person about a step that stopped with no edge for its outcome.
pub(super) fn suspend(
    svc: &Services,
    run: &Run,
    step: &plan::Step,
    outcome: &Outcome,
) -> Result<()> {
    let (kind, request) = if outcome.kind == OutcomeKind::NeedsInput {
        let questions: Vec<&str> = outcome
            .questions
            .iter()
            .filter(|q| q.essential)
            .map(|q| q.text.as_str())
            .collect();
        let request = json!({ "summary": outcome.summary, "questions": questions });
        (InterventionKind::Question, request)
    } else {
        let why = outcome
            .error
            .clone()
            .unwrap_or_else(|| outcome.summary.clone());
        (
            InterventionKind::Unblock,
            json!({ "summary": outcome.summary, "reason": why }),
        )
    };
    ask(svc, run, step.id, kind, &request)
}

/// Open a request for a person and record it, with its reason.
fn ask(
    svc: &Services,
    run: &Run,
    step: i64,
    kind: InterventionKind,
    request: &Value,
) -> Result<()> {
    svc.store.together(|| {
        let id = svc.store.open_intervention(run.id, step, kind, request)?;
        let opened = svc.store.intervention(id)?.context("the request is gone")?;
        let payload = json!({
            "id": id, "kind": kind, "node": opened.node, "reason": opened.reason(),
        });
        let at = (run.id, Some(step));
        svc.store
            .run_event(run.ticket_id, at, "INTERVENTION_OPENED", &payload)
    })
}

/// Ask a person for every human step that waits without a request.
pub(super) fn open_for_new_steps(svc: &Services, run: &Run, graph: &Graph) -> Result<()> {
    let asked: Vec<i64> = svc
        .store
        .interventions(None, Some(run.id), false)?
        .iter()
        .map(|i| i.step_id)
        .collect();
    let steps = svc.store.steps(run.id)?;
    for step in &steps {
        let Some(NodeKind::Human(h)) = graph.node(&step.node).map(|n| &n.kind) else {
            continue;
        };
        if step.status != StepStatus::Waiting || asked.contains(&step.id) {
            continue;
        }
        let (kind, request) = request_of(h, step, &steps);
        ask(svc, run, step.id, kind, &request)?;
    }
    Ok(())
}

/// What a human step asks: its kind, and the request with what it shows
/// and, when the run asks it again, which time this is.
fn request_of(h: &HumanStep, step: &StepRun, steps: &[StepRun]) -> (InterventionKind, Value) {
    let kind = match h.ask {
        HumanKind::Approval => InterventionKind::Approval,
        HumanKind::Input => InterventionKind::Input,
    };
    let mut request = json!({ "prompt": h.prompt, "fields": h.fields });
    if step.visit > 1 {
        request["visit"] = json!(step.visit);
    }
    if !h.show.is_empty() {
        request["shown"] = shown(&plan_steps(steps), &h.show);
    }
    (kind, request)
}

/// The earlier outputs a human step shows, by their `node.output` path,
/// from the latest completed run of each node; a path nothing reported yet
/// is left out.
fn shown(steps: &[plan::Step], paths: &[String]) -> Value {
    let mut values = Map::new();
    for path in paths {
        let Some((node, field)) = path.split_once('.') else {
            continue;
        };
        if let Some(value) = plan::lookup(steps, node, field).filter(|v| !v.is_null()) {
            values.insert(path.clone(), value);
        }
    }
    Value::Object(values)
}

/// A person let the blocked ticket go on: its run goes on at once, as far as
/// unblocking answers what it waited for. For the save of the ticket
/// ([`crate::db::Store::save_with`]).
pub fn resume_run(svc: &Services, ticket: &Ticket) -> Result<()> {
    let Some(run) = svc.store.active_run(ticket.id)? else {
        return Ok(());
    };
    let open = svc.store.interventions(None, Some(run.id), true)?;
    resume(svc, &run, &run_graph(svc, &run)?, &open)
}

/// Settle the requests in `open`, as far as unblocking answers them. Guidance,
/// a reviewer's comment, `amaru unblock` and removing the label all unblock, so
/// none of them may answer a gate: an approval, or an input form with required
/// fields, waits for its answer on the web page.
pub(super) fn resume(
    svc: &Services,
    run: &Run,
    graph: &Graph,
    open: &[Intervention],
) -> Result<()> {
    for i in open.iter().filter(|i| !needs_page(i)) {
        let response = json!({ "approved": true, "resumed": true });
        if svc.store.answer_intervention(i.id, &response, "unblock")? {
            // Unblocking approves, so it never rejects.
            resolve(svc, run, graph, i, &response)?;
        }
    }
    let_run(svc, run)?;
    // Last, so that a human step the run reached while no job drove it (an
    // operator published the step before it) is asked, not answered.
    open_for_new_steps(svc, run, graph)
}

/// Let a suspended run go on. One that ended meanwhile stays ended.
fn let_run(svc: &Services, run: &Run) -> Result<()> {
    let now = svc.store.run(run.id)?;
    if now.is_some_and(|r| r.status == RunStatus::Suspended) {
        let status = RunStatus::Running;
        svc.store.set_run_status(run.id, status, None)?;
    }
    Ok(())
}

/// Only an answer on the web page (or its API) settles this request:
/// unblocking the ticket must not.
fn needs_page(i: &Intervention) -> bool {
    match i.kind {
        InterventionKind::Approval => true,
        InterventionKind::Input => i.has_required(),
        InterventionKind::Question | InterventionKind::Unblock => false,
    }
}

/// The request a blocked run names, and where a person answers: on the
/// web page only when none of the open requests resumes on unblock. When
/// one does, the reason names that one, so that the comment's "removing the
/// label lets it continue" fits it.
pub(super) fn blocking(open: &[Intervention]) -> Option<(&Intervention, Answer)> {
    match open.iter().find(|i| !needs_page(i)) {
        Some(i) => Some((i, Answer::Anywhere)),
        None => open.first().map(|i| (i, Answer::OnPage)),
    }
}

/// The request a ticket waits for when it is blocked only for requests
/// that need an answer on the web page: unblocking it would only block it
/// again. A run is suspended only while it waits for its requests: when
/// its job rests (`Job::rest`), or when an advance suspends it (`apply` in
/// `src/db/workflows.rs`), which always opens an Unblock or Question
/// request, neither of which needs the page. A ticket blocked for another
/// reason (an error, a step out of retries) while a parallel branch waits
/// for an approval has a run still running, and unblocking it is safe:
/// `resume` leaves the approval open.
pub fn waits_on_page(svc: &Services, ticket_id: i64) -> Result<Option<Intervention>> {
    let Some(run) = svc.store.active_run(ticket_id)? else {
        return Ok(None);
    };
    if run.status != RunStatus::Suspended {
        return Ok(None);
    }
    let open = svc.store.interventions(None, Some(run.id), true)?;
    if open.iter().all(needs_page) {
        return Ok(open.into_iter().next());
    }
    Ok(None)
}

/// Suspend the run of a request its ticket is blocked for. When a person
/// answered it meanwhile, the ticket must not be blocked for it (`Conflict`).
pub fn suspend_for(svc: &Services, request: &Intervention) -> Result<()> {
    let now = svc.store.intervention(request.id)?;
    if now.is_none_or(|i| i.status != InterventionStatus::Open) {
        let id = request.ticket_id;
        return Err(Conflict { id }.into());
    }
    let status = RunStatus::Suspended;
    svc.store.set_run_status(request.run_id, status, None)
}

/// Answer an intervention from the web page, then let the ticket go on. The
/// answer, what it does to the run and the ticket are saved together. A
/// rejection that ends the run keeps the ticket blocked instead, with the
/// rejection as its reason: a person said no, so the workflow must not start
/// over by itself.
pub async fn answer(svc: &Services, id: i64, response: &Value, by: &str) -> Result<()> {
    let settled = svc
        .store
        .together(|| settle_answer(svc, id, response, by))?;
    match settled {
        Settled::Unblocked(ticket) => {
            // The answer and the ticket are saved already: a label left behind
            // must not keep the ticket blocked.
            crate::lifecycle::try_unlabel(svc, &ticket, BLOCKED_LABEL).await;
        }
        // The ticket is saved as blocked already, with the reason on the page:
        // failing now would leave the answer recorded and report an error.
        Settled::Rejected(ticket) => crate::scheduler::log_err(
            crate::lifecycle::say_blocked(svc, &ticket).await,
            &format!(
                "{}: cannot post the rejection on the issue",
                ticket.reference()
            ),
        ),
        Settled::Running => {}
    }
    Ok(())
}

/// What an answer left to do on the issue.
enum Settled {
    /// The blocked ticket goes on: its label goes.
    Unblocked(Box<Ticket>),
    /// The ticket stays blocked: the issue says why.
    Rejected(Box<Ticket>),
    /// Nothing: the ticket belongs to its job, running or next.
    Running,
}

/// Record the answer, its run and its ticket. For [`crate::db::Store::together`].
fn settle_answer(svc: &Services, id: i64, response: &Value, by: &str) -> Result<Settled> {
    let i = svc
        .store
        .intervention(id)?
        .with_context(|| format!("no intervention {id}"))?;
    let run = svc.store.run(i.run_id)?.context("the run is gone")?;
    let graph = run_graph(svc, &run)?;
    check_answer(&graph, &i, response)?;
    if !svc.store.answer_intervention(id, response, by)? {
        bail!(crate::agents::InUse(
            "this request was already answered or closed".into()
        ));
    }
    let next = resolve(svc, &run, &graph, &i, response)?;
    let mut ticket = boxed_ticket(svc, run.ticket_id)?;
    if i.kind != InterventionKind::Unblock {
        // The answer is not about the text the guard stopped the ticket on.
        ticket.forget_rejected();
    }
    if let Some(reason) = next.rejection() {
        let comment = response["comment"].as_str().unwrap_or_default();
        let payload = json!({ "by": by, "comment": comment });
        let at = (run.id, Some(i.step_id));
        svc.store.run_event(ticket.id, at, "REJECTED", &payload)?;
        if ticket.state == State::Blocked {
            return stay_blocked(svc, ticket, &run, reason);
        }
    }
    // Given now, before a job runs: guidance that comes during a turn stops it.
    rejection_as_guidance(svc, (&run, &graph, &i), &next, (response, by))?;
    // Any other request stays open: when the run has nothing else to do, the
    // ticket stops for it again.
    unblock_answered(svc, ticket, by, |_| let_run(svc, &run))
}

/// The ticket `id`, boxed: a `Ticket` on the stack of `settle_answer` passes
/// clippy's stack size limit.
fn boxed_ticket(svc: &Services, id: i64) -> Result<Box<Ticket>> {
    let ticket = svc.store.get(id)?.context("no such ticket")?;
    Ok(Box::new(ticket))
}

/// A person who rejects an approval with a comment says why: the agent of
/// the step the rejection goes back to reads it as guidance, as from the web
/// page (`actions::guide`), when that step takes guidance.
fn rejection_as_guidance(
    svc: &Services,
    (run, graph, i): (&Run, &Graph, &Intervention),
    next: &Advance,
    (response, by): (&Value, &str),
) -> Result<()> {
    let guided = |n: &NewStep| {
        graph
            .node(&n.node)
            .is_some_and(|n| rejection_is_guidance(&n.kind))
    };
    if next.rejection().is_some() || !next.create.iter().any(guided) {
        return Ok(());
    }
    let comment = response["comment"]
        .as_str()
        .map(str::trim)
        .unwrap_or_default();
    let rejected = i.kind == InterventionKind::Approval && response["approved"] == json!(false);
    if !rejected || comment.is_empty() {
        return Ok(());
    }
    let text = format!("A person rejected \"{}\": {comment}", i.node);
    svc.store.add_guidance(run.ticket_id, by, &text, None)?;
    let payload = json!({ "by": by, "text": text, "rejected": i.node });
    svc.store.event(run.ticket_id, "GUIDANCE", &payload)
}

/// End the run a person rejected while its ticket was blocked for them already:
/// it stays blocked, with the rejection as its reason, and needs no job for it.
fn stay_blocked(
    svc: &Services,
    mut ticket: Box<Ticket>,
    run: &Run,
    reason: &str,
) -> Result<Settled> {
    let status = RunStatus::Cancelled;
    svc.store.end_run(run.id, status, Some(reason))?;
    finished(
        svc,
        run,
        &json!({ "status": status, "why": reason, "rejected": true }),
    )?;
    // `blocked_from` stays: unblocking goes back to a step state, and the
    // next drive starts a new run.
    ticket.reason = Some(reason.to_owned());
    ticket.blocked_at = Some(crate::db::now());
    svc.store.save(&mut ticket)?;
    Ok(Settled::Rejected(ticket))
}

/// Record that a run ended.
pub(super) fn finished(svc: &Services, run: &Run, how: &Value) -> Result<()> {
    svc.store
        .run_event(run.ticket_id, (run.id, None), "RUN_FINISHED", how)
}

/// Whether a person ended the run by rejecting a step, from its `RUN_FINISHED`
/// event.
pub(super) fn rejected(svc: &Services, run: &Run) -> Result<bool> {
    let end = svc
        .store
        .last_run_event(run.ticket_id, run.id, "RUN_FINISHED")?;
    Ok(end.is_some_and(|e| e.payload["rejected"].as_bool() == Some(true)))
}

/// Unblock the run's ticket after its intervention was answered, so it goes on.
fn unblock_answered(
    svc: &Services,
    mut ticket: Box<Ticket>,
    by: &str,
    also: impl FnOnce(&Ticket) -> Result<()>,
) -> Result<Settled> {
    if ticket.state != State::Blocked {
        return Ok(Settled::Running);
    }
    let unblocked = crate::lifecycle::unblocked_event(&ticket, by);
    unblock(&mut ticket);
    shown::go_on(svc, &mut ticket, unblocked, also)?;
    Ok(Settled::Unblocked(ticket))
}

/// What the person said who rejected an approval and so sent the run back:
/// the comment of step `from`, the one the step that runs now follows from,
/// when it was a rejection with one.
pub(crate) fn rejection_comment(svc: &Services, from: Option<i64>) -> Result<Option<String>> {
    let from = from.map(|id| svc.store.step(id)).transpose()?.flatten();
    let outputs = from.and_then(|s| s.outcome).map(|o| o.outputs);
    let rejected = outputs.filter(|o| o.get("approved") == Some(&json!(false)));
    let comment = rejected.and_then(|o| Some(o.get("comment")?.as_str()?.trim().to_owned()));
    Ok(comment.filter(|c| !c.is_empty()))
}

/// An input form's required fields are filled in.
fn check_answer(graph: &Graph, i: &Intervention, response: &Value) -> Result<()> {
    let Some(NodeKind::Human(h)) = graph.node(&i.node).map(|n| &n.kind) else {
        return Ok(());
    };
    if h.ask == HumanKind::Approval && response["approved"].as_bool().is_none() {
        bail!("say whether you approve");
    }
    for f in h.fields.iter().filter(|f| f.required) {
        let given = &response["values"][&f.name];
        if given.is_null() || given.as_str().is_some_and(|s| s.trim().is_empty()) {
            bail!("fill in {}", f.name);
        }
    }
    Ok(())
}

/// Act on an answer: a human step completes; a stopped step runs again. What
/// follows for the run.
fn resolve(
    svc: &Services,
    run: &Run,
    graph: &Graph,
    i: &Intervention,
    response: &Value,
) -> Result<Advance> {
    let step = svc.store.step(i.step_id)?.context("the step is gone")?;
    let payload = json!({ "id": i.id, "kind": i.kind, "response": response });
    svc.store.run_event(
        run.ticket_id,
        (run.id, Some(step.id)),
        "INTERVENTION_ANSWERED",
        &payload,
    )?;
    match i.kind {
        InterventionKind::Approval | InterventionKind::Input => {
            complete_human(svc, run, graph, &step, response)
        }
        InterventionKind::Question | InterventionKind::Unblock => retry(svc, run, &step),
    }
}

fn complete_human(
    svc: &Services,
    run: &Run,
    graph: &Graph,
    step: &StepRun,
    response: &Value,
) -> Result<Advance> {
    let approved = response["approved"].as_bool().unwrap_or(true);
    let mut outputs: Map<String, Value> =
        response["values"].as_object().cloned().unwrap_or_default();
    outputs.insert("approved".into(), json!(approved));
    if let Some(comment) = response["comment"].as_str() {
        outputs.insert("comment".into(), json!(comment));
    }
    let kind = if approved {
        OutcomeKind::Completed
    } else {
        OutcomeKind::Failed
    };
    let outcome = Outcome {
        outputs,
        summary: response["comment"].as_str().unwrap_or_default().to_owned(),
        ..Outcome::of(kind)
    };
    settle_waiting(svc, run, graph, step, &outcome)
}

/// Deliver a discussion's next message to its run: settle the waiting
/// `AwaitGuidance` step with `result = message` so the run loops back to the
/// agent step, which folds the pending message into its reply. True when a step
/// was settled. (Closing is not here: resolving a discussion ends the ticket
/// and its run in one save, `actions::resolve_discussion`.)
pub fn deliver_guidance(svc: &Services, ticket_id: i64) -> Result<bool> {
    let Some(run) = svc.store.active_run(ticket_id)? else {
        return Ok(false);
    };
    let graph = run_graph(svc, &run)?;
    for step in svc.store.steps(run.id)? {
        let awaiting = matches!(graph.node(&step.node).map(|n| &n.kind),
            Some(NodeKind::System(s)) if s.action == SystemAction::AwaitGuidance);
        if awaiting && step.status == StepStatus::Waiting {
            let mut outcome = Outcome::of(OutcomeKind::Completed);
            outcome.outputs.insert("result".into(), json!("message"));
            // The discussion goes on: the run loops back to its agent step.
            settle_waiting(svc, &run, &graph, &step, &outcome)?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// End a waiting step with its outcome and apply what follows. What ends the
/// run is left to the job of the ticket, which then stops with it in one save
/// (`Job::end_ticket`).
fn settle_waiting(
    svc: &Services,
    run: &Run,
    graph: &Graph,
    step: &StepRun,
    outcome: &Outcome,
) -> Result<Advance> {
    let next = follow(graph, &svc.store.steps(run.id)?, &step.plan(), outcome);
    if next.finish.is_some() {
        svc.store.leave_to_job(step.id, outcome)?;
        return Ok(next);
    }
    svc.store
        .finish_step(run.id, &ended(step, outcome), &next)?;
    open_for_new_steps(svc, run, graph)?;
    Ok(next)
}

/// How a waiting step ended.
fn ended<'a>(step: &StepRun, outcome: &'a Outcome) -> Finish<'a> {
    let status = if outcome.kind == OutcomeKind::Failed {
        StepStatus::Failed
    } else {
        StepStatus::Done
    };
    Finish {
        step: step.id,
        expected: StepStatus::Waiting,
        status,
        outcome,
    }
}

/// Run a stopped step again, as a new attempt that follows from it.
fn retry(svc: &Services, run: &Run, step: &StepRun) -> Result<Advance> {
    let attempts = svc.store.steps(run.id)?;
    let last = attempts
        .iter()
        .filter(|s| s.node == step.node && s.visit == step.visit)
        .map(|s| s.attempt)
        .max()
        .unwrap_or(step.attempt);
    let next = Advance {
        create: vec![NewStep {
            node: step.node.clone(),
            visit: step.visit,
            attempt: last + 1,
            status: StepStatus::Pending,
            outcome: None,
            from_step: Some(step.id),
        }],
        ..Advance::default()
    };
    let outcome = step.outcome.clone().unwrap_or_default();
    let finish = Finish {
        step: step.id,
        expected: StepStatus::Waiting,
        status: StepStatus::Failed,
        outcome: &outcome,
    };
    svc.store.finish_step(run.id, &finish, &next)?;
    Ok(next)
}

/// End the wait for the second try of a failed build. For the save of the
/// ticket ([`crate::db::Store::save_with`]).
pub fn end_retry(svc: &Services, ticket: &Ticket, passed: bool) -> Result<()> {
    let Some(run) = svc.store.active_run(ticket.id)? else {
        return Ok(());
    };
    let graph = run_graph(svc, &run)?;
    let mut outcome = Outcome::of(OutcomeKind::Completed);
    outcome.outputs.insert("passed".into(), json!(passed));
    for step in waiting_retries(&graph, &svc.store.steps(run.id)?) {
        settle_waiting(svc, &run, &graph, step, &outcome)?;
    }
    Ok(())
}

/// How the wait for a pull request's review ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewEnd {
    /// The pull request merged: the ticket is done.
    Merged,
    /// The pull request or the issue closed, or a person cancelled the ticket.
    Closed,
    /// New feedback, or the operator's guidance: the work goes on.
    Changes,
    /// A person pressed Promote on a fork-first ticket: the upstream texts are
    /// drafted next.
    Promote,
}

impl ReviewEnd {
    /// The `result` a review step reports, which the edges after it test.
    pub(super) const fn result(self) -> &'static str {
        match self {
            Self::Merged => "merged",
            Self::Closed => "closed",
            Self::Changes => "changes",
            Self::Promote => "promote",
        }
    }

    /// How the ticket's run ends with it; none when the work goes on.
    const fn run_ends(self) -> Option<RunStatus> {
        match self {
            Self::Merged => Some(RunStatus::Succeeded),
            Self::Closed => Some(RunStatus::Cancelled),
            Self::Changes | Self::Promote => None,
        }
    }
}

/// The review wait of a ticket's run, when it waits in one.
fn review_wait(svc: &Services, ticket: &Ticket) -> Result<Option<ReviewWait>> {
    let Some(run) = svc.store.active_run(ticket.id)? else {
        return Ok(None);
    };
    let graph = run_graph(svc, &run)?;
    let step = svc.store.steps(run.id)?.into_iter().find(|step| {
        step.status == StepStatus::Waiting
            && matches!(graph.node(&step.node).map(|n| &n.kind),
                Some(NodeKind::System(s)) if s.action == SystemAction::AwaitReview)
    });
    Ok(step.map(|step| (graph, step)))
}

/// The graph of a run waiting in a review step, and the waiting step.
type ReviewWait = (Graph, StepRun);

/// The review wait Promote would end, or why the ticket's workflow cannot
/// promote it: it does not wait in a review step, or has no Promote step or
/// no branch for the `promote` review result after that step.
fn promotable_wait(svc: &Services, ticket: &Ticket) -> Result<Result<ReviewWait, String>> {
    let Some((graph, step)) = review_wait(svc, ticket)? else {
        let reference = ticket.reference();
        return Ok(Err(format!(
            "{reference} is not waiting in a workflow's review step"
        )));
    };
    let promote = json!("promote");
    let branches = crate::workflow::plan::branches_on(&graph, &step.node, "result", &promote);
    if !graph.promotes() || !branches {
        return Ok(Err(format!(
            "{}'s workflow cannot promote it: it needs a Promote step and a branch for the `promote` review result after step {}",
            ticket.reference(),
            step.node
        )));
    }
    Ok(Ok((graph, step)))
}

/// Why the ticket's workflow cannot take Promote now, or `None` when it can
/// (`actions::promote_refusal` shows it on the page).
pub fn promotion_blocked(svc: &Services, ticket: &Ticket) -> Result<Option<String>> {
    Ok(promotable_wait(svc, ticket)?.err())
}

/// A person pressed Promote on a fork-first ticket waiting for review: the
/// review wait ends with `promote`, and the run goes on with the steps that
/// follow it. The ticket is saved together with its run, in the state the run
/// then says.
pub fn request_promotion(svc: &Services, ticket: &mut Ticket, by: &str) -> Result<()> {
    if let Err(reason) = promotable_wait(svc, ticket)? {
        bail!("{reason}");
    }
    let payload = json!({ "by": by, "from": State::AwaitingReview });
    shown::go_on(svc, ticket, ("PROMOTE_REQUESTED", payload), |t| {
        end_review(svc, t, ReviewEnd::Promote)
    })
}

/// End the review wait of a ticket's run with what happened outside it, and the
/// run itself when the ticket ended, at whatever step it was. For the save of
/// the ticket ([`crate::db::Store::save_with`]).
pub fn end_review(svc: &Services, ticket: &Ticket, end: ReviewEnd) -> Result<()> {
    let Some(run) = svc.store.active_run(ticket.id)? else {
        return Ok(());
    };
    let graph = run_graph(svc, &run)?;
    let steps = svc.store.steps(run.id)?;
    for step in waiting_reviews(&graph, &steps) {
        let mut outcome = Outcome::of(OutcomeKind::Completed);
        let result = json!(end.result());
        outcome.outputs.insert("result".into(), result);
        if end.run_ends().is_some() {
            let passed = follow(&graph, &steps, &step.plan(), &outcome).passed();
            svc.store
                .finish_step(run.id, &ended(step, &outcome), &passed)?;
        } else {
            settle_waiting(svc, &run, &graph, step, &outcome)?;
        }
    }
    let Some(status) = end.run_ends() else {
        return Ok(());
    };
    // A merge needs no explanation; any other end may cut a step short.
    let why = (end != ReviewEnd::Merged).then(|| format!("the ticket is {}", ticket.state));
    svc.store.end_run(run.id, status, why.as_deref())?;
    finished(svc, &run, &json!({ "status": status, "why": why }))
}
