//! What a person can do to tickets, from the command line or the web page.

use crate::{
    app::{RefHint, parse_reference},
    db::AgentScope,
    forge::Issue,
    lifecycle::{BLOCKED_LABEL, Services, unblock},
    settings::ProjectSettings,
    ticket::{Goal, Origin, State, Ticket},
};
use anyhow::{Context, Result, bail};

/// The outcome of claiming an issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Claimed {
    /// A new ticket was queued.
    Queued(Ticket),
    /// The issue already has an unfinished ticket.
    Exists(Ticket),
}

/// Resolved reference: the project and number, with a hint about whether
/// the input was explicitly a PR URL.
struct Ref<'a> {
    project: &'a ProjectSettings,
    number: u64,
    hint: RefHint,
}

/// Find the project and number of `owner/name#42`, a GitHub issue/PR URL,
/// or a Jira key such as `CAMEL-12345`.
fn resolve_ref<'a>(svc: &'a Services, reference: &str) -> Result<Ref<'a>> {
    let reference = reference.trim();
    if let Some((project, number)) = svc.settings.jira_issue(reference) {
        return Ok(Ref {
            project,
            number,
            hint: RefHint::Issue,
        });
    }
    let parsed = parse_reference(reference)
        .context("expected owner/name#number, a GitHub URL, or a Jira key")?;
    let project = svc
        .settings
        .project(&parsed.repo)
        .or_else(|| svc.settings.tests_for(&parsed.repo))
        .with_context(|| format!("{} is not a configured project", parsed.repo))?;
    if parsed.hint != RefHint::PullRequest {
        check_tickets_from(project, &parsed.repo, parsed.number)?;
    }
    Ok(Ref {
        project,
        number: parsed.number,
        hint: parsed.hint,
    })
}

fn check_tickets_from(project: &ProjectSettings, repo: &str, number: u64) -> Result<()> {
    if let Some(from) = &project.tickets_from {
        bail!("{repo} takes its tickets from {from}: claim {from}#{number} instead");
    }
    if let Some(jira) = &project.jira {
        bail!(
            "{repo} takes its tickets from Jira: claim {} instead",
            jira.key(number)
        );
    }
    Ok(())
}

/// Queue an issue or adopt a PR. Accepts `owner/name#42`, a GitHub issue
/// or PR URL, or a Jira key. When the reference is a pull request, the
/// ticket adopts it; when it is an issue, the full workflow runs.
pub async fn claim(
    svc: &Services,
    reference: &str,
    analyze: bool,
    agent: Option<&str>,
) -> Result<Claimed> {
    let r = resolve_ref(svc, reference)?;
    let agent = agent.map(|a| known_agent(svc, a)).transpose()?;
    let repo = r.project.repo.clone();
    if let Some(existing) = svc.store.open_ticket(&repo, r.number)? {
        return Ok(Claimed::Exists(existing));
    }
    if r.hint == RefHint::PullRequest {
        let pr_result = claim_pr(svc, r.project, r.number, agent).await;
        if !is_not_found(&pr_result) {
            return wake_on_queued(svc, pr_result);
        }
    }
    let result = match try_issue(svc, r.project, r.number, analyze, agent).await {
        IssueResult::Claimed(c) => Ok(*c),
        IssueResult::Closed => bail!("{} is closed", r.project.issue_name(r.number)),
        IssueResult::NotFound(_) if r.hint != RefHint::PullRequest => {
            claim_pr(svc, r.project, r.number, agent).await
        }
        IssueResult::NotFound(e) => Err(e),
    };
    wake_on_queued(svc, result)
}

fn wake_on_queued(svc: &Services, result: Result<Claimed>) -> Result<Claimed> {
    if let Ok(Claimed::Queued(_)) = &result {
        svc.wake.notify_one();
    }
    result
}

enum IssueResult {
    Claimed(Box<Claimed>),
    Closed,
    NotFound(anyhow::Error),
}

