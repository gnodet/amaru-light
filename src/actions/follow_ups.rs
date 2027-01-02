//! What a person does with a note in an approval or a dismissed review: open an
//! issue for it, have it fixed in the pull request, or dismiss it.

use crate::{
    db::{FollowUp, FollowUpStatus},
    forge::{Feedback, MAX_ISSUE_TITLE, OpenedIssue},
    lifecycle::Services,
    settings::ProjectSettings,
    ticket::{PrRef, Ticket},
};
use anyhow::{Context, Result, bail};
use serde_json::json;

/// What became of a follow-up of `ticket`. A fix that was asked for comes no more
/// once the pull request is not open: a person decides about the note again.
pub fn follow_up_status(ticket: &Ticket, follow_up: &FollowUp) -> FollowUpStatus {
    let over = ticket.review_decision().is_none();
    let handled = ticket.handled_feedback.contains(&follow_up.feedback.id);
    match follow_up.status {
        FollowUpStatus::Fix if over && !handled => FollowUpStatus::Open,
        status => status,
    }
}

/// The ticket and its follow-up `id`, while a person can decide about it.
fn undecided(svc: &Services, ticket: i64, id: i64) -> Result<(Ticket, FollowUp)> {
    let ticket = svc.store.get(ticket)?.context("no such ticket")?;
    let all = svc.store.follow_ups(ticket.id)?;
    let found = all.into_iter().find(|f| f.id == id);
    let follow_up = found.with_context(|| format!("no follow-up {id}"))?;
    if follow_up_status(&ticket, &follow_up) != FollowUpStatus::Open {
        return Err(decided());
    }
    Ok((ticket, follow_up))
}

fn decided() -> anyhow::Error {
    anyhow::anyhow!("someone decided about this note already")
}

/// Record that the undecided `follow_up` becomes `to`, with an event about it.
fn decide(
    svc: &Services,
    ticket: i64,
    follow_up: &FollowUp,
    (to, by): (FollowUpStatus, &str),
) -> Result<()> {
    svc.store.together(|| {
        if !(svc.store).move_follow_up(follow_up.id, follow_up.status, to)? {
            return Err(decided());
        }
        let payload = json!({ "to": to, "feedback": follow_up.feedback.id, "by": by });
        svc.store.event(ticket, "FOLLOW_UP", &payload)
    })
}

/// Have the agent address a note in the ticket's pull request, like feedback that
/// asks for a change: at once when the ticket waits for review, and else with
/// its next review round.
pub fn fix_follow_up(svc: &Services, ticket: i64, id: i64, by: &str) -> Result<()> {
    let (ticket, follow_up) = undecided(svc, ticket, id)?;
    if ticket.review_decision().is_none() {
        bail!("the pull request is not open any more: open an issue instead");
    }
    decide(svc, ticket.id, &follow_up, (FollowUpStatus::Fix, by))?;
    svc.queue_wake(ticket.id);
    Ok(())
}

/// Do nothing about a note.
pub fn dismiss_follow_up(svc: &Services, ticket: i64, id: i64, by: &str) -> Result<()> {
    let (ticket, follow_up) = undecided(svc, ticket, id)?;
    decide(svc, ticket.id, &follow_up, (FollowUpStatus::Dismissed, by))
}

/// `title` on one line, when a tracker takes it.
fn clean_title(title: &str) -> Result<String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        bail!("give the issue a title");
    }
    if title.chars().count() > MAX_ISSUE_TITLE {
        bail!("the title is limited to {MAX_ISSUE_TITLE} characters");
    }
    Ok(title)
}

