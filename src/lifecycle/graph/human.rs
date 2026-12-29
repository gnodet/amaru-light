//! Where a run waits for people: human steps, essential questions, and
//! steps that stopped with no edge for their outcome. Also where a run
//! learns what happened to its pull request.

use super::{follow, run_graph, waiting_reviews};
use crate::{
    db::Finish,
    lifecycle::{Answer, BLOCKED_LABEL, Services, unblock},
    ticket::{State, Ticket},
    workflow::{
        model::{EdgeOn, Graph, HumanKind, HumanStep, NodeKind, SystemAction},
        plan::{self, Advance, NewStep, Outcome, OutcomeKind, RunStatus, StepStatus},
        records::{Intervention, InterventionKind, Run, StepRun},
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
    let id = svc
        .store
        .open_intervention(run.id, step.id, kind, &request)?;
    let payload = json!({ "id": id, "kind": kind, "node": step.node });
    svc.store.run_event(
        run.ticket_id,
        (run.id, Some(step.id)),
        "INTERVENTION_OPENED",
        &payload,
    )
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
        let id = svc
            .store
            .open_intervention(run.id, step.id, kind, &request)?;
        let payload = json!({ "id": id, "kind": kind, "node": step.node });
        svc.store.run_event(
            run.ticket_id,
            (run.id, Some(step.id)),
            "INTERVENTION_OPENED",
            &payload,
        )?;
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
        request["shown"] = shown(&super::plan_steps(steps), &h.show);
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

/// What the issue comment says when the run waits for a person.
///
/// Written in the indicative, never as an instruction to the reader: this
/// text is quoted in the comment a blocked ticket posts on the issue, and
/// the guard screens that issue's comments on the next turn
/// (`lifecycle::screen`). "Approve or reject it on the web page" reads as a
/// prompt injection to the classifier and blocks the ticket on Amaru's own
/// comment; "the answer is given on the web page" does not.
pub(super) fn reason(i: &Intervention) -> String {
    let text = |key: &str| {
        i.request[key]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let round = round(&i.request);
    match i.kind {
        InterventionKind::Approval => format!(
            "the workflow waits for an approval{round}: {} The answer is given on the web \
             page: guidance, comments and unblocking do not answer it.",
            sentence(&text("prompt"))
        ),
        InterventionKind::Input if has_required(&i.request) => format!(
            "the workflow waits for input{round}: {} The form on the web page takes the \
             answer: guidance, comments and unblocking do not answer it.",
            sentence(&text("prompt"))
        ),
        InterventionKind::Input => format!("the workflow waits for input: {}", text("prompt")),
        InterventionKind::Question => {
            let questions: Vec<&str> = i.request["questions"]
                .as_array()
                .map(|q| q.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            format!("waiting for an answer: {}", questions.join(" "))
        }
        InterventionKind::Unblock => text("reason"),
    }
}

/// " (round N)" for a step the run asks again, so that its notice is not
/// the last one word for word; nothing the first time.
fn round(request: &Value) -> String {
    request["visit"]
        .as_u64()
        .map_or_else(String::new, |v| format!(" (round {v})"))
}

/// `text` ending as a sentence does, for another one to follow.
fn sentence(text: &str) -> String {
    if text.ends_with(['.', '?', '!']) {
        text.to_owned()
    } else {
        format!("{text}.")
    }
}

/// A person unblocked the ticket: settle what the run waited for, as far
/// as unblocking answers it. Guidance, a reviewer's comment, `amaru
/// unblock` and removing the label all unblock it, so none of them may
/// answer a gate: an approval, or an input form with required fields,
/// waits for its answer on the web page.
pub(super) fn resume(svc: &Services, run: &Run, graph: &Graph) -> Result<()> {
    for i in svc.store.interventions(None, Some(run.id), true)? {
        if needs_page(&i) {
            continue;
        }
        let response = json!({ "approved": true, "resumed": true });
        if svc.store.answer_intervention(i.id, &response, "unblock")? {
            // Unblocking approves, so it never rejects.
            resolve(svc, run, graph, &i, &response)?;
        }
    }
    // Last, so that a human step the run reached while no job drove it (an
    // operator published the step before it) is asked, not answered.
    open_for_new_steps(svc, run, graph)
}

/// Only an answer on the web page (or its API) settles this request:
/// unblocking the ticket must not.
fn needs_page(i: &Intervention) -> bool {
    match i.kind {
        InterventionKind::Approval => true,
        InterventionKind::Input => has_required(&i.request),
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
/// request, neither of which needs the page. A ticket blocked for another reason (an error, a step
/// out of retries) while a parallel branch waits for an approval has a run
/// still running, and unblocking it is safe: `resume` leaves the approval
/// open.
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

fn has_required(request: &Value) -> bool {
    request["fields"]
        .as_array()
        .is_some_and(|f| f.iter().any(|f| f["required"].as_bool() == Some(true)))
}

/// Answer an intervention from the web page, then let the ticket go on. The
/// ticket is unblocked in its own frame (`unblock_answered`), so `answer`'s
/// large frame does not also hold a `Ticket`. A rejection that ends the run
/// keeps the ticket blocked instead, with the rejection as its reason: a
/// person said no, so the workflow must not start over by itself.
pub async fn answer(svc: &Services, id: i64, response: &Value, by: &str) -> Result<()> {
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
    match resolve(svc, &run, &graph, &i, response)? {
        Resolved::Goes => {
            rejection_as_guidance(svc, (&run, &i), response, by)?;
            unblock_answered(svc, run.ticket_id, by).await
        }
        Resolved::Rejected { reason } => {
            let rejection = Rejection {
                run: run.id,
                step: i.step_id,
                reason: &reason,
                by,
                comment: response["comment"].as_str().unwrap_or_default(),
            };
            keep_blocked_rejected(svc, run.ticket_id, &rejection).await
        }
    }
}

/// What an answer did to the run.
enum Resolved {
    /// The run goes on.
    Goes,
    /// A person rejected an approval with no `failed` edge: the run ended.
    Rejected { reason: String },
}

/// A rejection that ended a run, as the ticket records it.
struct Rejection<'a> {
    run: i64,
    step: i64,
    reason: &'a str,
    by: &'a str,
    comment: &'a str,
}

/// Keep the run's ticket blocked after a person rejected its approval, with
/// the rejection as its reason, and say so on the issue. A ticket that is
/// not blocked belongs to its job, running or next: only the event is
/// recorded here, and the job blocks the ticket when it sees the run
/// (`graph_run`, `end_ticket`). `blocked` in the event says which.
async fn keep_blocked_rejected(svc: &Services, ticket_id: i64, r: &Rejection<'_>) -> Result<()> {
    let mut ticket = svc.store.get(ticket_id)?.context("no such ticket")?;
    let blocked = ticket.state == State::Blocked;
    let payload = json!({ "by": r.by, "comment": r.comment, "blocked": blocked });
    let at = (r.run, Some(r.step));
    if !blocked {
        return svc.store.run_event(ticket_id, at, "REJECTED", &payload);
    }
    // `blocked_from` stays: unblocking goes back to a step state, and the
    // next drive starts a new run.
    ticket.reason = Some(r.reason.to_owned());
    ticket.blocked_at = Some(crate::db::now());
    svc.store
        .save_with_event(&mut ticket, Some(at), "REJECTED", &payload)?;
    // The ticket is saved as blocked already, with the reason on the page:
    // failing now would leave the answer recorded and report an error.
    if let Err(e) = crate::lifecycle::say_blocked(svc, &ticket, r.reason).await {
        crate::scheduler::log(&format!(
            "{}: cannot post the rejection on the issue: {e:#}",
            ticket.reference()
        ));
    }
    Ok(())
}

/// Unblock the run's ticket after its intervention was answered, so it goes on.
async fn unblock_answered(svc: &Services, ticket_id: i64, by: &str) -> Result<()> {
    let mut ticket = svc.store.get(ticket_id)?.context("no such ticket")?;
    if ticket.state == State::Blocked {
        unblock(&mut ticket);
        let unblocked = json!({ "to": ticket.state, "by": by });
        svc.store
            .save_with_event(&mut ticket, None, "UNBLOCKED", &unblocked)?;
        // The answer and the ticket are saved already: a label left behind
        // must not keep the ticket blocked.
        crate::lifecycle::try_unlabel(svc, &ticket, BLOCKED_LABEL).await;
    }
    Ok(())
}

/// A person who rejects an approval with a comment says why: the agent of
/// the steps the rejection goes back to reads it as guidance, as from the
/// web page (`actions::guide`).
fn rejection_as_guidance(
    svc: &Services,
    (run, i): (&Run, &Intervention),
    response: &Value,
    by: &str,
) -> Result<()> {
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

/// Act on an answer: a human step completes; a stopped step runs again.
fn resolve(
    svc: &Services,
    run: &Run,
    graph: &Graph,
    i: &Intervention,
    response: &Value,
) -> Result<Resolved> {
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
        InterventionKind::Question | InterventionKind::Unblock => {
            retry(svc, run, &step).map(|()| Resolved::Goes)
        }
    }
}

fn complete_human(
    svc: &Services,
    run: &Run,
    graph: &Graph,
    step: &StepRun,
    response: &Value,
) -> Result<Resolved> {
    let approved = response["approved"].as_bool().unwrap_or(true);
    let mut outputs: Map<String, Value> =
        response["values"].as_object().cloned().unwrap_or_default();
    outputs.insert("approved".into(), json!(approved));
    if let Some(comment) = response["comment"].as_str() {
        outputs.insert("comment".into(), json!(comment));
    }
    let rejected_edge = graph.outgoing(&step.node).any(|e| e.on == EdgeOn::Failed);
    if !approved && !rejected_edge {
        let approval = matches!(graph.node(&step.node).map(|n| &n.kind),
            Some(NodeKind::Human(h)) if h.ask == HumanKind::Approval);
        return end_rejected(svc, run, approval, response);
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
    settle_waiting(svc, run, graph, step, &outcome)?;
    Ok(Resolved::Goes)
}

/// A person rejected a human step with no `failed` edge: the run ends,
/// cancelled, with the rejection and its comment as the reason. `rejected`
/// in its `RUN_FINISHED` event tells it from a run that ended on a
/// `cancelled` end step.
fn end_rejected(svc: &Services, run: &Run, approval: bool, response: &Value) -> Result<Resolved> {
    let comment = response["comment"].as_str().unwrap_or_default().trim();
    let what = if approval {
        "the approval was rejected"
    } else {
        "the request was rejected"
    };
    let reason = if comment.is_empty() {
        what.to_owned()
    } else {
        format!("{what}: {comment}")
    };
    let status = RunStatus::Cancelled;
    svc.store.end_run(run.id, status, Some(&reason))?;
    svc.store.run_event(
        run.ticket_id,
        (run.id, None),
        "RUN_FINISHED",
        &json!({ "status": status, "why": reason, "rejected": true }),
    )?;
    Ok(Resolved::Rejected { reason })
}

/// How a run that ended without success was recorded.
pub(super) struct Ending {
    /// A person rejected a human step that had no `failed` edge.
    pub rejected: bool,
    /// The ticket stopped for a person since the run ended (or had ended
    /// already), so driving it again means that a person let it go on.
    pub stopped_since: bool,
}

/// How `run` ended, from its `RUN_FINISHED` event; `None` when it has none
/// (an end the job saw at once, or a run from before these events).
pub(super) fn ending(svc: &Services, run: &Run) -> Result<Option<Ending>> {
    let Some(end) = svc
        .store
        .last_run_event(run.ticket_id, run.id, "RUN_FINISHED")?
    else {
        return Ok(None);
    };
    let rejected = end.payload["rejected"].as_bool() == Some(true);
    let settled = end.payload["settled"].as_bool() == Some(true);
    let stopped_since = settled
        || svc
            .store
            .stop_events(run.ticket_id, end.id)?
            .iter()
            .any(stopped);
    Ok(Some(Ending {
        rejected,
        stopped_since,
    }))
}

/// Whether an event left the ticket stopped for a person.
fn stopped(e: &crate::db::Event) -> bool {
    let to = |s: State| e.payload["to"] == json!(s);
    match e.kind.as_str() {
        "STATE" => to(State::Blocked) || to(State::Cancelled),
        "CANCELLED" => true,
        "REJECTED" => e.payload["blocked"].as_bool() == Some(true),
        _ => false,
    }
}

/// End a waiting step with `outcome` and apply what follows.
fn settle_waiting(
    svc: &Services,
    run: &Run,
    graph: &Graph,
    step: &StepRun,
    outcome: &Outcome,
) -> Result<()> {
    let next = follow(graph, &svc.store.steps(run.id)?, &step.plan(), outcome);
    let status = if outcome.kind == OutcomeKind::Failed {
        StepStatus::Failed
    } else {
        StepStatus::Done
    };
    let finish = Finish {
        step: step.id,
        expected: StepStatus::Waiting,
        status,
        outcome,
    };
    let finished = svc.store.finish_step(run.id, &finish, &next)?;
    // An answer that ends the run ends it while no job runs it: the event
    // lets the next job stop the ticket for it rather than start over.
    if let Some((status, why)) = next.finish.as_ref().filter(|_| finished) {
        // Unless the ticket ended already, as with its pull request: a person
        // who takes it up again starts over.
        let ticket = svc.store.get(run.ticket_id)?;
        let settled = ticket.is_some_and(|t| t.state.is_terminal());
        svc.store.run_event(
            run.ticket_id,
            (run.id, None),
            "RUN_FINISHED",
            &json!({ "status": status, "why": why, "settled": settled }),
        )?;
    }
    open_for_new_steps(svc, run, graph)
}

/// Run a stopped step again, as a new attempt that follows from it.
fn retry(svc: &Services, run: &Run, step: &StepRun) -> Result<()> {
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
    Ok(())
}

/// What the review wait of a run turned into, by the ticket's state.
const fn review_result(ticket: &Ticket) -> Option<&'static str> {
    match ticket.state {
        State::Done => Some("merged"),
        State::Cancelled => Some("closed"),
        // The review step runs these checks itself, on the way to its push.
        State::Checking if ticket.refresh.is_due() => None,
        // New feedback, or the operator's guidance.
        State::AddressingReview | State::Checking => Some("changes"),
        _ => None,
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
    Ok(step.map(|step| (run, graph, step)))
}

/// A run waiting in a review step, with its graph and the waiting step.
type ReviewWait = (Run, Graph, StepRun);

/// The review wait Promote would end, or why the ticket's workflow cannot
/// promote it: it does not wait in a review step, or has no Promote step or
/// no branch for the `promote` review result after that step.
fn promotable_wait(svc: &Services, ticket: &Ticket) -> Result<Result<ReviewWait, String>> {
    let Some((run, graph, step)) = review_wait(svc, ticket)? else {
        let reference = ticket.reference();
        return Ok(Err(format!(
            "{reference} is not waiting in a workflow's review step"
        )));
    };
    let promote = json!("promote");
    if !graph.promotes() || !graph.branches_on(&step.node, "result", &promote) {
        return Ok(Err(format!(
            "{}'s workflow cannot promote it: it needs a Promote step and a branch for the `promote` review result after step {}",
            ticket.reference(),
            step.node
        )));
    }
    Ok(Ok((run, graph, step)))
}

/// Why the ticket's workflow cannot take Promote now, or `None` when it can
/// (`actions::promote_refusal` shows it on the page).
pub fn promotion_blocked(svc: &Services, ticket: &Ticket) -> Result<Option<String>> {
    Ok(promotable_wait(svc, ticket)?.err())
}

/// A person pressed Promote on a fork-first ticket waiting for review: the
/// review wait ends with `promote`, and the run goes on with the steps that
/// follow it. The ticket is saved first: a daemon that stops in between
/// leaves the wait as it was, and the ticket goes back to waiting for review.
pub fn request_promotion(svc: &Services, ticket: &mut Ticket, by: &str) -> Result<()> {
    let (run, graph, step) = match promotable_wait(svc, ticket)? {
        Ok(wait) => wait,
        Err(reason) => bail!("{reason}"),
    };
    ticket.state = State::Implementing;
    let payload = json!({ "by": by, "from": State::AwaitingReview, "to": ticket.state });
    svc.store
        .save_with_event(ticket, None, "PROMOTE_REQUESTED", &payload)?;
    let mut outcome = Outcome::of(OutcomeKind::Completed);
    outcome.outputs.insert("result".into(), json!("promote"));
    settle_waiting(svc, &run, &graph, &step, &outcome)
}

/// Keep a ticket's run in step with what happened outside it: a review
/// wait ends when the ticket left `AWAITING_REVIEW`, and a ticket that
/// ended ends its run.
pub fn sync_run(svc: &Services, ticket: &Ticket) -> Result<()> {
    let Some(run) = svc.store.active_run(ticket.id)? else {
        return Ok(());
    };
    let graph = run_graph(svc, &run)?;
    if let Some(result) = review_result(ticket) {
        for step in waiting_reviews(&graph, &svc.store.steps(run.id)?) {
            let mut outcome = Outcome::of(OutcomeKind::Completed);
            outcome.outputs.insert("result".into(), json!(result));
            settle_waiting(svc, &run, &graph, step, &outcome)?;
        }
    }
    end_with_ticket(svc, ticket, &run)
}

/// A ticket that is done or cancelled ends its run the same way.
fn end_with_ticket(svc: &Services, ticket: &Ticket, run: &Run) -> Result<()> {
    let status = match ticket.state {
        State::Done => RunStatus::Succeeded,
        State::Cancelled => RunStatus::Cancelled,
        _ => return Ok(()),
    };
    let still = svc.store.run(run.id)?.is_some_and(|r| r.status.is_active());
    if still {
        let why = format!("the ticket is {}", ticket.state);
        svc.store.end_run(run.id, status, Some(&why))?;
        svc.store.run_event(
            ticket.id,
            (run.id, None),
            "RUN_FINISHED",
            // The ticket ended already: nothing waits to be stopped.
            &json!({ "status": status, "why": why, "settled": true }),
        )?;
    }
    Ok(())
}