async fn try_issue(
    svc: &Services,
    project: &ProjectSettings,
    number: u64,
    analyze: bool,
    agent: Option<&str>,
) -> IssueResult {
    let repo = &project.repo;
    match svc.source.issue(repo, number).await {
        Ok(issue) if !issue.open => IssueResult::Closed,
        Ok(issue) => match enqueue(svc, repo, &issue, analyze, agent) {
            Ok(c) => IssueResult::Claimed(Box::new(c)),
            Err(e) => IssueResult::NotFound(e),
        },
        Err(e) => IssueResult::NotFound(e),
    }
}

fn is_not_found(result: &Result<Claimed>) -> bool {
    match result {
        Err(e) => {
            let msg = format!("{e:#}");
            msg.contains("HTTP 404") || msg.contains("Not Found (HTTP")
        }
        Ok(_) => false,
    }
}

#[allow(clippy::too_many_lines)]
async fn claim_pr(
    svc: &Services,
    project: &ProjectSettings,
    pr_number: u64,
    agent: Option<&str>,
) -> Result<Claimed> {
    let repo = &project.repo;
    if project.tickets_from.is_some() || project.jira.is_some() {
        bail!(
            "{repo} uses an external issue tracker; \
             adopt is not yet supported (see #163)"
        );
    }
    if let Some(existing) = svc.store.open_ticket(repo, pr_number)? {
        return Ok(Claimed::Exists(existing));
    }
    let pr = svc.forge.pr(repo, pr_number).await?;
    if !pr.open {
        bail!("{repo}#{pr_number} is not an open pull request");
    }
    if pr.merged {
        bail!("{repo}#{pr_number} is already merged");
    }
    let Some(push_to) = push_target(svc, project, &pr).await else {
        bail!(
            "{repo}#{pr_number} comes from {} and the daemon cannot push there",
            pr.head_repo
        );
    };
    let title = svc
        .source
        .resolve(repo, pr_number)
        .await
        .ok()
        .map(|r| r.title)
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| format!("PR #{pr_number}"));
    let branch = format!("{}adopt-{pr_number}", project.branch_prefix);
    enqueue_adopted(svc, project, pr_number, title, branch, push_to, agent)
}

