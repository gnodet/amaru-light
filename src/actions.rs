//! What a person can do to tickets, from the command line or the web page.

use crate::{
    app::parse_issue,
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

/// Find the project and number of `owner/name#42`, a GitHub issue URL, or a
/// Jira key such as `CAMEL-12345` or its URL. An issue of a repository that
/// another project takes its tickets from goes to that project.
fn resolve<'a>(svc: &'a Services, reference: &str) -> Result<(&'a ProjectSettings, u64)> {
    let reference = reference.trim();
    if let Some(found) = svc.settings.jira_issue(reference) {
        return Ok(found);
    }
    let (repo, number) = parse_issue(reference)
        .context("expected an issue as owner/name#number, or a Jira key such as CAMEL-12345")?;
    // A repository that is a project of its own claims its issues there.
    let project = svc
        .settings
        .project(&repo)
        .or_else(|| svc.settings.tests_for(&repo))
        .with_context(|| format!("{repo} is not a configured project"))?;
    if let Some(from) = &project.tickets_from {
        bail!("{repo} takes its tickets from {from}: claim {from}#{number} instead");
    }
    if let Some(jira) = &project.jira {
        bail!(
            "{repo} takes its tickets from Jira: claim {} instead",
            jira.key(number)
        );
    }
    Ok((project, number))
}

/// Queue an issue as a manual ticket: `owner/name#42`, its URL, or a Jira
/// key such as `CAMEL-12345`. With `analyze`, the ticket analyzes the issue
/// and comments on it instead of implementing it.
pub async fn claim(
    svc: &Services,
    reference: &str,
    analyze: bool,
    agent: Option<&str>,
) -> Result<Claimed> {
    let (project, number) = resolve(svc, reference)?;
    let agent = agent.map(|a| known_agent(svc, a)).transpose()?;
    let repo = project.repo.clone();
    let name = project.issue_name(number);
    if let Some(existing) = svc.store.open_ticket(&repo, number)? {
        return Ok(Claimed::Exists(existing));
    }
    let issue = svc.source.issue(&repo, number).await?;
    if !issue.open {
        bail!("{name} is closed");
    }
    enqueue(svc, &repo, &issue, analyze, agent)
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
    let ticket = svc.store.get(id)?.context("no such ticket")?;
    if ticket.state.is_terminal() {
        bail!("ticket {id} is already {}", ticket.state);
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
}
