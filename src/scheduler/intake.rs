//! Claiming new issues from the configured intake.

use super::{Intake, Scheduler, has_label, log, rank};
use crate::{
    forge::{Issue, Selector},
    lifecycle::{BLOCKED_LABEL, Services, WORKING_LABEL},
    settings::ProjectSettings,
    ticket::Origin,
};
use anyhow::Result;

/// Whether `dependency` has an open pull request: either through a ticket
/// in the store, or through an external PR on the forge.
async fn dependency_has_pr(svc: &Services, repo: &str, dependency: u64) -> Result<bool> {
    let parent = svc.store.open_ticket(repo, dependency)?;
    if parent.is_some_and(|p| p.pr_number.is_some()) {
        return Ok(true);
    }
    let external = svc.forge.prs_for_issue(repo, dependency).await?;
    Ok(external.iter().any(|pr| pr.open))
}

/// Whether `issue` should be skipped because of its labels, prior work, or
/// because someone else already opened a PR for it.
fn skip_by_label_or_history(
    project: &ProjectSettings,
    issue: &Issue,
    store: &crate::db::Store,
) -> Result<bool> {
    let analyzed = project
        .intake
        .analyze_label
        .as_deref()
        .is_some_and(|l| has_label(issue, l));
    let stays_open = project.jira.is_some() || project.tickets_from.is_some() || analyzed;
    if stays_open && store.was_done(&project.repo, issue.number)? {
        return Ok(true);
    }
    let skipped = project
        .intake
        .skip_labels
        .iter()
        .any(|l| has_label(issue, l));
    Ok(skipped || has_label(issue, WORKING_LABEL) || has_label(issue, BLOCKED_LABEL))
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
                Intake::Autonomous => self.autonomous(project).await,
                Intake::Milestone { repo, milestone }
                    if repo.eq_ignore_ascii_case(&project.repo) =>
                {
                    self.svc().source.milestone(repo, milestone).await
                }
                Intake::Milestone { .. } | Intake::Manual => continue,
            };
            match found {
                Ok(issues) => {
                    self.cache_issues(&project.repo, &issues);
                    self.claim_ready(project, issues).await?;
                }
                Err(e) => log(&format!("{}: cannot list issues: {e:#}", project.repo)),
            }
        }
        Ok(())
    }

    async fn autonomous(&self, project: &ProjectSettings) -> Result<Vec<Issue>> {
        let mut labels = project.intake.labels.clone();
        labels.extend(project.intake.analyze_label.clone());
        let selector = Selector {
            labels,
            assignee: project.intake.assignee.clone(),
        };
        self.svc().source.eligible(&project.repo, &selector).await
    }

    /// Claim issues that can start now, best ranked first.
    async fn claim_ready(&self, project: &ProjectSettings, mut issues: Vec<Issue>) -> Result<()> {
        issues.sort_by_key(|i| rank(i, &project.intake.priority_labels));
        let origin = match self.intake {
            Intake::Milestone { .. } => Origin::Milestone,
            _ => Origin::Autonomous,
        };
        for issue in issues {
            if self.can_start(project, &issue).await?
                && let Some(ticket) = self
                    .svc()
                    .store
                    .claim_issue(&project.repo, &issue, origin)?
            {
                log(&format!("claimed {}", ticket.reference()));
            }
        }
        Ok(())
    }

    /// Not skipped, not taken, every dependency already has a pull request
    /// this issue can stack on, and no existing pull request already
    /// references this issue.
    async fn can_start(&self, project: &ProjectSettings, issue: &Issue) -> Result<bool> {
        let svc = self.svc();
        if !issue.open
            || svc
                .store
                .open_ticket(&project.repo, issue.number)?
                .is_some()
        {
            return Ok(false);
        }
        if skip_by_label_or_history(project, issue, &svc.store)? {
            return Ok(false);
        }
        let existing = svc.forge.prs_for_issue(&project.repo, issue.number).await?;
        if existing.iter().any(|pr| pr.open) {
            return Ok(false);
        }
        for dependency in &issue.blocked_by {
            if !dependency_has_pr(&svc, &project.repo, *dependency).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
