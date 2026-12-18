//! Claiming new issues from the configured intake.

use super::{Intake, Scheduler, has_label, log, rank};
use crate::ticket::KindIn;
use crate::{
    forge::{Issue, Selector, is_not_found},
    lifecycle::{BLOCKED_LABEL, Services, WORKING_LABEL, try_unlabel},
    settings::ProjectSettings,
    ticket::{Kind, Origin, Ticket},
};
use anyhow::Result;

/// Whether `dependency`, an issue of `kind`, has an open pull request:
/// either through a ticket in the store, or through an external PR on the
/// forge, inside the fork for a fork issue.
async fn dependency_has_pr(
    svc: &Services,
    project: &ProjectSettings,
    kind: &Kind,
    dependency: u64,
) -> Result<bool> {
    let repo = &project.repo;
    let parent = svc.store.open_ticket(repo, kind, dependency)?;
    if parent.is_some_and(|p| p.has_pr()) {
        return Ok(true);
    }
    let issue = kind.issue_ref(project, dependency);
    let external = svc.forge.prs_for_issue(issue.pr_repo(repo), &issue).await?;
    Ok(external.iter().any(|pr| pr.open))
}

/// Whether `issue` should be skipped because of its labels, prior work, or
/// because someone else already opened a PR for it.
fn skip_by_label_or_history(
    project: &ProjectSettings,
    kind: &Kind,
    issue: &Issue,
    store: &crate::db::Store,
) -> Result<bool> {
    let analyzed = project
        .intake
        .analyze_label
        .as_deref()
        .is_some_and(|l| has_label(issue, l));
    // The operator cancelled its last ticket, which leaves the label on: only a
    // person starts it again.
    if store.is_held(&project.repo, kind, issue.number)? {
        return Ok(true);
    }
    let stays_open = kind.stays_open() || analyzed;
    if stays_open && store.was_done(&project.repo, kind, issue.number)? {
        return Ok(true);
    }
    // Nor does anything close an issue whose workflow, such as Analysis, ended
    // without a pull request: claiming it again would repeat the work.
    if let Some(workflow) = store.workflow_for(&project.repo, &issue.labels)?
        && store.ended_without_pr(&project.repo, kind, issue.number, &workflow)?
    {
        return Ok(true);
    }
    let skipped = project
        .intake
        .skip_labels
        .iter()
        .any(|l| has_label(issue, l));
    Ok(skipped || has_label(issue, WORKING_LABEL) || has_label(issue, BLOCKED_LABEL))
}

/// Whether an issue missing from the intake's list left the intake: it closed,
/// or lost the labels and the assignee that select it. The list alone does not
/// tell, as it holds only so many issues.
fn left_intake(project: &ProjectSettings, issue: &Issue) -> bool {
    let intake = &project.intake;
    let mut labels = intake.labels.iter().chain(&intake.analyze_label);
    let assigned = intake.assignee.as_ref().is_some_and(|login| {
        issue
            .assignees
            .iter()
            .any(|a| a.eq_ignore_ascii_case(login))
    });
    !issue.open || !(assigned || labels.any(|l| has_label(issue, l)))
}

/// Let go of the issue of the cancelled `ticket` if it left the intake.
async fn release_if_left(svc: &Services, project: &ProjectSettings, ticket: &Ticket) -> Result<()> {
    // A ticket without an item has no issue to keep out of the intake.
    let Some(item) = ticket.forge_item() else {
        return svc.store.release_held(ticket.id);
    };
    let issue = match svc.source.issue(&item.repo, item.number).await {
        Ok(issue) if left_intake(project, &issue) => Some(issue),
        Ok(_) => return Ok(()),
        // Deleted, or moved to another repository.
        Err(e) if is_not_found(&e) => None,
        Err(e) => return Err(e),
    };
    // Cancelling an idle ticket leaves these on, and each would keep the issue
    // out of the intake.
    for label in [WORKING_LABEL, BLOCKED_LABEL] {
        let on = issue.as_ref().is_some_and(|i| has_label(i, label));
        if on && ticket.labels.iter().any(|l| l == label) {
            try_unlabel(svc, ticket, label).await;
        }
    }
    svc.store.release_held(ticket.id)
}

impl Scheduler {
    pub(super) async fn claim_new(&self) -> Result<()> {
        let svc = self.svc();
        let projects = svc.settings.projects.clone();
        for project in &projects {
            if !self.can_work(project) {
                continue;
            }
            let found = match &self.intake {
                Intake::Autonomous => self.autonomous(project, &project.repo).await,
                Intake::Milestone { repo, milestone }
                    if repo.eq_ignore_ascii_case(&project.repo) =>
                {
                    self.svc().source.milestone(repo, milestone).await
                }
                Intake::Milestone { .. } | Intake::Manual => continue,
            };
            let kind = project.provider().kind();
            self.claim_found(project, &kind, found).await?;
            self.claim_from_fork(project).await?;
        }
        Ok(())
    }

