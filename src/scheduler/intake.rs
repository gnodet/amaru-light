//! Claiming new issues from the configured intake.

use super::{Intake, Scheduler, has_label, log, rank};
use crate::{
    forge::{Issue, Selector, is_not_found},
    lifecycle::{BLOCKED_LABEL, Services, WORKING_LABEL, is_pull, parent_ticket, try_unlabel},
    settings::ProjectSettings,
    ticket::{Goal, Kind, Origin, Ticket},
    workflow::records::Item,
};
use anyhow::Result;
use std::sync::atomic::Ordering;

/// Whether `dependency` has an open pull request, through a ticket in the store
/// or an external PR on the forge, or is one, or its ticket is done with one:
/// the ticket of the issue then says what it waits for, if anything.
async fn dependency_has_pr(
    svc: &Services,
    project: &ProjectSettings,
    dependency: u64,
) -> Result<bool> {
    let repo = &project.repo;
    let parent = parent_ticket(svc, project, dependency)?;
    if parent.is_some_and(|p| p.has_pr()) || is_pull(svc, project, dependency).await? {
        return Ok(true);
    }
    let kind = project.provider().kind();
    if svc.store.done_with_pr(repo, &kind, dependency)?.is_some() {
        return Ok(true);
    }
    let external = svc
        .forge
        .prs_for_issue(repo, &project.issue_ref(dependency))
        .await?;
    Ok(external.iter().any(|pr| pr.open))
}