async fn push_target(
    svc: &Services,
    project: &ProjectSettings,
    pr: &crate::forge::PullRequest,
) -> Option<Option<String>> {
    let push_repo = project.fork.as_deref().unwrap_or(&project.repo);
    if pr.head_repo.is_empty() || pr.head_repo.eq_ignore_ascii_case(push_repo) {
        return Some(None);
    }
    if svc.forge.can_push(&pr.head_repo).await {
        return Some(Some(pr.head_repo.clone()));
    }
    if pr.maintainer_can_modify && svc.forge.can_push(&project.repo).await {
        return Some(Some(pr.head_repo.clone()));
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn enqueue_adopted(
    svc: &Services,
    project: &ProjectSettings,
    pr_number: u64,
    title: String,
    branch: String,
    push_to: Option<String>,
    agent: Option<&str>,
) -> Result<Claimed> {
    let adopt = crate::db::AdoptPr {
        repo: project.repo.clone(),
        number: pr_number,
        title,
        branch,
        base: project.base_branch.clone(),
        origin: Origin::Adopted,
    };
    match svc.store.claim_pr(&adopt)? {
        Some(mut t) => {
            t.push_to = push_to;
            if t.push_to.is_some() {
                svc.store.save(&t)?;
            }
            Ok(Claimed::Queued(setup(svc, t, false, agent)?))
        }
        None => Ok(Claimed::Exists(
            svc.store
                .open_ticket(&project.repo, pr_number)?
                .context("ticket vanished")?,
        )),
    }
}

/// Queue the fetched issue, unless a ticket for it appeared meanwhile.
fn enqueue(
    svc: &Services,
    repo: &str,
    issue: &Issue,
    analyze: bool,
    agent: Option<&str>,
) -> Result<Claimed> {
    match svc.store.claim_issue(repo, issue, Origin::Manual)? {
        Some(ticket) => Ok(Claimed::Queued(setup(svc, ticket, analyze, agent)?)),
        None => {
            let existing = svc.store.open_ticket(repo, issue.number)?;
            Ok(Claimed::Exists(existing.context("ticket vanished")?))
        }
    }
}

/// Give a newly claimed ticket its goal and the agent chosen for it.
fn setup(svc: &Services, mut ticket: Ticket, analyze: bool, agent: Option<&str>) -> Result<Ticket> {
    if analyze {
        ticket.goal = Goal::Analyze;
        svc.store.save(&ticket)?;
    }
    if let Some(agent) = agent {
        svc.store
            .choose_agent(&AgentScope::Ticket(ticket.id), Some(agent))?;
        let details = serde_json::json!({ "agent": agent });
        svc.store.event(ticket.id, "AGENT_CHOSEN", &details)?;
    }
    Ok(ticket)
}

/// Let a blocked ticket continue from the step where it stopped.
pub async fn resume(svc: &Services, id: i64) -> Result<Ticket> {
    let ticket = svc.store.get(id)?.context("no such ticket")?;
    if ticket.state != State::Blocked {
        bail!("ticket {id} is {}, not blocked", ticket.state);
    }
    reopen(svc, ticket).await
}

async fn reopen(svc: &Services, mut ticket: Ticket) -> Result<Ticket> {
    svc.source
        .remove_label(&ticket.repo, ticket.number, BLOCKED_LABEL)
        .await?;
    unblock(&mut ticket);
    svc.store.save(&ticket)?;
    svc.store.event(
        ticket.id,
        "UNBLOCKED",
        &serde_json::json!({ "to": ticket.state }),
    )?;
    Ok(ticket)
}

/// Longest guidance the daemon accepts, in bytes.
pub const MAX_GUIDANCE: usize = 20_000;

/// Reopen a terminal ticket so the agent can act on new guidance.
fn reopen_terminal(svc: &Services, ticket: &mut Ticket, by: &str) -> Result<()> {
    if ticket.state == State::Done && ticket.pr_number.is_some() {
        bail!("the pull request has merged; open a new issue for follow-up work");
    }
    if svc
        .store
        .open_ticket(&ticket.repo, ticket.number)?
        .is_some()
    {
        bail!("another ticket is already open for this issue");
    }
    let next = if ticket.pr_number.is_some() {
        State::AddressingReview
    } else if ticket.worktree.is_some() {
        State::Implementing
    } else {
        State::Queued
    };
    ticket.reason = None;
    ticket.state = next;
    ticket.fix_rounds = 0;
    svc.store.save(ticket)?;
    svc.store.event(
        ticket.id,
        "REOPENED",
        &serde_json::json!({ "to": next, "by": by }),
    )?;
    Ok(())
}

/// Give the ticket's agent directions in its own session. A blocked ticket
/// continues at once; a running agent is stopped and resumed with the
/// guidance; a ticket waiting for review runs a turn for it and pushes.
/// The daemon acts on it at its next poll.
pub async fn guide(svc: &Services, id: i64, text: &str, by: &str) -> Result<Ticket> {
    let text = text.trim();
    if text.is_empty() {
        bail!("write what the agent should do");
    }
    if text.len() > MAX_GUIDANCE {
        bail!("guidance is limited to {MAX_GUIDANCE} bytes");
    }
    let mut ticket = svc.store.get(id)?.context("no such ticket")?;
    if ticket.state.is_terminal() {
        reopen_terminal(svc, &mut ticket, by)?;
    }
    let stopped = (ticket.state == State::Blocked)
        .then(|| ticket.reason.clone())
        .flatten();
    svc.store.add_guidance(id, by, text, stopped.as_deref())?;
    svc.store.event(
        id,
        "GUIDANCE",
        &serde_json::json!({ "by": by, "text": text, "state": ticket.state }),
    )?;
    if ticket.state == State::Blocked {
        return reopen(svc, ticket).await;
    }
    Ok(ticket)
}

/// Skip the ticket's checks once: the next time they would run, the ticket
/// goes on as if they passed. Checks that are running stop at the daemon's
/// next poll, and a ticket blocked on failing checks continues. The pull
/// request says the checks were skipped.
pub async fn skip_checks(svc: &Services, id: i64, by: &str) -> Result<Ticket> {
    let ticket = svc.store.get(id)?.context("no such ticket")?;
    let blocked_on_checks =
        ticket.state == State::Blocked && ticket.blocked_from == Some(State::Checking);
    let ahead = matches!(
        ticket.state,
        State::Implementing | State::Checking | State::SelfReview | State::AddressingReview
    );
    if !(ahead || blocked_on_checks) {
        bail!("ticket {id} is {}: it has no checks to skip", ticket.state);
    }
    svc.store.add_check_skip(id, by)?;
    svc.store.event(
        id,
        "SKIP_CHECKS",
        &serde_json::json!({ "by": by, "state": ticket.state }),
    )?;
    if blocked_on_checks {
        return reopen(svc, ticket).await;
    }
    Ok(ticket)
}

/// Publish the work of a ticket that stopped before its pull request: the
/// agent committed its work but reported that it could not go on, or a
/// later step stopped. The ticket runs the checks (unless the operator skips
/// them), then pushes the branch and opens or updates the pull request,
/// without another agent turn or a self-review.
pub async fn publish(svc: &Services, id: i64, by: &str) -> Result<Ticket> {
    let mut ticket = svc.store.get(id)?.context("no such ticket")?;
    if ticket.state != State::Blocked {
        bail!("ticket {id} is {}, not blocked", ticket.state);
    }
    if ticket.goal != Goal::Implement {
        bail!("ticket {id} analyzes its issue: it has no branch to publish");
    }
    let from = ticket.blocked_from;
    let publishable = matches!(
        from,
        Some(State::Implementing | State::Checking | State::SelfReview | State::Publishing)
    );
    if !publishable || ticket.branch.is_none() {
        bail!("ticket {id} stopped before its work was committed: it has nothing to publish");
    }
    svc.source
        .remove_label(&ticket.repo, ticket.number, BLOCKED_LABEL)
        .await?;
    unblock(&mut ticket);
    ticket.state = State::Checking;
    ticket.self_reviewed = true;
    svc.store.save(&ticket)?;
    svc.store.event(
        id,
        "PUBLISH",
        &serde_json::json!({ "by": by, "from": from }),
    )?;
    Ok(ticket)
}

/// `name` when the daemon file defines a runtime by that name, or it names
/// an agent profile whose runtime it defines.
fn known_agent<'a>(svc: &Services, name: &'a str) -> Result<&'a str> {
    let name = name.trim();
    if svc.knows_agent(name) {
        return Ok(name);
    }
    let known: Vec<&str> = svc
        .settings
        .daemon
        .agents
        .keys()
        .map(String::as_str)
        .collect();
    bail!(
        "no agent {name}: the daemon file defines {}, and agent profiles are named profile:<id>",
        known.join(", ")
    )
}