/// Open an issue with this `title` for a note, in the project's tracker. The note
/// is taken before the call, so that asking twice opens one issue, and given
/// back when the tracker refuses.
pub async fn open_follow_up_issue(
    svc: &Services,
    ticket: i64,
    id: i64,
    (title, by): (&str, &str),
) -> Result<OpenedIssue> {
    let title = clean_title(title)?;
    let (ticket, follow_up) = undecided(svc, ticket, id)?;
    let (before, opening) = (follow_up.status, FollowUpStatus::Opening);
    if !svc.store.move_follow_up(id, before, opening)? {
        return Err(decided());
    }
    let body = issue_body(svc, &ticket, &follow_up);
    let opened = svc.source.create_issue(&ticket.repo, &title, &body).await;
    let issue = match opened {
        Ok(issue) => issue,
        Err(e) => {
            svc.store.move_follow_up(id, opening, before)?;
            return Err(e.context("cannot open the issue"));
        }
    };
    crate::scheduler::log(&format!(
        "{}: opened {} for a review note",
        ticket.reference(),
        issue.url
    ));
    svc.store.together(|| {
        svc.store.link_follow_up(id, &issue)?;
        let payload = json!({ "to": FollowUpStatus::Issue, "feedback": follow_up.feedback.id,
            "by": by, "issue": issue.name, "url": issue.url });
        svc.store.event(ticket.id, "FOLLOW_UP", &payload)
    })?;
    Ok(issue)
}

/// The note, and where it comes from. The addresses are bare: a Jira issue is not
/// written in Markdown. The ticket may work on another pull request since: only a
/// note that an older build kept does not say which one it was.
fn issue_body(svc: &Services, ticket: &Ticket, follow_up: &FollowUp) -> String {
    let note = &follow_up.feedback;
    let quoted: Vec<String> = (note.body.trim().lines())
        .map(|line| format!("> {line}").trim_end().to_owned())
        .collect();
    let place = (note.place()).map_or_else(String::new, |p| format!(" on {p}"));
    let when = if note.in_approval() {
        "while approving a pull request"
    } else {
        "in a review of a pull request that was dismissed since"
    };
    let web = svc.settings.daemon.github_url();
    let on = |number| PrRef {
        repo: pull_repo(ticket, number),
        number,
    };
    let kept_on = follow_up.pr_number.map(on).or_else(|| ticket.pr());
    let pull = note.on_pr.map(on).or(kept_on);
    let pull = pull.map_or_else(String::new, |pr| {
        format!("\nPull request: {web}/{}/pull/{}", pr.repo, pr.number)
    });
    let review = (note.url.as_ref()).map_or_else(String::new, |url| format!("\nReview: {url}"));
    format!(
        "{}\n\n{} wrote this{place} {when}.\n{pull}{review}\n",
        quoted.join("\n"),
        note.author
    )
}

/// The repository of pull request `number` of the ticket: the fork for the
/// one it had inside the fork, before or after its promotion.
fn pull_repo(ticket: &Ticket, number: u64) -> String {
    if let Some(pr) = ticket.pr().filter(|pr| pr.number == number) {
        return pr.repo;
    }
    let promoted_from = ticket.promotion().is_some_and(|p| p.fork_pr == number);
    match ticket.fork().filter(|_| promoted_from) {
        Some(fork) => fork.to_owned(),
        None => ticket.repo.clone(),
    }
}

/// A title for the issue of a note: its first line with words, without Markdown
/// marks at its start, cut to what reads as a title.
pub fn issue_title(note: &Feedback) -> String {
    const MAX: usize = 100;
    let marks = |c: char| c.is_whitespace() || "#>*-_`".contains(c);
    let lines = note.body.lines().map(|l| l.trim_matches(marks));
    let line = lines
        .filter(|l| !l.starts_with("<!--"))
        .find(|l| l.chars().any(char::is_alphanumeric))
        .unwrap_or("Follow up on a review");
    if line.chars().count() <= MAX {
        return line.to_owned();
    }
    let cut: String = line.chars().take(MAX - 1).collect();
    let at = cut.rfind(' ').unwrap_or(cut.len());
    format!("{}…", cut[..at].trim_end())
}

/// Where the issues of the project's tracker live: `owner/name`, or `Jira`.
pub fn issues_in(project: &ProjectSettings) -> String {
    let provider = project.provider();
    provider.elsewhere().unwrap_or(&project.repo).to_owned()
}

#[cfg(test)]
mod tests;