/// Whether `issue` should be skipped because of its labels, prior work, or
/// because someone else already opened a PR for it.
fn skip_by_label_or_history(
    project: &ProjectSettings,
    issue: &Issue,
    store: &crate::db::Store,
) -> Result<bool> {
    let assigned = store.workflow_for(project, (Item::Issue, &issue.labels), Goal::Implement)?;
    let label = project.intake.analyze_label.as_deref();
    let analyzed = label.is_some_and(|l| has_label(issue, l))
        && assigned.as_ref().is_some_and(|(_, g)| g.only_analyzes());
    let kind = project.provider().kind();
    // The operator cancelled its last ticket, or its pull request merged without
    // closing the issue: both leave the label on, and only a person starts it
    // again.
    if store.is_held(&project.repo, &kind, issue.number)? {
        return Ok(true);
    }
    let stays_open = kind.stays_open() || analyzed;
    if stays_open && store.was_done(&project.repo, &kind, issue.number)? {
        return Ok(true);
    }
    // Nor does anything close an issue whose workflow, such as Analysis, ended
    // without a pull request: claiming it again would repeat the work.
    if let Some((workflow, _)) = assigned
        && store.ended_without_pr(&project.repo, &kind, issue.number, &workflow)?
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
/// or, unless a milestone selects the issues, lost the labels and the assignee
/// that do. The list alone does not tell, as it holds only so many issues.
fn left_intake(by: &Intake, project: &ProjectSettings, issue: &Issue) -> bool {
    if matches!(by, Intake::Milestone { .. }) {
        return !issue.open;
    }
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

/// Let go of the issue the finished `ticket` holds if it left the intake.
async fn release_if_left(
    by: &Intake,
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
) -> Result<()> {
    // A ticket without an item has no issue to keep out of the intake.
    let Some(item) = ticket.forge_item() else {
        return svc.store.release_held(ticket.id);
    };
    // Asked at each poll of a milestone as long as the issue is open, so with
    // one request: the whole issue takes another for what blocks it.
    if matches!(by, Intake::Milestone { .. }) {
        match svc.source.resolve(&item.repo, item.number).await {
            Ok(found) if found.open => return Ok(()),
            Err(e) if !is_not_found(&e) => return Err(e),
            _ => {}
        }
    }
    let issue = match svc.source.issue(&item.repo, item.number).await {
        Ok(issue) if left_intake(by, project, &issue) => Some(issue),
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
    /// Claim the failed builds, and new issues for the free worker slots.
    pub(super) async fn claim_new(&self) -> Result<()> {
        self.claim_from_intake(true).await
    }

    /// Claim new issues for the free worker slots (see [`Scheduler::budget`]),
    /// and the failed builds too when `builds` is set; note in `backlog`
    /// whether startable issues were left unclaimed.
    ///
    /// Each call starts one project further down the list, so that a project
    /// with a long backlog does not take every slot that frees from the
    /// projects after it.
    pub(super) async fn claim_from_intake(&self, builds: bool) -> Result<()> {
        let projects = self.svc().settings.projects.clone();
        let first = self.first_project.fetch_add(1, Ordering::SeqCst) % projects.len().max(1);
        let mut backlog = false;
        for project in projects.iter().cycle().skip(first).take(projects.len()) {
            if self.can_work(project) {
                backlog |= self.claim_in(project, builds).await?;
            }
        }
        self.backlog.store(backlog, Ordering::SeqCst);
        Ok(())
    }

    /// `claim_from_intake` for one project; true when startable issues may be
    /// left unclaimed.
    async fn claim_in(&self, project: &ProjectSettings, builds: bool) -> Result<bool> {
        let svc = self.svc();
        if builds && matches!(self.intake, Intake::Autonomous) {
            Box::pin(super::builds::claim(&svc, project)).await;
        }
        let milestone = match &self.intake {
            Intake::Autonomous => None,
            Intake::Milestone { repo, milestone } if repo.eq_ignore_ascii_case(&project.repo) => {
                Some((repo, milestone))
            }
            Intake::Milestone { .. } | Intake::Manual => return Ok(false),
        };
        // Every slot is taken or soon needed: the issues wait on the forge,
        // where the other installations see them too, and are ranked again
        // when a slot frees. Nothing is listed, so a milestone cannot tell
        // whether any is left: it waits. Nor are held issues that left the
        // intake let go: that only lets them be claimed again, which waits
        // for a free slot anyway.
        let budget = self.budget()?;
        if budget == 0 {
            return Ok(milestone.is_some());
        }
        match self.selected(project, milestone).await {
            Ok(issues) => {
                self.release_held(project, &issues).await?;
                self.claim_ready(project, issues, budget).await
            }
            // A milestone cannot tell what is left either: it waits for a
            // poll that lists its issues.
            Err(e) => {
                log(&format!("{}: cannot list issues: {e:#}", project.repo));
                Ok(milestone.is_some())
            }
        }
    }

    /// How many issues the intake may claim now: `max_parallel` less the
    /// tickets that hold a worker slot or will soon need one
    /// ([`crate::ticket::State::needs_slot`]). `CHECKING` counts although
    /// checks that run elsewhere hold no slot, since the ticket comes back to
    /// one within minutes. Tickets that wait for a person or another issue
    /// (`AWAITING_REVIEW`, `WAITING`, `BLOCKED`) do not count: they would stop
    /// the intake for days. Nor do tickets held back by a usage limit or a
    /// signed-out agent: they may wait as long, and another project's agent
    /// may still work. Issues claimed by hand are never limited.
    fn budget(&self) -> Result<usize> {
        let svc = self.svc();
        let unfinished = svc.store.unfinished()?;
        let busy = unfinished
            .iter()
            .filter(|t| t.state.needs_slot() && !self.held_back(t))
            .count();
        Ok(svc.settings.daemon.max_parallel.saturating_sub(busy))
    }

    /// Let go of the held issues that left the intake: when one
    /// comes back, as when a person puts its label on again, it is claimed.
    /// Reads only a held issue that is not in `listed`, and as a rule once.
    async fn release_held(&self, project: &ProjectSettings, listed: &[Issue]) -> Result<()> {
        let svc = self.svc();
        let kind = project.provider().kind();
        let milestone = matches!(self.intake, Intake::Milestone { .. });
        for ticket in svc.store.held(&project.repo, &kind)? {
            // An issue that no milestone run claimed is likely outside this
            // milestone, and would be read at every poll.
            if milestone && ticket.origin != Origin::Milestone {
                continue;
            }
            if listed.iter().any(|i| i.number == ticket.number) {
                continue;
            }
            if let Err(e) = release_if_left(&self.intake, &svc, project, &ticket).await {
                // It stays held, and the next poll asks again.
                log(&format!(
                    "{}: cannot tell whether it left the intake: {e:#}",
                    ticket.reference()
                ));
            }
        }
        Ok(())
    }

    /// The open issues of the `milestone` (its repository and name), or
    /// without one those the project's intake selects.
    async fn selected(
        &self,
        project: &ProjectSettings,
        milestone: Option<(&String, &String)>,
    ) -> Result<Vec<Issue>> {
        match milestone {
            None => self.autonomous(project).await,
            Some((repo, milestone)) => self.svc().source.milestone(repo, milestone).await,
        }
    }

    /// The issues the project's intake selects.
    async fn autonomous(&self, project: &ProjectSettings) -> Result<Vec<Issue>> {
        let mut labels = project.intake.labels.clone();
        labels.extend(project.intake.analyze_label.clone());
        let selector = Selector {
            labels,
            assignee: project.intake.assignee.clone(),
        };
        self.svc().source.eligible(&project.repo, &selector).await
    }

    /// Claim up to `budget` issues that can start now, best ranked first.
    /// True when the budget ran out before the list did: what is left may
    /// still start.
    async fn claim_ready(
        &self,
        project: &ProjectSettings,
        mut issues: Vec<Issue>,
        budget: usize,
    ) -> Result<bool> {
        issues.sort_by_key(|i| rank(i, &project.intake.priority_labels));
        let origin = match self.intake {
            Intake::Milestone { .. } => Origin::Milestone,
            _ => Origin::Autonomous,
        };
        let kind = project.provider().kind();
        let mut left = budget;
        let mut issues = issues.into_iter();
        let mut claims = Claims::default();
        for issue in issues.by_ref() {
            let ready = (project, &kind, origin, &mut claims);
            if self.claim_if_ready(ready, &issue).await? {
                left -= 1;
                if left == 0 {
                    break;
                }
            }
        }
        Ok(!issues.as_slice().is_empty())
    }

    /// Claim one issue if it can start, and say whether it was claimed.
    /// Skipping an issue that cannot be checked is safer than starting it (it
    /// may have a pull request already), and must not stop the other issues
    /// and projects of this poll.
    async fn claim_if_ready(
        &self,
        (project, kind, origin, claims): (&ProjectSettings, &Kind, Origin, &mut Claims),
        issue: &Issue,
    ) -> Result<bool> {
        let start = match self.can_start(project, issue, claims).await {
            Ok(start) => start,
            Err(e) => {
                log(&format!(
                    "{}#{}: skipped this poll: {e:#}",
                    project.repo, issue.number
                ));
                false
            }
        };
        if !start {
            return Ok(false);
        }
        let new = crate::db::NewIssue {
            kind,
            issue,
            goal: crate::ticket::Goal::Implement,
            origin,
        };
        let Some(ticket) = self.svc().store.claim_issue(&project.repo, &new)? else {
            return Ok(false);
        };
        log(&format!("claimed {}", ticket.reference()));
        Ok(true)
    }

    /// Not skipped, not taken, and every dependency already has a pull
    /// request, to stack on or to wait for, or had one that merged. An issue
    /// that has a pull request of its own is claimed too: its ticket asks a
    /// person whether to babysit or take over that pull request
    /// (`Job::try_adopt_existing`), instead of the issue being passed over
    /// without a word.
    async fn can_start(
        &self,
        project: &ProjectSettings,
        issue: &Issue,
        claims: &mut Claims,
    ) -> Result<bool> {
        let svc = self.svc();
        if !issue.open
            || svc
                .store
                .open_ticket(&project.repo, &project.provider().kind(), issue.number)?
                .is_some()
        {
            return Ok(false);
        }
        if skip_by_label_or_history(project, issue, &svc.store)?
            || super::builds::reports(&svc, &project.repo, issue.number)?
        {
            return Ok(false);
        }
        for dependency in &issue.blocked_by {
            if !dependency_has_pr(&svc, project, *dependency).await? {
                return Ok(false);
            }
        }
        Ok(!claims.held(&svc, project, issue).await?)
    }
}

/// The claims in a project's repository (`intake.shared_claims`), listed once
/// per poll, and only when an issue passed every other check: one GitHub call
/// per project and poll at most, none when nothing can start.
#[derive(Default)]
pub(super) enum Claims {
    #[default]
    Unread,
    Listed(Vec<String>),
    /// The list could not be read: no issue starts this poll, since its
    /// claim would likely fail as well.
    Failed,
}

impl Claims {
    /// Whether some installation holds `issue`. This installation's own
    /// claims are those of its unfinished tickets, which the intake skips
    /// before it asks, and of finished ones it keeps skipping.
    async fn held(
        &mut self,
        svc: &Services,
        project: &ProjectSettings,
        issue: &Issue,
    ) -> Result<bool> {
        if !project.intake.shared_claims {
            return Ok(false);
        }
        if matches!(self, Self::Unread) {
            *self = match svc.forge.claims(&project.repo).await {
                Ok(names) => Self::Listed(names),
                Err(e) => {
                    *self = Self::Failed;
                    return Err(e.context("cannot list the claims"));
                }
            };
        }
        let name = crate::forge::claim::name(&project.provider().issue(issue.number));
        match self {
            Self::Listed(names) => Ok(names.contains(&name)),
            Self::Unread | Self::Failed => anyhow::bail!("the claims could not be listed"),
        }
    }
}