    /// Let go of the issues of cancelled tickets of `kind` that left the
    /// intake: when one comes back, as when a person puts its label on again,
    /// it is claimed. Reads only a held issue that is not in `listed`, and as a
    /// rule once.
    async fn release_held(
        &self,
        project: &ProjectSettings,
        kind: &Kind,
        listed: &[Issue],
    ) -> Result<()> {
        let svc = self.svc();
        for ticket in svc.store.held(&project.repo, kind)? {
            if listed.iter().any(|i| i.number == ticket.number) {
                continue;
            }
            if let Err(e) = release_if_left(&svc, project, &ticket).await {
                // It stays held, and the next poll asks again.
                log(&format!(
                    "{}: cannot tell whether it left the intake: {e:#}",
                    ticket.reference()
                ));
            }
        }
        Ok(())
    }

    /// Claim the issues of the project's fork too, when it takes them
    /// (`intake.fork_issues`): one more `eligible` call per poll, which on
    /// GitHub lists the fork's issues once per intake label and once for the
    /// assignee, then reads the blockers of each issue found. Milestone
    /// intake stays upstream only.
    async fn claim_from_fork(&self, project: &ProjectSettings) -> Result<()> {
        let fork = project
            .fork
            .as_deref()
            .filter(|_| project.intake.fork_issues);
        let Some(fork) = fork.filter(|_| matches!(self.intake, Intake::Autonomous)) else {
            return Ok(());
        };
        let found = self.autonomous(project, fork).await;
        self.claim_found(project, &Kind::Fork(fork.to_owned()), found)
            .await
    }

    /// Claim what a listing found, or say why it found nothing.
    async fn claim_found(
        &self,
        project: &ProjectSettings,
        kind: &Kind,
        found: Result<Vec<Issue>>,
    ) -> Result<()> {
        match found {
            Ok(issues) => {
                // A milestone's list says nothing about the labels.
                if self.intake == Intake::Autonomous {
                    self.release_held(project, kind, &issues).await?;
                }
                self.claim_ready(project, kind, issues).await
            }
            Err(e) => {
                let repo = match kind {
                    Kind::Fork(fork) => fork,
                    _ => &project.repo,
                };
                log(&format!("{repo}: cannot list issues: {e:#}"));
                Ok(())
            }
        }
    }

    /// The issues of `repo`, the project's or its fork's, that its intake
    /// selects.
    async fn autonomous(&self, project: &ProjectSettings, repo: &str) -> Result<Vec<Issue>> {
        let mut labels = project.intake.labels.clone();
        labels.extend(project.intake.analyze_label.clone());
        let selector = Selector {
            labels,
            assignee: project.intake.assignee.clone(),
        };
        self.svc().source.eligible(repo, &selector).await
    }

    /// Claim issues of `kind` that can start now, best ranked first.
    async fn claim_ready(
        &self,
        project: &ProjectSettings,
        kind: &Kind,
        mut issues: Vec<Issue>,
    ) -> Result<()> {
        issues.sort_by_key(|i| rank(i, &project.intake.priority_labels));
        let origin = match self.intake {
            Intake::Milestone { .. } => Origin::Milestone,
            _ => Origin::Autonomous,
        };
        for issue in issues {
            self.claim_if_ready(project, kind, origin, &issue).await?;
        }
        Ok(())
    }

    /// Claim one issue if it can start. Skipping an issue that cannot be
    /// checked is safer than starting it (it may have a pull request already),
    /// and must not stop the other issues and projects of this poll.
    async fn claim_if_ready(
        &self,
        project: &ProjectSettings,
        kind: &Kind,
        origin: Origin,
        issue: &Issue,
    ) -> Result<()> {
        let start = match self.can_start(project, kind, issue).await {
            Ok(start) => start,
            Err(e) => {
                let name = kind.issue_name(project, issue.number);
                log(&format!("{name}: skipped this poll: {e:#}"));
                false
            }
        };
        if !start {
            return Ok(());
        }
        let new = crate::db::NewIssue {
            kind,
            issue,
            goal: crate::ticket::Goal::Implement,
            origin,
            fork_first: project.fork.clone().filter(|_| project.promote.is_some()),
        };
        if let Some(ticket) = self.svc().store.claim_issue(&project.repo, &new)? {
            log(&format!("claimed {}", ticket.reference()));
        }
        Ok(())
    }

    /// Not skipped, not taken, and every dependency already has a pull
    /// request this issue can stack on. An issue that has a pull request of
    /// its own is claimed too: its ticket asks a person whether to babysit or
    /// take over that pull request (`Job::try_adopt_existing`; a fork issue's
    /// ticket blocks instead), rather than the issue being passed over
    /// without a word.
    async fn can_start(
        &self,
        project: &ProjectSettings,
        kind: &Kind,
        issue: &Issue,
    ) -> Result<bool> {
        let svc = self.svc();
        if !issue.open
            || svc
                .store
                .open_ticket(&project.repo, kind, issue.number)?
                .is_some()
        {
            return Ok(false);
        }
        if skip_by_label_or_history(project, kind, issue, &svc.store)? {
            return Ok(false);
        }
        for dependency in &issue.blocked_by {
            if !dependency_has_pr(&svc, project, kind, *dependency).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