/// Trigger a one-shot review of a pull request. Creates a ticket for the
/// PR's issue and starts the review workflow on it, unless one is already
/// running or the same commit was reviewed recently.
pub async fn trigger_review(svc: &Services, repo: &str, number: u64) -> Result<Claimed> {
    let project = svc
        .settings
        .project(repo)
        .with_context(|| format!("{repo} is not a configured project"))?;
    if let Some(existing) = svc.store.open_ticket(&project.repo, number)? {
        return Ok(Claimed::Exists(existing));
    }
    let title = format!("Review PR #{number}");
    let ticket = svc
        .store
        .claim(&project.repo, number, &title, Origin::Signal)?
        .context("ticket vanished before it could be created")?;
    let mut t = ticket.clone();
    t.reason = Some("dispatch:review".into());
    svc.store.save(&t)?;
    svc.store.event(
        t.id,
        "DISPATCHED",
        &serde_json::json!({ "signal": "MANUAL_REVIEW", "workflow": "review" }),
    )?;
    Ok(Claimed::Queued(t))
}

/// Switch a ticket to another agent. The new agent takes over at the
/// ticket's next agent turn: it cannot resume the old agent's session, so it
/// starts a new one with the issue and the commits made so far. A turn that
/// is running finishes with the agent that started it.
pub fn choose_agent(svc: &Services, id: i64, agent: &str, by: &str) -> Result<Ticket> {
    let agent = known_agent(svc, agent)?;
    let ticket = svc.store.get(id)?.context("no such ticket")?;
    if ticket.state.is_terminal() {
        bail!("ticket {id} is already {}", ticket.state);
    }
    let project = svc
        .settings
        .project(&ticket.repo)
        .with_context(|| format!("{} is not a configured project", ticket.repo))?;
    let from = svc.ticket_agent(project, &ticket)?;
    svc.store
        .choose_agent(&AgentScope::Ticket(id), Some(agent))?;
    if from != agent {
        let details = serde_json::json!({ "agent": agent, "from": from, "by": by });
        svc.store.event(id, "AGENT_CHOSEN", &details)?;
    }
    Ok(ticket)
}

/// Choose the agent that new tickets of a project get; `None` goes back to
/// the one in the project file. Tickets that started keep their agent.
pub fn choose_default_agent(svc: &Services, repo: &str, agent: Option<&str>) -> Result<String> {
    let agent = agent.map(|a| known_agent(svc, a)).transpose()?;
    let project = svc
        .settings
        .project(repo.trim())
        .with_context(|| format!("{repo} is not a configured project"))?;
    let scope = AgentScope::Project(project.repo.clone());
    svc.store
        .choose_agent(&scope, agent.filter(|a| *a != project.agent))?;
    svc.default_agent(project)
}

/// Clear error backoff on an active ticket, or revive a cancelled one so
/// the scheduler picks it up again.
pub fn retry(svc: &Services, id: i64) -> Result<Ticket> {
    let mut ticket = svc.store.get(id)?.context("no such ticket")?;
    match ticket.state {
        State::Cancelled => {
            ticket.state = ticket.blocked_from.unwrap_or(State::Queued);
            ticket.blocked_from = None;
            ticket.reason = None;
            svc.store.save(&ticket)?;
            svc.store.event(
                id,
                "RETRIED",
                &serde_json::json!({ "from": "CANCELLED", "to": ticket.state }),
            )?;
            Ok(ticket)
        }
        s if s.needs_slot() => {
            if let Ok(mut retries) = svc.retries.lock() {
                retries.insert(id);
            }
            svc.store
                .event(id, "RETRIED", &serde_json::json!({ "state": s }))?;
            Ok(ticket)
        }
        _ => bail!("ticket {id} is {}, cannot retry", ticket.state),
    }
}

/// Stop babysitting a pull request: cancel the ticket that adopted it.
pub async fn drop_pr(svc: &Services, repo: &str, pr_number: u64) -> Result<Ticket> {
    let ticket = svc
        .store
        .open_ticket(repo, pr_number)?
        .with_context(|| format!("no active ticket for {repo}#{pr_number}"))?;
    if ticket.origin != Origin::Adopted {
        bail!("{repo}#{pr_number} was not adopted");
    }
    cancel(svc, ticket.id)
}

/// Stop working on a ticket; a running daemon stops its agent at once.
pub fn cancel(svc: &Services, id: i64) -> Result<Ticket> {
    let mut ticket = svc.store.get(id)?.context("no such ticket")?;
    if ticket.state.is_terminal() {
        bail!("ticket {id} is already {}", ticket.state);
    }
    ticket.state = State::Cancelled;
    svc.store.save(&ticket)?;
    svc.store
        .event(id, "CANCELLED", &serde_json::json!({ "by": "operator" }))?;
    crate::lifecycle::sync_run(svc, &ticket)?;
    Ok(ticket)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Fake;

    #[tokio::test]
    async fn claims_an_issue_for_another_agent() {
        let fake = Fake::new("").await;
        assert!(
            claim(&fake.svc, "me/app#7", false, Some("nope"))
                .await
                .is_err()
        );
        let Claimed::Queued(ticket) = claim(&fake.svc, "me/app#7", false, Some("other"))
            .await
            .unwrap()
        else {
            unreachable!("a new issue is queued")
        };
        let project = fake.svc.settings.project("me/app").unwrap();
        assert_eq!(fake.svc.ticket_agent(project, &ticket).unwrap(), "other");
        let unpinned = fake.claim(8).await;
        assert_eq!(fake.svc.ticket_agent(project, &unpinned).unwrap(), "claude");
    }

    #[tokio::test]
    async fn claims_an_issue_for_analysis() {
        let fake = Fake::new("").await;
        let Claimed::Queued(ticket) = claim(&fake.svc, "me/app#6", true, None).await.unwrap()
        else {
            unreachable!("a new issue is queued")
        };
        assert_eq!(ticket.goal, Goal::Analyze);
        let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
        assert_eq!(stored.goal, Goal::Analyze);
    }

    #[tokio::test]
    async fn claims_resumes_and_cancels() {
        let fake = Fake::new("").await;
        let Claimed::Queued(ticket) = claim(&fake.svc, " me/app#5 ", false, None).await.unwrap()
        else {
            unreachable!("a new issue is queued")
        };
        assert_eq!(ticket.number, 5);
        assert!(matches!(
            claim(&fake.svc, "me/app#5", false, None).await.unwrap(),
            Claimed::Exists(_)
        ));
        assert!(claim(&fake.svc, "other/app#5", false, None).await.is_err());
        assert!(claim(&fake.svc, "me/app", false, None).await.is_err());
        assert!(resume(&fake.svc, ticket.id).await.is_err());
        let mut blocked = ticket.clone();
        blocked.state = State::Blocked;
        blocked.blocked_from = Some(State::Implementing);
        fake.svc.store.save(&blocked).unwrap();
        assert_eq!(
            resume(&fake.svc, ticket.id).await.unwrap().state,
            State::Implementing
        );
        assert_eq!(
            cancel(&fake.svc, ticket.id).unwrap().state,
            State::Cancelled
        );
        assert!(cancel(&fake.svc, ticket.id).is_err());
    }

    #[tokio::test]
    async fn claims_a_jira_key() {
        let fake = Fake::jira().await;
        fake.forge
            .update_issue(12, |i| i.key = Some("APP-12".into()));
        let Claimed::Queued(ticket) = claim(
            &fake.svc,
            "https://jira.example.com/browse/APP-12",
            false,
            None,
        )
        .await
        .unwrap() else {
            unreachable!("a new issue is queued")
        };
        assert_eq!((ticket.repo.as_str(), ticket.number), ("me/app", 12));
        assert_eq!(ticket.reference(), "APP-12");
        assert!(matches!(
            claim(&fake.svc, "app-12", false, None).await.unwrap(),
            Claimed::Exists(_)
        ));
        let err = claim(&fake.svc, "me/app#12", false, None)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("claim APP-12 instead"));
    }

    #[tokio::test]
    async fn refuses_a_closed_issue() {
        let fake = Fake::new("").await;
        fake.forge.update_issue(9, |i| i.open = false);
        assert!(claim(&fake.svc, "me/app#9", false, None).await.is_err());
    }

    #[tokio::test]
    async fn retries_a_cancelled_ticket() {
        let fake = Fake::new("").await;
        let ticket = fake.claim(5).await;
        let mut cancelled = ticket.clone();
        cancelled.state = State::Cancelled;
        cancelled.blocked_from = Some(State::Implementing);
        fake.svc.store.save(&cancelled).unwrap();
        let retried = retry(&fake.svc, ticket.id).unwrap();
        assert_eq!(retried.state, State::Implementing);
        assert_eq!(retried.blocked_from, None);
        assert_eq!(retried.reason, None);
        let events = fake.svc.store.events(ticket.id, 0).unwrap();
        assert!(events.iter().any(|e| e.kind == "RETRIED"));
    }

    #[tokio::test]
    async fn retries_a_cancelled_ticket_without_blocked_from() {
        let fake = Fake::new("").await;
        let ticket = fake.claim(5).await;
        let mut cancelled = ticket.clone();
        cancelled.state = State::Cancelled;
        cancelled.blocked_from = None;
        fake.svc.store.save(&cancelled).unwrap();
        let retried = retry(&fake.svc, ticket.id).unwrap();
        assert_eq!(retried.state, State::Queued);
    }

    #[tokio::test]
    async fn retries_an_active_ticket_in_error_backoff() {
        let fake = Fake::new("").await;
        let ticket = fake.claim(5).await;
        let retried = retry(&fake.svc, ticket.id).unwrap();
        assert_eq!(retried.state, State::Queued);
        let pending: Vec<i64> = fake.svc.retries.lock().unwrap().iter().copied().collect();
        assert!(pending.contains(&ticket.id));
    }

    #[tokio::test]
    async fn refuses_to_retry_done_and_blocked_tickets() {
        let fake = Fake::new("").await;
        let ticket = fake.claim(5).await;
        let mut done = ticket.clone();
        done.state = State::Done;
        fake.svc.store.save(&done).unwrap();
        assert!(retry(&fake.svc, ticket.id).is_err());

        let mut blocked = ticket.clone();
        blocked.state = State::Blocked;
        fake.svc.store.save(&blocked).unwrap();
        assert!(retry(&fake.svc, ticket.id).is_err());

        let mut waiting = ticket.clone();
        waiting.state = State::AwaitingReview;
        fake.svc.store.save(&waiting).unwrap();
        assert!(retry(&fake.svc, ticket.id).is_err());
    }

    #[tokio::test]
    async fn adopts_a_pr_and_drops_it() {
        let fake = Fake::new("").await;
        fake.forge.add_pr(crate::forge::NewPullRequest {
            branch: "fix-bug".into(),
            base: "main".into(),
            title: "Fix a bug".into(),
            body: "Details".into(),
        });
        let pr_url = "https://github.com/me/app/pull/100";
        let Claimed::Queued(ticket) = claim(&fake.svc, pr_url, false, None).await.unwrap() else {
            unreachable!("a new PR is adopted")
        };
        assert_eq!(ticket.origin, Origin::Adopted);
        assert_eq!(ticket.pr_number, Some(100));
        assert_eq!(ticket.branch.as_deref(), Some("amaru/adopt-100"));
        assert!(matches!(
            claim(&fake.svc, pr_url, false, None).await.unwrap(),
            Claimed::Exists(_)
        ));
        let dropped = drop_pr(&fake.svc, "me/app", 100).await.unwrap();
        assert_eq!(dropped.state, State::Cancelled);
    }

    #[tokio::test]
    async fn adopted_branch_always_uses_bot_prefix() {
        let fake = Fake::new("").await;
        fake.forge.add_pr(crate::forge::NewPullRequest {
            branch: "main".into(),
            base: "main".into(),
            title: "Fix a bug".into(),
            body: "Details".into(),
        });
        let pr_url = "https://github.com/me/app/pull/100";
        let Claimed::Queued(ticket) = claim(&fake.svc, pr_url, false, None).await.unwrap() else {
            unreachable!("a new PR is adopted")
        };
        assert_eq!(
            ticket.branch.as_deref(),
            Some("amaru/adopt-100"),
            "must not reuse the PR's head_ref to avoid overwriting upstream branches"
        );
    }

    #[tokio::test]
    async fn refuses_to_adopt_a_closed_pr() {
        let fake = Fake::new("").await;
        fake.forge.add_pr(crate::forge::NewPullRequest {
            branch: "fix-bug".into(),
            base: "main".into(),
            title: "Fix a bug".into(),
            body: "Details".into(),
        });
        fake.forge.state().ending = crate::testing::Ending::Closed;
        let pr_url = "https://github.com/me/app/pull/100";
        assert!(claim(&fake.svc, pr_url, false, None).await.is_err());
    }

    #[tokio::test]
    async fn trigger_review_queues_a_review_ticket() {
        let fake = Fake::new("").await;
        let result = trigger_review(&fake.svc, "me/app", 42).await.unwrap();
        let Claimed::Queued(ticket) = result else {
            unreachable!("expected Queued");
        };
        assert_eq!(ticket.number, 42);
        assert_eq!(ticket.reason.as_deref(), Some("dispatch:review"));
    }

    #[tokio::test]
    async fn trigger_review_returns_exists_for_duplicate() {
        let fake = Fake::new("").await;
        let Claimed::Queued(_) = trigger_review(&fake.svc, "me/app", 42).await.unwrap() else {
            unreachable!();
        };
        let result = trigger_review(&fake.svc, "me/app", 42).await.unwrap();
        assert!(matches!(result, Claimed::Exists(_)));
    }

    #[tokio::test]
    async fn trigger_review_rejects_unknown_project() {
        let fake = Fake::new("").await;
        assert!(trigger_review(&fake.svc, "other/repo", 1).await.is_err());
    }
}
