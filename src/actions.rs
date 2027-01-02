//! What a person can do to tickets, from the command line or the web page.

use crate::ticket::KindIn;
use crate::{
    app::{ParsedRef, RefHint, parse_reference},
    db::AgentScope,
    forge::Issue,
    lifecycle::{BLOCKED_LABEL, ReviewEnd, Services, effort_assessed, start_run, unblock},
    settings::{Level, ProjectSettings, is_branch_name},
    ticket::{AdoptMode, Effort, EffortSource, Goal, Kind, Origin, PrRef, State, Ticket},
};
use anyhow::{Context, Result, bail};

mod adopt_review;
mod follow_ups;
pub use follow_ups::{
    dismiss_follow_up, fix_follow_up, follow_up_status, issue_title, issues_in,
    open_follow_up_issue,
};

/// The outcome of claiming an issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Claimed {
    /// A new ticket was queued.
    Queued(Box<Ticket>),
    /// The issue already has an unfinished ticket.
    Exists(Box<Ticket>),
}

/// Resolved reference: the project and number, with a hint about whether
/// the input was explicitly a PR URL.
pub(crate) struct Ref<'a> {
    pub project: &'a ProjectSettings,
    pub number: u64,
    pub hint: RefHint,
    /// The kind of ticket the number makes when it is an issue: the project's
    /// (`IssueProvider::kind`); `External` when the reference named the source
    /// repository of a `tickets_from` project, whose issues and pull requests
    /// are all issue-kind tickets of the project; `Fork` when it named the
    /// project's fork and the project takes the fork's issues.
    pub issues: Kind,
}

impl Ref<'_> {
    /// Whether the reference named another repository than the project's:
    /// its number is always an issue-kind ticket.
    pub(crate) const fn elsewhere(&self) -> bool {
        matches!(self.issues, Kind::External(_) | Kind::Fork(_))
    }

    /// The source's pull requests are tickets too (`tickets_from`), so a
    /// number that is a pull request there still makes an issue claim.
    pub(crate) const fn prs_are_issues(&self) -> bool {
        matches!(self.issues, Kind::External(_))
    }

    /// The repository to read the issue from: the fork for a fork issue,
    /// else the project's, which the ticket source redirects to the tracker
    /// that holds its issues.
    pub(crate) fn read_from(&self) -> &str {
        match &self.issues {
            Kind::Fork(fork) => fork,
            _ => &self.project.repo,
        }
    }
}

/// Find the project and number of `owner/name#42`, a GitHub issue/PR URL,
/// or a Jira key such as `CAMEL-12345`. The web preview and the claim share
/// it, so both treat a reference's kind the same way.
pub(crate) fn resolve_ref<'a>(svc: &'a Services, reference: &str) -> Result<Ref<'a>> {
    let reference = reference.trim();
    if let Some((project, number)) = svc.settings.issue_by_key(reference) {
        return Ok(Ref {
            project,
            number,
            hint: RefHint::Issue,
            issues: Kind::Jira,
        });
    }
    let parsed = parse_reference(reference, &svc.settings.daemon.github_url())
        .context("expected owner/name#number, a GitHub URL, or a Jira key")?;
    if let Some(project) = svc.settings.project(&parsed.repo) {
        check_own_repo(project, &parsed)?;
        return Ok(Ref {
            project,
            number: parsed.number,
            hint: parsed.hint,
            issues: project.provider().kind(),
        });
    }
    elsewhere_ref(svc, parsed)
}

/// A reference to another repository than a project's own.
fn elsewhere_ref(svc: &Services, parsed: ParsedRef) -> Result<Ref<'_>> {
    // The reference names the source repository of a `tickets_from` project.
    // Both its issues and its pull requests are tickets of the project, so a
    // pull request URL makes an issue-kind claim, not an adoption.
    if let Some(project) = svc.settings.taking_tickets_from(&parsed.repo) {
        return Ok(Ref {
            project,
            number: parsed.number,
            hint: RefHint::Issue,
            issues: project.provider().kind(),
        });
    }
    if let Some(project) = svc.settings.fork_of(&parsed.repo) {
        return fork_ref(project, parsed);
    }
    bail!("{} is not a configured project", parsed.repo)
}

/// A reference to the fork of a project that takes its issues. A pull
/// request inside the fork is a fork-first ticket's own work, not a ticket.
fn fork_ref(project: &ProjectSettings, parsed: ParsedRef) -> Result<Ref<'_>> {
    if parsed.hint == RefHint::PullRequest {
        return Err(fork_pr_refused(&parsed.repo, parsed.number));
    }
    Ok(Ref {
        project,
        number: parsed.number,
        hint: RefHint::Issue,
        // The fork as the settings name it, whatever the reference's case.
        issues: Kind::Fork(project.fork.clone().unwrap_or(parsed.repo)),
    })
}

/// Why a pull request inside a fork that gives its issues is not claimed:
/// it is a fork-first ticket's own work. The preview and the claim share it.
pub(crate) fn fork_pr_refused(fork: &str, number: u64) -> anyhow::Error {
    anyhow::anyhow!(
        "{fork}#{number} is a pull request inside the fork: claim the issue, or the upstream pull request"
    )
}

/// Check a reference to the project's own repository: a pull request can only
/// be adopted on a GitHub-tracked project, and an issue of a Jira or
/// `tickets_from` project must be claimed by its key or source number instead.
fn check_own_repo(project: &ProjectSettings, parsed: &ParsedRef) -> Result<()> {
    if parsed.hint == RefHint::PullRequest {
        check_adopt_supported(project)
    } else {
        check_tickets_from(project, &parsed.repo, parsed.number)
    }
}

fn check_tickets_from(project: &ProjectSettings, repo: &str, number: u64) -> Result<()> {
    if let Some(from) = project.provider().elsewhere() {
        bail!(
            "{repo} takes its tickets from {from}: claim {} instead",
            project.issue_name(number)
        );
    }
    Ok(())
}

/// Refuse to adopt a pull request for a project whose tickets live in an
/// external tracker: the daemon would have no issue to tie the adoption to.
fn check_adopt_supported(project: &ProjectSettings) -> Result<()> {
    if project.provider().elsewhere().is_some() {
        bail!(
            "{} uses an external issue tracker; adopting a pull request is not supported",
            project.repo
        );
    }
    Ok(())
}

/// Options for `claim` beyond the reference itself.
#[derive(Default)]
pub struct ClaimOpts<'a> {
    pub analyze: bool,
    /// Review the pull request the reference names.
    pub review: bool,
    pub agent: Option<&'a str>,
    pub adopt_mode: Option<AdoptMode>,
    /// The effort level a person set on the ticket.
    pub effort: Option<Level>,
    /// Whether the ticket plans before implementing (used from #29).
    pub plan: Option<bool>,
    /// The workflow to run and its published version, instead of the one the
    /// project assigns.
    pub workflow: Option<(&'a str, i64)>,
    /// Work on the fork first and be promoted upstream (`Some(true)`), or
    /// not (`Some(false)`); `None` follows the project's `promote`.
    pub promote: Option<bool>,
}

impl ClaimOpts<'_> {
    /// The goal the ticket is created with, instead of being saved again as
    /// an analysis once claimed.
    const fn goal(&self) -> Goal {
        if self.analyze {
            Goal::Analyze
        } else {
            Goal::Implement
        }
    }

    /// The fork a claimed issue works on first, if it does.
    fn fork_first(&self, project: &ProjectSettings) -> Option<String> {
        let promote = !self.analyze && self.promote.unwrap_or(project.promote.is_some());
        project.fork.clone().filter(|_| promote)
    }
}

/// Refuse `--promote` where nothing can be promoted: promotion opens an
/// upstream pull request for a GitHub issue of the project, from its fork.
fn check_promote(r: &Ref<'_>, opts: &ClaimOpts<'_>) -> Result<()> {
    if let Kind::Fork(fork) = &r.issues {
        return check_fork_issue(fork, opts);
    }
    let project = r.project;
    if opts.promote != Some(true) {
        return Ok(());
    }
    let repo = &project.repo;
    if project.fork.is_none() {
        bail!("{repo} has no fork to work on first: --promote needs `fork`");
    }
    if project.provider().kind() != Kind::GitHub {
        bail!("--promote works on GitHub issues of {repo} only, not with jira or tickets_from");
    }
    if opts.analyze || opts.adopt_mode.is_some() {
        bail!("--promote cannot be combined with --analyze, --babysit or --takeover");
    }
    Ok(())
}

/// A fork issue always works on the fork first, and has no pull request to
/// adopt: refuse the options that say otherwise.
fn check_fork_issue(fork: &str, opts: &ClaimOpts<'_>) -> Result<()> {
    if opts.promote == Some(false) {
        bail!("an issue of {fork} always works on the fork first: --no-promote does not apply");
    }
    if opts.adopt_mode.is_some() {
        bail!(
            "an issue of {fork} cannot adopt a pull request: --babysit and --takeover do not apply"
        );
    }
    Ok(())
}

/// Queue an issue or adopt a PR. Accepts `owner/name#42`, a GitHub issue
/// or PR URL, or a Jira key. When the reference is a pull request, the
/// ticket adopts it; when it is an issue, the full workflow runs.
///
/// `adopt_mode` selects babysit or takeover when the reference is a PR.
/// When `None` and the reference is a PR, the claim is refused: the
/// caller must ask the user to choose. Claiming a ticket that waits for
/// that choice (`Ticket::awaiting_mode`) with a mode settles it.
pub async fn claim(svc: &Services, reference: &str, opts: ClaimOpts<'_>) -> Result<Claimed> {
    // An analysis is not an implementation, so it has no adoption mode: the
    // two options together would drop the mode when the ticket becomes an
    // analysis (its payload has no `adopt_mode`).
    if opts.analyze && opts.adopt_mode.is_some() {
        bail!("--analyze cannot be combined with --babysit or --takeover");
    }
    if opts.review {
        return Box::pin(claim_review(svc, reference, &opts)).await;
    }
    let r = resolve_ref(svc, reference)?;
    check_promote(&r, &opts)?;
    if let Some(agent) = opts.agent {
        let agent = known_agent(svc, agent)?;
        svc.check_agent_account(r.project, agent)?;
    }
    if let Some(existing) = claimed_already(svc, &r)? {
        return Box::pin(claimed_again(svc, (r.project, &opts), existing)).await;
    }
    Box::pin(claim_new(svc, &r, &opts)).await
}

/// Queue the review of a pull request, whether or not the project reviews the
/// ones people open. Its number is always one of the project's own repository,
/// wherever the project takes its issues from.
async fn claim_review(svc: &Services, reference: &str, opts: &ClaimOpts<'_>) -> Result<Claimed> {
    let others = opts.analyze || opts.adopt_mode.is_some();
    if others || opts.effort.is_some() || opts.plan.is_some() {
        bail!("--review takes no other option than --agent");
    }
    let parsed = parse_reference(reference.trim(), &svc.settings.daemon.github_url())
        .context("expected owner/name#number or the URL of a pull request")?;
    let project = svc
        .settings
        .project(&parsed.repo)
        .with_context(|| format!("{} is not a configured project", parsed.repo))?;
    let agent = opts.agent.map(|a| known_agent(svc, a)).transpose()?;
    if let Some(agent) = agent {
        svc.check_agent_account(project, agent)?;
    }
    let pull = open_pull(svc, &project.repo, parsed.number).await?;
    enqueue_review(svc, project, &pull, opts, agent)
}

async fn open_pull(svc: &Services, repo: &str, number: u64) -> Result<crate::forge::Pull> {
    let pull = any_pull(svc, repo, number).await?;
    if !pull.open {
        bail!("{repo}#{number} is not an open pull request");
    }
    Ok(pull)
}

fn enqueue_review(
    svc: &Services,
    project: &ProjectSettings,
    pull: &crate::forge::Pull,
    opts: &ClaimOpts<'_>,
    agent: Option<&str>,
) -> Result<Claimed> {
    let repo = project.repo.as_str();
    let new = crate::db::NewReviewTicket {
        repo,
        pull,
        origin: Origin::Manual,
        beside_work: svc.reviews_beside_work(project),
    };
    if let Some(ticket) = claim_with_choices(svc, opts, agent, || svc.store.claim_review(&new))? {
        return wake_on_queued(svc, Ok(Claimed::Queued(ticket)));
    }
    // It may be an issue's ticket, which opened or adopted the pull request:
    // the review, when there is one, is what was asked for.
    let mut owners = svc.store.pull_owners(repo, pull.number, 0)?;
    owners.sort_by_key(|t| t.goal() != Goal::Review);
    let existing = match owners.into_iter().next() {
        None => svc
            .store
            .open_ticket(repo, &Kind::PullRequest, pull.number)?,
        owner => owner,
    };
    let existing = existing.map(Box::new).context("ticket vanished")?;
    Ok(Claimed::Exists(existing))
}

/// Queue the backport of a merged pull request to each of `branches`, whether or
/// not the project takes the ones that labels ask for. Nothing is queued when one
/// of the branches cannot get it.
pub async fn backport(
    svc: &Services,
    reference: &str,
    branches: &[String],
) -> Result<Vec<Claimed>> {
    let parsed = parse_reference(reference.trim(), &svc.settings.daemon.github_url())
        .context("expected owner/name#number or the URL of a pull request")?;
    let project = svc
        .settings
        .project(&parsed.repo)
        .with_context(|| format!("{} is not a configured project", parsed.repo))?;
    let (repo, number) = (&project.repo, parsed.number);
    let pull = any_pull(svc, repo, number).await?;
    if pull.merged.is_none() {
        bail!("{repo}#{number} is not merged");
    }
    let onto = backport_targets(svc, repo, &pull, branches).await?;
    let claim = |onto| enqueue_backport(svc, repo, &pull, onto);
    onto.into_iter().map(claim).collect()
}

/// `branches`, each once, when the pull request can go to every one of them.
async fn backport_targets<'a>(
    svc: &Services,
    repo: &str,
    pull: &crate::forge::Pull,
    branches: &'a [String],
) -> Result<Vec<&'a str>> {
    let mut onto: Vec<&str> = Vec::new();
    for branch in branches.iter().map(|b| b.trim()) {
        if onto.contains(&branch) {
            continue;
        }
        if branch == pull.base_ref {
            bail!("{repo}#{} merged into '{branch}' itself", pull.number);
        }
        if !is_branch_name(branch) || svc.forge.branch_head(repo, branch).await?.is_none() {
            bail!("{repo} has no branch '{branch}'");
        }
        onto.push(branch);
    }
    if onto.is_empty() {
        bail!("name at least one branch to backport to");
    }
    Ok(onto)
}

fn enqueue_backport(
    svc: &Services,
    repo: &str,
    pull: &crate::forge::Pull,
    onto: &str,
) -> Result<Claimed> {
    let new = crate::db::NewBackport {
        repo,
        pull,
        onto,
        origin: Origin::Manual,
    };
    if let Some(ticket) = svc.store.claim_backport(&new)?.map(Box::new) {
        return wake_on_queued(svc, Ok(Claimed::Queued(ticket)));
    }
    let kind = Kind::Backport(onto.to_owned());
    let existing = svc.store.open_ticket(repo, &kind, pull.number)?;
    let existing = existing.map(Box::new).context("ticket vanished")?;
    Ok(Claimed::Exists(existing))
}

async fn any_pull(svc: &Services, repo: &str, number: u64) -> Result<crate::forge::Pull> {
    match svc.forge.pull(repo, number).await {
        Err(e) if crate::forge::is_not_found(&e) => bail!("{repo}#{number} is not a pull request"),
        found => found,
    }
}

/// Claim what nothing claimed yet: the pull request, or the issue.
async fn claim_new(svc: &Services, r: &Ref<'_>, opts: &ClaimOpts<'_>) -> Result<Claimed> {
    let agent = opts.agent.map(|a| known_agent(svc, a)).transpose()?;
    let promoted_pr = || {
        anyhow::anyhow!(
            "{}#{} is a pull request: only an issue can be worked on the fork and promoted",
            r.project.repo,
            r.number
        )
    };
    if r.hint == RefHint::PullRequest {
        if opts.promote == Some(true) {
            return Err(promoted_pr());
        }
        let pr_result = claim_pr(svc, r.project, r.number, opts, agent).await;
        if !is_not_found(&pr_result) {
            return wake_on_queued(svc, pr_result);
        }
    }
    let result = match try_issue(svc, r, opts, agent).await? {
        IssueResult::Claimed(c) => Ok(*c),
        IssueResult::Closed => bail!("{} is closed", r.issues.issue_name(r.project, r.number)),
        IssueResult::NotFound(e) if matches!(r.issues, Kind::Fork(_)) => Err(fork_error(r, e)),
        IssueResult::NotFound(_) if opts.promote == Some(true) => Err(promoted_pr()),
        IssueResult::NotFound(_) if r.hint != RefHint::PullRequest => {
            claim_pr(svc, r.project, r.number, opts, agent).await
        }
        IssueResult::NotFound(e) => Err(e),
    };
    wake_on_queued(svc, result)
}

/// A fork number that is a pull request, not an issue, gets the same
/// refusal as a fork pull request URL.
fn fork_error(r: &Ref<'_>, e: anyhow::Error) -> anyhow::Error {
    if e.downcast_ref::<crate::forge::NotAnIssue>().is_some() {
        fork_pr_refused(r.read_from(), r.number)
    } else {
        e
    }
}

/// The unfinished ticket for what the reference names: the pull request,
/// the issue, or either when the reference does not tell.
fn claimed_already(svc: &Services, r: &Ref<'_>) -> Result<Option<Ticket>> {
    let issue = r.issues.clone();
    let kinds = match r.hint {
        RefHint::PullRequest => vec![Kind::PullRequest],
        RefHint::Issue => vec![issue],
        RefHint::Ambiguous => vec![issue, Kind::PullRequest],
    };
    for kind in &kinds {
        if let Some(existing) = svc.store.open_ticket(&r.project.repo, kind, r.number)? {
            return Ok(Some(existing));
        }
    }
    Ok(None)
}

/// A claim of something that already has a ticket. With a mode, it settles
/// how a blocked ticket adopts the pull request it asked about, and lets it
/// go on. Only a ticket that asked (`awaiting_mode`) changes: one already
/// adopted keeps its mode. A review ticket hands its pull request over to a
/// new ticket that adopts it in that mode.
async fn claimed_again(
    svc: &Services,
    (project, opts): (&ProjectSettings, &ClaimOpts<'_>),
    mut ticket: Ticket,
) -> Result<Claimed> {
    let mode = opts.adopt_mode;
    if let (Some(mode), Goal::Review) = (mode, ticket.goal()) {
        return Box::pin(adopt_review::adopt(svc, project, ticket, mode, opts)).await;
    }
    let awaiting = ticket.awaiting_mode().is_some();
    let Some(mode) = mode.filter(|_| awaiting) else {
        return Ok(Claimed::Exists(Box::new(ticket)));
    };
    if ticket.state != State::Blocked {
        return Ok(Claimed::Exists(Box::new(ticket)));
    }
    // A ticket already adopted (one that blocked with no mode: pre-#177) does
    // not re-run `try_adopt_existing`, so set here what the mode needs. An
    // issue ticket that found an open pull request re-runs that step, which
    // sets the fields itself, so leave it alone.
    let adopted = ticket.origin == Origin::Adopted;
    if adopted {
        settle_adopt_mode(svc, &mut ticket, mode).await?;
    }
    let d = ticket.impl_data_mut_or_err()?;
    d.adopt_mode = Some(mode);
    // One that is adopted already has its pull request.
    d.mode_for = d.awaiting_mode.take().filter(|_| !adopted);
    let ticket = reopen(svc, ticket, "claim").await?;
    Ok(Claimed::Queued(Box::new(ticket)))
}

/// Set what a chosen mode needs on an already-adopted ticket whose mode was
/// missing, so it can go on without adopting from scratch. Babysit needs the
/// head branch to push to and push access to it; takeover supersedes the
/// original pull request. The pull request to adopt is the original the ticket
/// took over (`supersedes`), or its own [`Ticket::pr`] when it never opened one —
/// never a pull request the daemon opened itself.
async fn settle_adopt_mode(svc: &Services, ticket: &mut Ticket, mode: AdoptMode) -> Result<()> {
    let supersedes = ticket.impl_data_mut_or_err()?.supersedes;
    let Some(original) = ticket.superseded_pr().or_else(|| ticket.pr()) else {
        return Ok(());
    };
    match mode {
        // A ticket that already opened its own pull request keeps it and the
        // original it supersedes; one that has not records the original now.
        // `prs_for_issue` finds only pull requests that close the issue: the
        // taken-over work claims to, until an agent turn says otherwise.
        AdoptMode::Takeover if supersedes.is_none() => {
            ticket.impl_data_mut_or_err()?.supersedes = Some(original.number);
            ticket.complete = true;
        }
        AdoptMode::Takeover => {}
        AdoptMode::Babysit => settle_babysit(svc, ticket, original).await?,
    }
    Ok(())
}

/// Settle babysit on an already-adopted ticket: push to the contributor's
/// branch of pull request `original`, after the push-access check. A ticket
/// that had taken over switches to building on the contributor's pull request.
async fn settle_babysit(svc: &Services, ticket: &mut Ticket, original: PrRef) -> Result<()> {
    let project = svc
        .settings
        .project(&ticket.repo)
        .context("unknown project")?;
    let pr = svc.forge.pr(&original.repo, original.number).await?;
    let Some(push_to) = push_target(svc, project, &pr).await? else {
        bail!(
            "cannot babysit {repo}#{number}: the daemon cannot push to {head}. Choose \
             takeover with `amaru claim {reference} --takeover`, or give it write access there \
             and choose babysit again",
            repo = original.repo,
            number = original.number,
            head = pr.head_repo,
            reference = ticket.reference(),
        );
    };
    ticket.head_ref = Some(pr.head_ref.clone()).filter(|r| !r.is_empty());
    ticket.push_to = push_to;
    if ticket.impl_data_mut_or_err()?.supersedes.take().is_some() {
        ticket.work_on_pull(original.number);
        ticket.complete = false;
    }
    Ok(())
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
    r: &Ref<'_>,
    opts: &ClaimOpts<'_>,
    agent: Option<&str>,
) -> Result<IssueResult> {
    Ok(match svc.source.issue(r.read_from(), r.number).await {
        Ok(issue) if !issue.open => IssueResult::Closed,
        // An issue that is there but cannot be queued is not looked up as a
        // pull request: that would hide why.
        Ok(issue) => IssueResult::Claimed(Box::new(enqueue(svc, r, &issue, opts, agent)?)),
        Err(e) => IssueResult::NotFound(e),
    })
}

fn is_not_found(result: &Result<Claimed>) -> bool {
    result.as_ref().is_err_and(crate::forge::is_not_found)
}

async fn claim_pr(
    svc: &Services,
    project: &ProjectSettings,
    pr_number: u64,
    opts: &ClaimOpts<'_>,
    agent: Option<&str>,
) -> Result<Claimed> {
    let repo = &project.repo;
    // The claim's issue-not-found fallback can reach this for an external
    // tracker; refuse, as `resolve_ref` does for a pull request URL.
    check_adopt_supported(project)?;
    if let Some(existing) = svc.store.open_ticket(repo, &Kind::PullRequest, pr_number)? {
        return Ok(Claimed::Exists(Box::new(existing)));
    }
    let pr = svc.forge.pr(repo, pr_number).await?;
    let adopt = adoption(svc, project, &pr, opts.adopt_mode).await?;
    enqueue_adopted(svc, &adopt, opts, agent)
}

/// The adoption of `pr` in `mode`, once the pull request is open, a mode was
/// chosen, and, for a babysit, the daemon can push to its branch.
async fn adoption(
    svc: &Services,
    project: &ProjectSettings,
    pr: &crate::forge::PullRequest,
    mode: Option<AdoptMode>,
) -> Result<crate::db::AdoptPr> {
    let (repo, pr_number) = (&project.repo, pr.number);
    let mode = adoptable(repo, pr, mode)?;
    let title = resolve_title(svc, repo, pr_number).await;
    let branch = format!("{}adopt-{pr_number}", project.branch_prefix);
    let head_ref = if mode == AdoptMode::Babysit && !pr.head_ref.is_empty() {
        Some(pr.head_ref.clone())
    } else {
        None
    };
    let push_to = if mode == AdoptMode::Babysit {
        babysit_target(svc, project, pr).await?
    } else {
        None
    };
    Ok(crate::db::AdoptPr {
        repo: project.repo.clone(),
        number: pr_number,
        title,
        branch,
        // The job stacks the ticket when that is another ticket's branch.
        base: Some(pr.base_ref.clone())
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| project.base_branch.clone()),
        origin: Origin::Adopted,
        adopt_mode: mode,
        head_ref,
        push_to,
    })
}

/// The mode `pr` of `repo` is adopted in, once it is open and one was chosen.
fn adoptable(
    repo: &str,
    pr: &crate::forge::PullRequest,
    mode: Option<AdoptMode>,
) -> Result<AdoptMode> {
    let pr_number = pr.number;
    if !pr.open {
        bail!("{repo}#{pr_number} is not an open pull request");
    }
    if pr.merged {
        bail!("{repo}#{pr_number} is already merged");
    }
    mode.with_context(|| {
        format!("{repo}#{pr_number} is a pull request — choose babysit or takeover")
    })
}

/// Where a babysit of `pr` pushes (see [`push_target`]), or why it cannot.
async fn babysit_target(
    svc: &Services,
    project: &ProjectSettings,
    pr: &crate::forge::PullRequest,
) -> Result<Option<String>> {
    let Some(target) = push_target(svc, project, pr).await? else {
        bail!(
            "{}#{} comes from {} and the daemon cannot push there; use takeover instead",
            project.repo,
            pr.number,
            pr.head_repo
        );
    };
    Ok(target)
}

async fn resolve_title(svc: &Services, repo: &str, pr_number: u64) -> String {
    match svc.source.resolve(repo, pr_number).await {
        Ok(r) => Some(r.title),
        Err(e) => {
            crate::scheduler::log(&format!("{repo}#{pr_number}: cannot read the title: {e:#}"));
            None
        }
    }
    .filter(|t| !t.is_empty())
    .unwrap_or_else(|| format!("PR #{pr_number}"))
}

/// Where babysitting `pr` pushes: `Some(None)` to the project's own push
/// repository, `Some(Some(repo))` to a contributor's repository or to the
/// upstream itself (a maintainer's PR in a fork-configured project), and
/// `None` when the daemon cannot push to the pull request's branch.
///
/// `Job::target()` reads the stored repository back: the upstream there means
/// "push to the upstream, no fork".
pub(crate) async fn push_target(
    svc: &Services,
    project: &ProjectSettings,
    pr: &crate::forge::PullRequest,
) -> Result<Option<Option<String>>> {
    let push_repo = project.fork.as_deref().unwrap_or(&project.repo);
    if on_push_repo(&pr.head_repo, push_repo) {
        return Ok(Some(None));
    }
    // A pull request whose branch is on the upstream repository itself (a
    // maintainer's PR in a fork-configured project). Babysit must push to the
    // upstream, where the head lives, not to the fork: store the upstream so
    // `Job::target()` reads it as `fork: None`. The daemon can only do this
    // when it can push to the upstream; otherwise it must take the PR over.
    // Keep this before the fork `can_push` checks so nobody "fixes" it to
    // `Some(None)` (which would push to the fork and never move the PR, #175).
    if project.fork.is_some() && pr.head_repo.eq_ignore_ascii_case(&project.repo) {
        if svc.forge.can_push(&project.repo).await? {
            return Ok(Some(Some(project.repo.clone())));
        }
        return Ok(None);
    }
    if svc.forge.can_push(&pr.head_repo).await? {
        return Ok(Some(Some(pr.head_repo.clone())));
    }
    if pr.maintainer_can_modify && svc.forge.can_push(&project.repo).await? {
        return Ok(Some(Some(pr.head_repo.clone())));
    }
    Ok(None)
}

/// Whether `head_repo` names the daemon's own push repository rather than a
/// fork, so a pull request on it is the daemon's own work and babysit pushes to
/// the daemon's own repository (`push_target` returns `Some(None)`). An empty
/// `head_repo` is GitHub returning `head.repo: null`: a branch on the repository
/// itself, or a pull request whose fork was deleted — both treated the same way.
pub(crate) const fn on_push_repo(head_repo: &str, push_repo: &str) -> bool {
    head_repo.is_empty() || head_repo.eq_ignore_ascii_case(push_repo)
}

fn enqueue_adopted(
    svc: &Services,
    adopt: &crate::db::AdoptPr,
    opts: &ClaimOpts<'_>,
    agent: Option<&str>,
) -> Result<Claimed> {
    let repo = &adopt.repo;
    let number = adopt.number;
    match claim_with_choices(svc, opts, agent, || svc.store.claim_pr(adopt))? {
        Some(ticket) => Ok(Claimed::Queued(ticket)),
        None => Ok(Claimed::Exists(Box::new(
            svc.store
                .open_ticket(repo, &Kind::PullRequest, number)?
                .context("ticket vanished")?,
        ))),
    }
}

/// Queue the fetched issue, unless a ticket for it appeared meanwhile.
fn enqueue(
    svc: &Services,
    r: &Ref<'_>,
    issue: &Issue,
    opts: &ClaimOpts<'_>,
    agent: Option<&str>,
) -> Result<Claimed> {
    let (project, kind) = (r.project, &r.issues);
    let repo = &project.repo;
    let new = crate::db::NewIssue {
        kind,
        issue,
        goal: opts.goal(),
        origin: Origin::Manual,
        fork_first: opts.fork_first(project),
    };
    let claim = || {
        let mut ticket = svc.store.claim_issue(repo, &new)?;
        if let (Some(ticket), Some(mode)) = (&mut ticket, opts.adopt_mode) {
            ticket.impl_data_mut_or_err()?.adopt_mode = Some(mode);
            svc.store.save(ticket)?;
        }
        Ok(ticket)
    };
    match claim_with_choices(svc, opts, agent, claim)? {
        Some(ticket) => Ok(Claimed::Queued(ticket)),
        None => {
            let existing = svc.store.open_ticket(repo, kind, issue.number)?;
            Ok(Claimed::Exists(
                existing.map(Box::new).context("ticket vanished")?,
            ))
        }
    }
}

/// Add the ticket that `claim` inserts together with the agent, effort and plan
/// chosen for it, and the run of the chosen workflow, in one transaction: the
/// scheduler may start a queued ticket as soon as it can read it, so it must
/// never read one without them. No ticket is added when the workflow cannot
/// start. `None` when `claim` finds that the item has a ticket already. The
/// ticket is boxed at once, so the claim paths that build a `Claimed` keep their
/// stack frames under the `large_stack_frames` threshold.
fn claim_with_choices(
    svc: &Services,
    opts: &ClaimOpts<'_>,
    agent: Option<&str>,
    claim: impl FnOnce() -> Result<Option<Ticket>>,
) -> Result<Option<Box<Ticket>>> {
    svc.store.together(|| {
        let Some(mut ticket) = claim()?.map(Box::new) else {
            return Ok(None);
        };
        if let Some(agent) = agent {
            svc.store
                .choose_agent(&AgentScope::Ticket(ticket.id), Some(agent))?;
            let details = serde_json::json!({ "agent": agent });
            svc.store.event(ticket.id, "AGENT_CHOSEN", &details)?;
        }
        // claim's `--plan`/`--no-plan` only ever sets; it never clears.
        set_user_effort(svc, &mut ticket, "claim", opts.effort, opts.plan.map(Some))?;
        if let Some((workflow, version)) = opts.workflow {
            start_run(svc, ticket.id, workflow, version)?;
        }
        Ok(Some(ticket))
    })
}

/// Store the effort a person chose on the ticket, as `source: User`, and
/// announce it. Nothing happens when neither effort nor plan is given.
/// `phase` names where the choice came from (claim or endpoint).
fn set_user_effort(
    svc: &Services,
    ticket: &mut Ticket,
    phase: &str,
    effort: Option<Level>,
    plan: Option<Option<bool>>,
) -> Result<()> {
    if effort.is_none() && plan.is_none() {
        return Ok(());
    }
    let project = svc
        .settings
        .project(&ticket.repo)
        .with_context(|| format!("{} is not a configured project", ticket.repo))?;
    // Given: set or clear it. Absent: keep what the ticket had.
    let plan_needed = plan.unwrap_or_else(|| ticket.effort.as_ref().and_then(|e| e.plan_needed));
    let level = effort.unwrap_or_else(|| ticket.effort_level(project));
    let effort = Effort {
        level,
        plan_needed,
        source: EffortSource::User,
        reasons: vec![match phase {
            "endpoint" => "set on the page".to_string(),
            "claim" => "set at the claim".to_string(),
            other => format!("set from the {other}"),
        }],
        escalations: Vec::new(),
        review: None,
    };
    svc.store.event(
        ticket.id,
        "EFFORT_ASSESSED",
        &effort_assessed(phase, &effort, false),
    )?;
    ticket.effort = Some(Box::new(effort));
    svc.store.save(ticket)?;
    Ok(())
}

/// Whether a ticket has not started implementing yet, so its effort can
/// still change: up to and including the plan phase (#29).
pub(crate) const fn before_implementation(state: State) -> bool {
    matches!(
        state,
        State::Queued | State::Waiting | State::Preparing | State::Planning
    )
}

/// Set a ticket's effort from a person, before it starts implementing.
/// Refused once implementation began, so a running session is left alone.
pub fn set_effort(
    svc: &Services,
    id: i64,
    level: Option<Level>,
    plan: Option<Option<bool>>,
) -> Result<Ticket> {
    let mut ticket = svc.store.get(id)?.context("no such ticket")?;
    if !before_implementation(ticket.state) {
        bail!(
            "ticket {id} is {}: its effort can no longer change",
            ticket.state
        );
    }
    set_user_effort(svc, &mut ticket, "endpoint", level, plan)?;
    Ok(ticket)
}

/// Let a blocked ticket continue from the step where it stopped, as `by` (the
/// web page, the command line) asked.
pub async fn resume(svc: &Services, id: i64, by: &str) -> Result<Ticket> {
    let ticket = resumable(svc, id)?;
    reopen(svc, ticket, by).await
}

/// The blocked ticket `id`, when unblocking it lets it go on. Unblocking
/// does not answer an approval or a required form: the run would only stop
/// again with the same request.
fn resumable(svc: &Services, id: i64) -> Result<Ticket> {
    let ticket = svc.store.get(id)?.context("no such ticket")?;
    if ticket.state != State::Blocked {
        bail!("ticket {id} is {}, not blocked", ticket.state);
    }
    refuse_page_wait(svc, id)?;
    Ok(ticket)
}

/// Fail when the ticket's workflow waits for an answer only the web page
/// gives: letting the ticket go on would only block it again.
fn refuse_page_wait(svc: &Services, id: i64) -> Result<()> {
    if let Some(waiting) = crate::lifecycle::waits_on_page(svc, id)? {
        let what = match waiting.kind {
            crate::workflow::records::InterventionKind::Approval => "an approval",
            _ => "input",
        };
        bail!(
            "the workflow waits for {what} at step {}: answer it on the web page",
            waiting.node
        );
    }
    Ok(())
}

async fn reopen(svc: &Services, mut ticket: Ticket, by: &str) -> Result<Ticket> {
    save_reopened(svc, &mut ticket, by)?;
    after_reopening(svc, &ticket).await;
    Ok(ticket)
}

/// Save a blocked ticket as going on, together with its run.
fn save_reopened(svc: &Services, ticket: &mut Ticket, by: &str) -> Result<()> {
    let unblocked = crate::lifecycle::unblocked_event(ticket, by);
    unblock(ticket);
    crate::lifecycle::go_on(svc, ticket, unblocked, |t| {
        crate::lifecycle::resume_run(svc, t)
    })
}

/// Take the blocked label off a ticket saved as going on, and wake the daemon.
/// Only once it is saved: a save refused as a conflict leaves the label, which
/// keeps the ticket blocked. A label left behind after the save must not stop
/// a person from unblocking.
async fn after_reopening(svc: &Services, ticket: &Ticket) {
    crate::lifecycle::try_unlabel(svc, ticket, BLOCKED_LABEL).await;
    svc.wake.notify_one();
}

/// Longest guidance the daemon accepts, in bytes.
pub const MAX_GUIDANCE: usize = 20_000;

/// Fail for a ticket that reached its goal: there is nothing left to guide.
fn refuse_finished(ticket: &Ticket) -> Result<()> {
    if ticket.state == State::Done && ticket.goal() == Goal::Review {
        bail!(
            "the review of {0} is over: ask for another with `amaru claim {0} --review`",
            ticket.reference()
        );
    }
    if ticket.state == State::Done && ticket.has_pr() {
        bail!("the pull request has merged; open a new issue for follow-up work");
    }
    Ok(())
}

/// Fail when `ticket`, about to go on, would work on a pull request that another
/// one reviews, or review one that another works on.
fn refuse_reviewed_and_worked_on(svc: &Services, ticket: &Ticket) -> Result<()> {
    let Some(pr) = ticket.pr() else {
        return Ok(());
    };
    let beside = svc
        .settings
        .project(&pr.repo)
        .is_some_and(|p| svc.reviews_beside_work(p));
    let owners = svc.store.pull_owners(&pr.repo, pr.number, ticket.id)?;
    let clash = |o: &&Ticket| !crate::db::may_share_pull(beside, ticket, o);
    let Some(other) = owners.iter().find(clash) else {
        return Ok(());
    };
    let reviews = |t: &Ticket| t.goal() == Goal::Review;
    if reviews(ticket) || reviews(other) {
        bail!(
            "ticket {} {} pull request #{}: cancel it first",
            other.id,
            if reviews(other) {
                "reviews"
            } else {
                "works on"
            },
            pr.number
        );
    }
    Ok(())
}

/// Reopen a terminal ticket so the agent can act on new guidance.
fn reopen_terminal(svc: &Services, ticket: &mut Ticket, by: &str) -> Result<()> {
    if ticket.is_discussion() {
        return reopen_discussion(svc, ticket, by);
    }
    refuse_finished(ticket)?;
    if svc
        .store
        .open_ticket(&ticket.repo, &ticket.kind, ticket.number)?
        .is_some()
    {
        bail!("another ticket is already open for this issue");
    }
    refuse_reviewed_and_worked_on(svc, ticket)?;
    let next = reopened_state(ticket);
    ticket.reason = None;
    ticket.forget_rejected();
    ticket.state = next;
    ticket.fix_rounds = 0;
    // The review wait that owed it is over.
    ticket.refresh = crate::ticket::Owed::NotNeeded;
    // A fresh review round must not be suppressed by a stale guard from
    // before the ticket reached its terminal state.
    ticket.addressing_feedback.clear();
    ticket.review_quiet.wait = None;
    ticket.checks = None;
    let reopened = serde_json::json!({ "to": next, "by": by });
    svc.store
        .save_with_event(ticket, None, "REOPENED", &reopened)
}

/// Where a terminal ticket that is not a discussion goes on.
fn reopened_state(ticket: &Ticket) -> State {
    if ticket.goal() == Goal::Review {
        State::Queued
    } else if ticket.has_pr() {
        State::AddressingReview
    } else if ticket.worktree.is_some() {
        State::Implementing
    } else {
        State::Queued
    }
}

/// Reopen a resolved discussion by starting a fresh Discuss run and moving it
/// to `Implementing`. The message that reopened it is added as guidance right
/// after (see [`guide`]) and folded into the new run's first `respond` turn.
///
/// A discussion must never return through `Queued`: the classic prepare step
/// would fetch, label and comment on the forge issue that shares its number.
/// Starting a fresh run instead makes the reopen behave exactly like the first
/// start, which the web page promises ("reopen it by sending a message").
fn reopen_discussion(svc: &Services, ticket: &mut Ticket, by: &str) -> Result<()> {
    let (discuss, version) = discuss_workflow(svc)?;
    ticket.reason = None;
    ticket.state = State::Implementing;
    let reopened = serde_json::json!({ "to": State::Implementing, "by": by });
    // The fresh run and the reopened ticket are saved together: a poll never
    // sees it active without its run.
    let note = crate::db::Note::of("REOPENED", &reopened);
    svc.store.save_with(ticket, Some(&note), |t| {
        crate::lifecycle::start_run(svc, t.id, discuss, version).map(drop)
    })?;
    // It may have been cancelled, or resolved, while it rested after an
    // error: the scheduler forgets that rest, as `revive` asks for others.
    crate::scheduler::lock(&svc.retries).insert(ticket.id);
    Ok(())
}

/// Give the ticket's agent directions in its own session. A blocked ticket
/// continues at once, unless its workflow waits for an answer on the web
/// page (an approval, a required form): guidance does not answer it, so the
/// ticket stays blocked and the guidance waits for the next agent step. A
/// running agent is stopped and resumed with the guidance; a ticket
/// waiting for review runs a turn for it and pushes.
/// The daemon acts on it at its next poll.
///
/// Directions given here, by someone who can read the ticket's page, take the
/// place of a reviewer's feedback that the guard stopped the ticket on.
pub async fn guide(svc: &Services, id: i64, text: &str, by: &str) -> Result<Ticket> {
    let closed = Box::pin(closed_pull(svc, id)).await?;
    let guided = svc.store.together(|| {
        replace_held(svc, id, by)?;
        forget_pull(svc, id, closed)?;
        record_guidance(svc, id, text, by)
    })?;
    after_guidance(svc, guided).await
}

/// Like [`guide`], with what a reviewer wrote on the ticket's issue. The
/// comment may say anything about feedback the guard stopped the ticket on, so
/// that feedback stays pending and waits for a person again.
pub(crate) async fn guide_from_comment(
    svc: &Services,
    id: i64,
    text: &str,
    by: &str,
) -> Result<Ticket> {
    let guided = svc.store.together(|| record_guidance(svc, id, text, by))?;
    after_guidance(svc, guided).await
}

async fn after_guidance(svc: &Services, (ticket, reopened): (Ticket, bool)) -> Result<Ticket> {
    if reopened {
        Box::pin(after_reopening(svc, &ticket)).await;
    } else if ticket.state != State::Blocked {
        svc.queue_wake(ticket.id);
    }
    Ok(ticket)
}

/// Keep directions for a ticket that has work to do, for its next agent turn.
/// False, with nothing kept, when it has none any more: unlike [`guide`], this
/// never brings back a ticket that a person cancelled meanwhile.
pub(crate) fn guide_at_work(svc: &Services, id: i64, text: &str, by: &str) -> Result<bool> {
    svc.store.together(|| {
        let ticket = svc.store.get(id)?.context("no such ticket")?;
        if !ticket.state.needs_slot() {
            return Ok(false);
        }
        record_guidance(svc, id, text, by)?;
        Ok(true)
    })
}

/// Check and keep the guidance, with what it does to the ticket: one in a
/// terminal state is reopened, and a blocked one goes on. The ticket, and
/// whether it was blocked and goes on. For [`crate::db::Store::together`].
fn record_guidance(svc: &Services, id: i64, text: &str, by: &str) -> Result<(Ticket, bool)> {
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
    let on_page = ticket.state == State::Blocked
        && crate::lifecycle::waits_on_page(svc, ticket.id)?.is_some();
    let stopped = stopped_for(&ticket, on_page);
    svc.store.add_guidance(id, by, text, stopped.as_deref())?;
    svc.store.event(
        id,
        "GUIDANCE",
        &serde_json::json!({ "by": by, "text": text, "state": ticket.state }),
    )?;
    let goes_on = ticket.state == State::Blocked && !on_page;
    if goes_on {
        // Guidance never lets a reviewer's rejected feedback through.
        if ticket.guard_held.is_some() {
            ticket.forget_rejected();
        }
        // Clears the review guard too.
        save_reopened(svc, &mut ticket, by)?;
    } else {
        clear_review_guard(svc, &mut ticket)?;
    }
    Ok((ticket, goes_on))
}

/// Mark the reviewer's feedback that the guard stopped ticket `id` on as
/// handled: the directions of `by` take its place, and the agent never gets it.
fn replace_held(svc: &Services, id: i64, by: &str) -> Result<()> {
    let mut ticket = svc.store.get(id)?.context("no such ticket")?;
    if ticket.state != State::Blocked {
        return Ok(());
    }
    let Some(held) = ticket.guard_held.take() else {
        return Ok(());
    };
    ticket.forget_rejected();
    let replaced = serde_json::json!({ "feedback": held.id, "author": held.author, "by": by });
    ticket.handled_feedback.push(held.id);
    svc.store
        .save_with_event(&mut ticket, None, "FEEDBACK_REPLACED", &replaced)
}

/// Why the ticket was stopped, recorded with the guidance for the agent: a
/// blocked ticket's reason, unless its workflow waits for an answer on the
/// web page (`on_page`). The guidance then goes to the step after the
/// answer, and the block reason (the approval asked for) is no longer why
/// the agent stopped.
fn stopped_for(ticket: &Ticket, on_page: bool) -> Option<String> {
    (ticket.state == State::Blocked && !on_page)
        .then(|| ticket.reason.clone())
        .flatten()
}

/// Clear the addressing guard on a ticket waiting for review, so the guidance
/// turn's new round is not suppressed on the next poll. Such a ticket is idle
/// (no job owns it), so the save is safe; a ticket in any other live state is
/// driven by its own job, which clears the guard when it answers the round,
/// and a save here would bump the row under that job and make it give way.
fn clear_review_guard(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    if ticket.state == State::AwaitingReview && !ticket.addressing_feedback.is_empty() {
        ticket.addressing_feedback.clear();
        svc.store.save(ticket)?;
    }
    Ok(())
}

/// Longest discussion title the daemon accepts, in bytes.
pub const MAX_DISCUSSION_TITLE: usize = 500;

/// Start a discussion: a conversation with the agent about a topic, with no
/// forge issue and no pull request. The ticket runs the built-in Discuss
/// workflow (respond, await the next message, respond again), so it is created
/// in `Implementing` with its run started; the scheduler drives the first
/// agent turn at its next poll.
pub async fn start_discussion(
    svc: &Services,
    repo: &str,
    title: &str,
    topic: &str,
    agent: Option<&str>,
) -> Result<Ticket> {
    let (title, topic) = check_discussion(title.trim(), topic.trim())?;
    let project = svc
        .settings
        .project(repo.trim())
        .with_context(|| format!("{repo} is not a configured project"))?;
    let agent = agent.map(|a| known_agent(svc, a)).transpose()?;
    if let Some(agent) = agent {
        svc.check_agent_account(project, agent)?;
    }
    let mut ticket = new_discussion(project, title, topic);
    // The opening message the timeline shows: the title is the user's question,
    // the topic any detail they added. The topic is also the ticket body, which
    // the agent's first turn reads.
    let created = serde_json::json!({ "title": title, "topic": topic });
    let branch = |number| format!("{}discuss-{number}", project.branch_prefix);
    save_discussion(svc, &mut ticket, &created, branch, agent)?;
    svc.wake.notify_one();
    Ok(ticket)
}

/// Save a new discussion, the agent the person chose and its Discuss run
/// together: no poll starts it without them, and a failure leaves nothing.
fn save_discussion(
    svc: &Services,
    ticket: &mut Ticket,
    created: &serde_json::Value,
    branch: impl FnOnce(u64) -> String,
    agent: Option<&str>,
) -> Result<()> {
    let (discuss, version) = discuss_workflow(svc)?;
    svc.store.together(|| {
        svc.store.create_discussion(ticket, created, branch)?;
        let id = ticket.id;
        if let Some(agent) = agent {
            svc.store
                .choose_agent(&AgentScope::Ticket(id), Some(agent))?;
            svc.store
                .event(id, "AGENT_CHOSEN", &serde_json::json!({ "agent": agent }))?;
        }
        crate::lifecycle::start_run(svc, id, discuss, version).map(drop)
    })
}

/// The Discuss workflow and its published version, which every discussion
/// runs on.
fn discuss_workflow(svc: &Services) -> Result<(&'static str, i64)> {
    let discuss = crate::workflow::builtin::DISCUSS_ID;
    let version = svc
        .store
        .workflow(discuss)?
        .and_then(|w| w.published)
        .context("the Discuss workflow has no published version")?;
    Ok((discuss, version))
}

/// Check a discussion's title and topic, returning them as given (already
/// trimmed by the caller).
fn check_discussion<'a>(title: &'a str, topic: &'a str) -> Result<(&'a str, &'a str)> {
    if title.is_empty() {
        bail!("a discussion needs a title");
    }
    if title.len() > MAX_DISCUSSION_TITLE {
        bail!("the title is limited to {MAX_DISCUSSION_TITLE} bytes");
    }
    if topic.len() > MAX_GUIDANCE {
        bail!("the topic is limited to {MAX_GUIDANCE} bytes");
    }
    Ok((title, topic))
}

/// A fresh discussion ticket: `Implementing` straight away (its Discuss run
/// drives it), with the opening topic as the body and a local checkout branch
/// for the agent to read the code; nothing is ever pushed. Its id, number and
/// branch come from `Store::create_discussion`.
fn new_discussion(project: &ProjectSettings, title: &str, topic: &str) -> Ticket {
    // `Ticket` has private fields, so it is filled in after its default.
    let mut ticket = Ticket::default();
    ticket.repo.clone_from(&project.repo);
    ticket.kind = Kind::Discussion;
    title.clone_into(&mut ticket.title);
    topic.clone_into(&mut ticket.body);
    ticket.origin = Origin::Manual;
    // A discussion keeps the default goal and data; its kind is the marker.
    ticket.state = State::Implementing;
    ticket.base = Some(project.base_branch.clone());
    ticket
}

/// Resolve a discussion: mark it done once the user is finished with it.
/// Only discussions resolve this way; an implementation ticket reaches `Done`
/// by merging its pull request.
pub fn resolve_discussion(svc: &Services, id: i64, by: &str) -> Result<Ticket> {
    let mut ticket = svc.store.get(id)?.context("no such ticket")?;
    if !ticket.is_discussion() {
        bail!("ticket {id} is not a discussion");
    }
    if ticket.state.is_terminal() {
        bail!("ticket {id} is already {}", ticket.state);
    }
    let from = ticket.state;
    ticket.state = State::Done;
    ticket.reason = None;
    let resolved = serde_json::json!({ "from": from, "to": State::Done, "by": by });
    // The Discuss run ends with the ticket, succeeded, in the same save: a
    // discussion has no review step, so ending it as a merge only ends the run.
    let note = crate::db::Note::of("RESOLVED", &resolved);
    svc.store.save_with(&mut ticket, Some(&note), |t| {
        crate::lifecycle::end_review(svc, t, crate::lifecycle::ReviewEnd::Merged)
    })?;
    svc.wake.notify_one();
    Ok(ticket)
}

/// Skip the ticket's checks once: the next time they would run, the ticket
/// goes on as if they passed. Checks that are running stop at the daemon's
/// next poll, and a ticket blocked on failing checks continues. The pull
/// request says the checks were skipped.
pub async fn skip_checks(svc: &Services, id: i64, by: &str) -> Result<Ticket> {
    let (ticket, reopened) = svc.store.together(|| record_skip(svc, id, by))?;
    if reopened {
        Box::pin(after_reopening(svc, &ticket)).await;
    } else {
        svc.queue_wake(id);
    }
    Ok(ticket)
}

/// Keep the skip, and let a ticket that its failing checks blocked go on. The
/// ticket, and whether it was blocked. For [`crate::db::Store::together`].
fn record_skip(svc: &Services, id: i64, by: &str) -> Result<(Ticket, bool)> {
    let mut ticket = svc.store.get(id)?.context("no such ticket")?;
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
        save_reopened(svc, &mut ticket, by)?;
    }
    Ok((ticket, blocked_on_checks))
}

/// Publish the work of a ticket that stopped before its pull request: the
/// agent committed its work but reported that it could not go on, or a
/// later step stopped. The ticket runs the checks (unless the operator skips
/// them), then pushes the branch and opens or updates the pull request,
/// without another agent turn or a self-review. A stopped agent step counts
/// as done and the run goes on from there; a workflow that needs another agent
/// step first is refused.
#[allow(clippy::too_many_lines)]
pub async fn publish(svc: &Services, id: i64, by: &str) -> Result<Ticket> {
    let mut ticket = svc.store.get(id)?.context("no such ticket")?;
    if ticket.state != State::Blocked {
        bail!("ticket {id} is {}, not blocked", ticket.state);
    }
    match ticket.goal() {
        Goal::Implement | Goal::Backport => {}
        Goal::Analyze => bail!("ticket {id} analyzes its issue: it has no branch to publish"),
        Goal::Review => bail!("ticket {id} reviews a pull request: it has no branch to publish"),
    }
    let from = ticket.blocked_from;
    if from == Some(State::Analyzing) {
        bail!("ticket {id} stopped at a step that analyzes its issue: unblock it to go on");
    }
    let publishable = matches!(
        from,
        Some(State::Implementing | State::Checking | State::SelfReview | State::Publishing)
    );
    if !publishable || ticket.branch.is_none() {
        bail!("ticket {id} stopped before its work was committed: it has nothing to publish");
    }
    refuse_page_wait(svc, id)?;
    let taken = crate::lifecycle::take_stopped(svc, &ticket).await?;
    save_published(svc, &mut ticket, taken, by)?;
    // A label left behind must not stop a person from unblocking.
    crate::lifecycle::try_unlabel(svc, &ticket, BLOCKED_LABEL).await;
    svc.wake.notify_one();
    Ok(ticket)
}

/// Save a ticket that goes on to its publish step, with the run that goes on
/// from the stopped agent step, `taken` as done.
pub(crate) fn save_published(
    svc: &Services,
    ticket: &mut Ticket,
    taken: Option<Box<crate::lifecycle::Taken>>,
    by: &str,
) -> Result<()> {
    let published = serde_json::json!({ "by": by, "from": ticket.blocked_from });
    unblock(ticket);
    ticket.state = State::Checking;
    ticket.self_reviewed = true;
    if taken.is_some() {
        // The agent did not say that this work is ready.
        ticket.recheck = crate::ticket::Owed::Due;
    }
    crate::lifecycle::go_on(svc, ticket, ("PUBLISH", published), |t| {
        if let Some(taken) = taken {
            taken.save(svc, by)?;
        }
        crate::lifecycle::resume_run(svc, t)
    })
}

/// End the review of a fork-first ticket's pull request inside the fork:
/// its workflow goes on to draft the upstream texts and ask for their
/// approval before anything is public. Refused with [`promote_refusal`]'s
/// reason.
pub fn promote(svc: &Services, id: i64, by: &str) -> Result<Ticket> {
    let mut ticket = svc.store.get(id)?.context("no such ticket")?;
    if let Some(reason) = promote_refusal(svc, &ticket)? {
        bail!("{reason}");
    }
    crate::lifecycle::request_promotion(svc, &mut ticket, by)?;
    svc.queue_wake(id);
    Ok(ticket)
}

/// Why the ticket cannot be promoted now, or `None` when it can: it is not
/// fork-first or is promoted already, it does not wait for review, it is
/// stacked on a parent that is not done, or its workflow cannot take Promote
/// (`lifecycle::promotion_blocked`). The page shows the reason on the
/// disabled Promote button.
pub fn promote_refusal(svc: &Services, ticket: &Ticket) -> Result<Option<String>> {
    let id = ticket.id;
    // A reason, not an error: the page asks on every view of the ticket.
    let Some(project) = svc.settings.project(&ticket.repo) else {
        return Ok(Some(format!("{} is not a configured project", ticket.repo)));
    };
    if !ticket.fork_first() {
        let reason =
            format!("ticket {id} does not work on the fork first: there is nothing to promote");
        return Ok(Some(reason));
    }
    if ticket.promoted() {
        return Ok(Some(format!("ticket {id} is promoted already")));
    }
    if ticket.state != State::AwaitingReview {
        let state = ticket.state;
        let reason =
            format!("ticket {id} is {state}: it can be promoted while it waits for review");
        return Ok(Some(reason));
    }
    if let Some(reason) = crate::lifecycle::parent_not_done(svc, project, ticket)? {
        return Ok(Some(format!(
            "ticket {id} cannot be promoted yet: {reason}"
        )));
    }
    crate::lifecycle::promotion_blocked(svc, ticket)
}

/// Make a queued ticket work on the fork first and be promoted upstream
/// (`on`), or work upstream. Refused with [`fork_first_refusal`]'s reason,
/// and turning it on needs the project's fork, which the ticket pins.
pub fn set_fork_first(svc: &Services, id: i64, on: bool, by: &str) -> Result<Ticket> {
    let mut ticket = svc.store.get(id)?.context("no such ticket")?;
    if let Some(reason) = fork_first_refusal(svc, &ticket)? {
        bail!("ticket {id} cannot change where it works: {reason}");
    }
    if ticket.fork_first() == on {
        return Ok(ticket);
    }
    let fork = if on {
        let project = svc.settings.project(&ticket.repo);
        let fork = project.and_then(|p| p.fork.clone());
        Some(fork.with_context(|| format!("{} has no fork to work on first", ticket.repo))?)
    } else {
        None
    };
    ticket.impl_data_mut_or_err()?.fork_first = on;
    ticket.push_to = fork;
    let details = serde_json::json!({ "fork_first": on, "fork": ticket.push_to, "by": by });
    svc.store
        .save_with_event(&mut ticket, None, "FORK_FIRST_CHANGED", &details)?;
    Ok(ticket)
}

/// Why the ticket cannot switch between working on the fork first and
/// working upstream, or `None` when it can. Only a queued implementation of
/// a GitHub issue of the project can: `fork_first` picks the workflow and
/// the repository its pull request lives in, so it is fixed once the ticket
/// starts.
pub fn fork_first_refusal(svc: &Services, ticket: &Ticket) -> Result<Option<String>> {
    if let Some(reason) = fork_first_fixed(ticket) {
        return Ok(Some(reason));
    }
    let query = crate::db::RunQuery {
        ticket: Some(ticket.id),
        limit: 1,
        ..crate::db::RunQuery::default()
    };
    let started = svc.store.runs(&query)?.1 > 0;
    Ok(started.then(|| "its workflow started, and it picks where the pull request lives".into()))
}

/// [`fork_first_refusal`]'s reasons that the ticket alone tells.
fn fork_first_fixed(ticket: &Ticket) -> Option<String> {
    if let Kind::Fork(fork) = &ticket.kind {
        return Some(format!("an issue of {fork} always works on the fork first"));
    }
    if ticket.goal() != Goal::Implement {
        return Some("an analysis opens no pull request".into());
    }
    if ticket.kind != Kind::GitHub || ticket.origin == Origin::Adopted {
        return Some("only a GitHub issue of the project works on the fork first".into());
    }
    // `claim --promote` refuses an adoption mode too: an adopted pull
    // request is upstream, and the ticket would look for it in the fork.
    let data = ticket.impl_data();
    if data.is_some_and(|d| d.adopt_mode.is_some() || d.awaiting_mode.is_some()) {
        return Some("it was claimed to adopt a pull request, which is upstream".into());
    }
    if !matches!(ticket.state, State::Queued | State::Waiting) || ticket.pr().is_some() {
        return Some(format!(
            "it is {}: it changes only before it starts",
            ticket.state
        ));
    }
    None
}

/// `name` when it is a runtime's, or names an agent profile.
fn known_agent<'a>(svc: &Services, name: &'a str) -> Result<&'a str> {
    let name = name.trim();
    if svc.knows_agent(name)? {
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
        "no agent {name}: the runtimes are {}, and agent profiles are named profile:<id>",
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
    svc.check_agent_account(project, agent)?;
    let from = svc.ticket_agent(project, &ticket)?;
    svc.store
        .choose_agent(&AgentScope::Ticket(id), Some(agent))?;
    if from != agent {
        let details = serde_json::json!({ "agent": agent, "from": from, "by": by });
        svc.store.event(id, "AGENT_CHOSEN", &details)?;
        // What stopped the old agent says nothing about the new one.
        crate::scheduler::lock(&svc.retries).insert(id);
        svc.wake.notify_one();
    }
    Ok(ticket)
}

/// Choose the agent that new tickets of a project get; `None` goes back to
/// the project's own. Tickets that started keep their agent.
pub fn choose_default_agent(svc: &Services, repo: &str, agent: Option<&str>) -> Result<String> {
    let agent = agent.map(|a| known_agent(svc, a)).transpose()?;
    let project = svc
        .settings
        .project(repo.trim())
        .with_context(|| format!("{repo} is not a configured project"))?;
    if let Some(a) = &agent {
        svc.check_agent_account(project, a)?;
    }
    let scope = AgentScope::Project(project.repo.clone());
    svc.store
        .choose_agent(&scope, agent.filter(|a| *a != project.agent))?;
    svc.default_agent(project)
}

/// Take a cancelled ticket up again. A cancelled discussion reopens on a fresh
/// Discuss run, never through `Queued` and the classic prepare step (which would
/// act on the forge issue that shares its number), as reopening by message does.
async fn revive(svc: &Services, ticket: &mut Ticket) -> Result<()> {
    if ticket.is_discussion() {
        return reopen_discussion(svc, ticket, "operator");
    }
    ticket.state = take_up(svc, ticket).await?;
    ticket.blocked_from = None;
    ticket.reason = None;
    // What stopped it before does not say what its next stop is about.
    ticket.forget_rejected();
    // What the cancelled round did not get to is offered again.
    ticket.addressing_feedback.clear();
    ticket.review_quiet.wait = None;
    // A person asks for another try: the checks run afresh.
    ticket.checks = None;
    let retried = serde_json::json!({ "from": "CANCELLED", "to": ticket.state });
    let note = crate::db::Note::of("RETRIED", &retried);
    svc.store.save_with(ticket, Some(&note), |t| {
        refuse_reviewed_and_worked_on(svc, t)
    })?;
    // It may have been cancelled while it rested after an error.
    crate::scheduler::lock(&svc.retries).insert(ticket.id);
    Ok(())
}

/// Clear error backoff on an active ticket, or revive a cancelled one so
/// the scheduler picks it up again.
pub async fn retry(svc: &Services, id: i64) -> Result<Ticket> {
    let mut ticket = svc.store.get(id)?.context("no such ticket")?;
    match ticket.state {
        State::Cancelled => {
            revive(svc, &mut ticket).await?;
            svc.wake.notify_one();
            Ok(ticket)
        }
        s if s.needs_slot() => {
            crate::scheduler::lock(&svc.retries).insert(id);
            svc.store
                .event(id, "RETRIED", &serde_json::json!({ "state": s }))?;
            svc.wake.notify_one();
            Ok(ticket)
        }
        _ => bail!("ticket {id} is {}, cannot retry", ticket.state),
    }
}

/// The own pull request of a cancelled ticket, when a person closed it without
/// merging. Who takes the ticket up again wants another one: with this one
/// still its own, the ticket would end with it again. An adopted ticket keeps
/// its own, which the scheduler follows, and so ends with it.
async fn closed_pull(svc: &Services, id: i64) -> Result<Option<u64>> {
    let ticket = svc.store.get(id)?;
    let own = |t: &Ticket| t.state == State::Cancelled && t.origin != Origin::Adopted;
    let Some(ticket) = ticket.filter(own) else {
        return Ok(None);
    };
    let ended = crate::lifecycle::ended_pull(svc, &ticket).await?;
    Ok(ended.filter(|pr| !pr.merged).map(|pr| pr.number))
}

/// Take the pull request `closed` from the ticket. For
/// [`crate::db::Store::together`].
fn forget_pull(svc: &Services, id: i64, closed: Option<u64>) -> Result<()> {
    let Some(mut ticket) = svc.store.get(id)?.filter(|_| closed.is_some()) else {
        return Ok(());
    };
    if ticket.pr().map(|p| p.number) == closed {
        ticket.leave_closed_pull();
        svc.store.save(&mut ticket)?;
    }
    Ok(())
}

/// The state a retried ticket goes on in: that of the step its run stopped at,
/// or, when the run does not say, the one it was blocked in. It starts over when
/// it was not blocked either, and when its pull request is not open any more. One
/// that a person closed is then not its own any more (`closed_pull`).
async fn take_up(svc: &Services, ticket: &mut Ticket) -> Result<State> {
    // The pull request may have changed since: a review reads it again.
    if ticket.goal() == Goal::Review {
        return Ok(State::Queued);
    }
    if let Some(pr) = ticket.pr()
        && let pull = svc.forge.pr(&pr.repo, pr.number).await?
        && !pull.open
    {
        if !pull.merged && ticket.origin != Origin::Adopted {
            ticket.leave_closed_pull();
        }
        return Ok(State::Queued);
    }
    let stopped = crate::lifecycle::stopped_in(svc, ticket)?;
    Ok(match stopped.or(ticket.blocked_from) {
        // As guidance on such a ticket does.
        Some(State::AwaitingReview) => State::AddressingReview,
        Some(state) => state,
        None => State::Queued,
    })
}

/// Stop babysitting a pull request: cancel the ticket that adopted it.
pub async fn drop_pr(svc: &Services, repo: &str, pr_number: u64) -> Result<Ticket> {
    let ticket = svc
        .store
        .open_ticket(repo, &Kind::PullRequest, pr_number)?
        .with_context(|| format!("no active ticket for {repo}#{pr_number}"))?;
    if ticket.origin != Origin::Adopted {
        bail!("{repo}#{pr_number} was not adopted");
    }
    cancel(svc, ticket.id).await
}

/// Stop working on a ticket; a running daemon stops its agent at once. The
/// issue keeps its label, but the intake leaves it alone (`Store::cancel`). The
/// cancel is saved first; then its integration branch, if it has one, is
/// deleted unless its open pull request targets it
/// (`drop_unused_integration`), since a ticket no job holds (waiting for
/// review, waiting, blocked) is never released by one.
pub async fn cancel(svc: &Services, id: i64) -> Result<Ticket> {
    let mut ticket = svc.store.get(id)?.context("no such ticket")?;
    if ticket.state.is_terminal() {
        bail!("ticket {id} is already {}", ticket.state);
    }
    let cancelled = serde_json::json!({ "by": "operator" });
    svc.store.cancel(&mut ticket, &cancelled, |t| {
        crate::lifecycle::end_review(svc, t, ReviewEnd::Closed)
    })?;
    svc.wake.notify_one();
    if crate::lifecycle::drop_unused_integration(svc, &mut ticket).await {
        // The cancel stands either way. A job that saved the ticket over it
        // meanwhile deletes the branch at its end, and a failed delete is
        // tried again by later polls.
        crate::scheduler::log_err(
            svc.store.save(&mut ticket),
            &format!("{}: cannot save the cancelled ticket", ticket.reference()),
        );
    }
    Ok(ticket)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Fake;

    fn opts(agent: Option<&str>, adopt_mode: Option<AdoptMode>) -> ClaimOpts<'_> {
        ClaimOpts {
            analyze: false,
            review: false,
            agent,
            adopt_mode,
            effort: None,
            plan: None,
            workflow: None,
            promote: None,
        }
    }

    #[test]
    fn on_push_repo_matches_the_daemons_own_repository() {
        // A branch on the daemon's own repository: its own work.
        assert!(on_push_repo("me/app", "me/app"));
        assert!(on_push_repo("ME/App", "me/app"));
        // An empty head repository (GitHub `head.repo: null`), including a
        // pull request whose fork was deleted: treated as the daemon's own.
        assert!(on_push_repo("", "me/app"));
        // A fork: an external contribution.
        assert!(!on_push_repo("contributor/app", "me/app"));
    }

    fn promoting(promote: Option<bool>) -> ClaimOpts<'static> {
        ClaimOpts {
            promote,
            ..opts(None, None)
        }
    }

    async fn claimed(fake: &Fake, reference: &str, promote: Option<bool>) -> Ticket {
        match claim(&fake.svc, reference, promoting(promote))
            .await
            .unwrap()
        {
            Claimed::Queued(t) => *t,
            Claimed::Exists(_) => unreachable!("a new issue is queued"),
        }
    }

    #[tokio::test]
    async fn claims_fork_first_as_the_project_or_the_person_says() {
        let fake = Fake::with_project("", "fork: bot/app\npromote: on_ready\n").await;
        assert!(claimed(&fake, "me/app#7", None).await.fork_first());
        assert!(!claimed(&fake, "me/app#8", Some(false)).await.fork_first());
        let fake = Fake::with_project("", "fork: bot/app\n").await;
        assert!(!claimed(&fake, "me/app#7", None).await.fork_first());
        assert!(claimed(&fake, "me/app#8", Some(true)).await.fork_first());
    }

    #[tokio::test]
    async fn refuses_promote_where_nothing_can_be_promoted() {
        let refused = |fake: &Fake, reference: &'static str, opts: ClaimOpts<'static>| {
            let svc = fake.svc.clone();
            async move {
                claim(&svc, reference, opts)
                    .await
                    .err()
                    .unwrap()
                    .to_string()
            }
        };
        let fake = Fake::new("").await;
        let error = refused(&fake, "me/app#7", promoting(Some(true))).await;
        assert!(error.contains("--promote needs `fork`"), "{error}");
        let fake = Fake::with_project("", "fork: bot/app\n").await;
        let analyze = ClaimOpts {
            analyze: true,
            ..promoting(Some(true))
        };
        let error = refused(&fake, "me/app#7", analyze).await;
        assert!(error.contains("cannot be combined"), "{error}");
        let url = "https://github.com/me/app/pull/7";
        let error = refused(&fake, url, promoting(Some(true))).await;
        assert!(
            error.contains("only an issue can be worked on the fork"),
            "{error}"
        );
        let fake = Fake::with_project("", "fork: bot/app\ntickets_from: org/lib\n").await;
        let error = refused(&fake, "org/lib#7", promoting(Some(true))).await;
        assert!(error.contains("not with jira or tickets_from"), "{error}");
    }

    #[tokio::test]
    async fn claims_an_issue_for_another_agent() {
        let fake = Fake::new("").await;
        assert!(
            claim(&fake.svc, "me/app#7", opts(Some("nope"), None))
                .await
                .is_err()
        );
        let Claimed::Queued(ticket) = claim(&fake.svc, "me/app#7", opts(Some("other"), None))
            .await
            .unwrap()
        else {
            unreachable!("a new issue is queued")
        };
        let project = fake.svc.settings.project("me/app").unwrap();
        assert_eq!(fake.svc.ticket_agent(project, &ticket).unwrap(), "other");
        let unpinned = fake.claim(8).await;
        assert_eq!(
            fake.svc.ticket_agent(project, &unpinned).unwrap(),
            project.agent
        );
    }

    #[tokio::test]
    async fn claims_an_issue_for_analysis() {
        let fake = Fake::new("").await;
        let Claimed::Queued(ticket) = claim(
            &fake.svc,
            "me/app#6",
            ClaimOpts {
                analyze: true,
                review: false,
                agent: None,
                adopt_mode: None,
                effort: None,
                plan: None,
                workflow: None,
                promote: None,
            },
        )
        .await
        .unwrap() else {
            unreachable!("a new issue is queued")
        };
        assert_eq!(ticket.goal(), Goal::Analyze);
        let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
        assert_eq!(stored.goal(), Goal::Analyze);
    }

    /// An analysis has no adoption mode, so the two cannot be asked for
    /// together: the mode would be dropped when the ticket became an analysis.
    #[tokio::test]
    async fn analyze_with_a_mode_is_refused() {
        let fake = Fake::new("").await;
        let result = claim(
            &fake.svc,
            "me/app#6",
            ClaimOpts {
                analyze: true,
                review: false,
                ..opts(None, Some(AdoptMode::Takeover))
            },
        )
        .await;
        let error = result.unwrap_err().to_string();
        assert!(error.contains("--analyze cannot be combined"), "{error}");
        assert!(
            fake.svc.store.get(1).unwrap().is_none(),
            "no ticket created"
        );
    }

    #[tokio::test]
    async fn starts_and_numbers_discussions() {
        let fake = Fake::new("").await;
        let first = start_discussion(&fake.svc, "me/app", "Caching?", "mind the TTLs", None)
            .await
            .unwrap();
        assert_eq!((first.kind.clone(), first.number), (Kind::Discussion, 1));
        assert_eq!(first.state, State::Implementing);
        assert_eq!(first.reference(), "me/app ~ 1");
        // The opening topic is the ticket body the agent's first turn reads.
        assert_eq!(first.body, "mind the TTLs");
        assert!(first.branch.as_deref().unwrap().contains("discuss-1"));
        // Its Discuss workflow run is started and active.
        let run = fake.svc.store.active_run(first.id).unwrap().unwrap();
        assert_eq!(run.workflow_id, crate::workflow::builtin::DISCUSS_ID);
        // It is stored as a discussion, numbered in its own namespace.
        let stored = fake.svc.store.get(first.id).unwrap().unwrap();
        assert!(stored.is_discussion());
        assert_eq!(stored.number, 1);
        let second = start_discussion(&fake.svc, "me/app", "Another topic", "", None)
            .await
            .unwrap();
        assert_eq!(second.number, 2);
        // A discussion needs a title.
        let untitled = start_discussion(&fake.svc, "me/app", "   ", "", None).await;
        assert!(untitled.is_err());
    }

    #[tokio::test]
    async fn resolves_only_an_open_discussion() {
        let fake = Fake::new("").await;
        let first = start_discussion(&fake.svc, "me/app", "Caching?", "", None)
            .await
            .unwrap();
        // Resolving marks a discussion done, once.
        let resolved = resolve_discussion(&fake.svc, first.id, "op").unwrap();
        assert_eq!(resolved.state, State::Done);
        assert!(fake.svc.store.active_run(first.id).unwrap().is_none());
        assert!(resolve_discussion(&fake.svc, first.id, "op").is_err());
        // An implementation ticket cannot be resolved this way.
        let issue = fake.claim(5).await;
        assert!(resolve_discussion(&fake.svc, issue.id, "op").is_err());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn claims_resumes_and_cancels() {
        let fake = Fake::new("").await;
        let Claimed::Queued(ticket) = claim(&fake.svc, " me/app#5 ", opts(None, None))
            .await
            .unwrap()
        else {
            unreachable!("a new issue is queued")
        };
        assert_eq!(ticket.number, 5);
        let dup = claim(&fake.svc, "me/app#5", opts(None, None))
            .await
            .unwrap();
        assert!(matches!(dup, Claimed::Exists(_)));
        assert!(
            claim(&fake.svc, "other/app#5", opts(None, None))
                .await
                .is_err()
        );
        assert!(claim(&fake.svc, "me/app", opts(None, None)).await.is_err());
        assert!(resume(&fake.svc, ticket.id, "web").await.is_err());
        let mut blocked = ticket.clone();
        blocked.state = State::Blocked;
        blocked.blocked_from = Some(State::Implementing);
        fake.svc.store.save(&mut blocked).unwrap();
        assert_eq!(
            resume(&fake.svc, ticket.id, "web").await.unwrap().state,
            State::Implementing
        );
        assert_eq!(
            cancel(&fake.svc, ticket.id).await.unwrap().state,
            State::Cancelled
        );
        assert!(cancel(&fake.svc, ticket.id).await.is_err());
    }

    #[tokio::test]
    async fn claims_a_jira_key() {
        let fake = Fake::jira().await;
        fake.forge
            .update_issue(12, |i| i.key = Some("APP-12".into()));
        let Claimed::Queued(ticket) = claim(
            &fake.svc,
            "https://jira.example.com/browse/APP-12",
            opts(None, None),
        )
        .await
        .unwrap() else {
            unreachable!("a new issue is queued")
        };
        assert_eq!((ticket.repo.as_str(), ticket.number), ("me/app", 12));
        assert_eq!(ticket.reference(), "APP-12");
        assert!(matches!(
            claim(&fake.svc, "app-12", opts(None, None)).await.unwrap(),
            Claimed::Exists(_)
        ));
        let err = claim(&fake.svc, "me/app#12", opts(None, None))
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("claim APP-12 instead"));
    }

    /// Pull request #12, adopted before the project took its tickets from
    /// Jira, is not APP-12, and stays the ticket `drop` finds.
    #[tokio::test]
    async fn claims_a_jira_key_numbered_like_an_adopted_pull_request() {
        let fake = Fake::jira().await;
        let adopt = crate::db::AdoptPr {
            repo: "me/app".into(),
            number: 12,
            title: "Fix a bug".into(),
            branch: "amaru/adopt-12".into(),
            base: "main".into(),
            origin: Origin::Adopted,
            adopt_mode: AdoptMode::Takeover,
            head_ref: None,
            push_to: None,
        };
        let adopted = fake.svc.store.claim_pr(&adopt).unwrap().unwrap();
        fake.forge
            .update_issue(12, |i| i.key = Some("APP-12".into()));
        let Claimed::Queued(ticket) = claim(&fake.svc, "APP-12", opts(None, None)).await.unwrap()
        else {
            unreachable!("APP-12 is not the adopted pull request")
        };
        assert_ne!(ticket.id, adopted.id);
        assert_eq!(ticket.kind, Kind::Jira);
        assert_eq!(ticket.reference(), "APP-12");
        let dropped = drop_pr(&fake.svc, "me/app", 12).await.unwrap();
        assert_eq!(dropped.id, adopted.id);
        let still = fake.svc.store.get(ticket.id).unwrap().unwrap();
        assert_eq!(still.state, State::Queued);
    }

    /// A pull request URL of a `tickets_from` project's source repository is
    /// an issue-kind (`External`) ticket, not an adoption: the source's pull
    /// requests are valid tickets of the project.
    #[tokio::test]
    async fn tickets_from_source_pull_request_is_an_external_claim() {
        let fake = Fake::with_project("", "tickets_from: org/lib\n").await;
        let url = "https://github.com/org/lib/pull/7";
        let Claimed::Queued(ticket) = claim(&fake.svc, url, opts(None, None)).await.unwrap() else {
            unreachable!("the source pull request is an external issue-kind ticket")
        };
        assert_eq!(ticket.kind, Kind::External("org/lib".into()));
        assert_eq!(ticket.origin, Origin::Manual);
        assert_eq!(ticket.number, 7);
    }

    const FORK_ISSUES: &str = "fork: bot/app\nintake: {labels: [a], fork_issues: true}\n";

    /// A reference to the fork of a project that takes its issues claims a
    /// fork-kind ticket, apart from the upstream issue with the same number.
    #[tokio::test]
    async fn a_fork_reference_claims_the_fork_issue() {
        let fake = Fake::with_project("", FORK_ISSUES).await;
        fake.forge
            .add_repo_issue("bot/app", 7, "Fix the fork's docs");
        let claimed = claim(&fake.svc, "Bot/App#7", opts(None, None)).await;
        let Claimed::Queued(ticket) = claimed.unwrap() else {
            unreachable!("a fork issue is a new ticket")
        };
        assert_eq!(ticket.kind, Kind::Fork("bot/app".into()));
        assert_eq!(ticket.push_to.as_deref(), Some("bot/app"));
        assert_eq!(ticket.title, "Fix the fork's docs");
        assert!(ticket.fork_first());
        let again = claim(&fake.svc, "bot/app#7", opts(None, None)).await;
        assert!(matches!(again, Ok(Claimed::Exists(_))), "{again:?}");
        let upstream = claim(&fake.svc, "me/app#7", opts(None, None)).await;
        let Claimed::Queued(upstream) = upstream.unwrap() else {
            unreachable!("upstream #7 is another ticket")
        };
        assert_eq!(upstream.kind, Kind::GitHub);
    }

    /// What a fork reference refuses: a pull request inside the fork,
    /// `--no-promote` and an adoption mode.
    #[tokio::test]
    async fn a_fork_reference_refuses_what_a_fork_issue_cannot_be() {
        let fake = Fake::with_project("", FORK_ISSUES).await;
        fake.forge
            .add_repo_issue("bot/app", 7, "Fix the fork's docs");
        let pull = "https://github.com/bot/app/pull/7";
        let err = claim(&fake.svc, pull, opts(None, None)).await.unwrap_err();
        let said = format!("{err:#}");
        assert!(
            said.contains("claim the issue, or the upstream pull request"),
            "{said}"
        );
        let mut no = opts(None, None);
        no.promote = Some(false);
        assert!(claim(&fake.svc, "bot/app#7", no).await.is_err());
        let babysit = opts(None, Some(AdoptMode::Babysit));
        assert!(claim(&fake.svc, "bot/app#7", babysit).await.is_err());
        assert!(fake.svc.store.unfinished().unwrap().is_empty());
    }

    /// `owner/fork#N` where N is a pull request inside the fork gets the
    /// same refusal as its `/pull/` URL, not "is not an issue".
    #[tokio::test]
    async fn a_fork_shorthand_to_a_pull_request_is_refused_like_its_url() {
        let fake = Fake::with_project("", FORK_ISSUES).await;
        fake.forge
            .add_repo_issue("bot/app", 7, "Fix the fork's docs");
        fake.forge.add_repo_pr("bot/app", 8);
        let err = claim(&fake.svc, "bot/app#8", opts(None, None))
            .await
            .unwrap_err();
        let said = format!("{err:#}");
        assert!(
            said.contains("bot/app#8 is a pull request inside the fork"),
            "{said}"
        );
        assert!(fake.svc.store.unfinished().unwrap().is_empty());
    }

    /// Adopting a pull request stays unsupported for a Jira project; the claim
    /// refuses it, as the web preview now does too.
    #[tokio::test]
    async fn refuses_to_adopt_a_pull_request_for_a_jira_project() {
        let fake = Fake::jira().await;
        let err = claim(
            &fake.svc,
            "https://github.com/me/app/pull/7",
            opts(None, Some(AdoptMode::Takeover)),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("adopting a pull request is not supported"),
            "{err:#}"
        );
    }

    #[tokio::test]
    async fn refuses_a_closed_issue() {
        let fake = Fake::new("").await;
        fake.forge.update_issue(9, |i| i.open = false);
        assert!(
            claim(&fake.svc, "me/app#9", opts(None, None))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn retries_a_cancelled_ticket() {
        let fake = Fake::new("").await;
        let ticket = fake.claim(5).await;
        let mut cancelled = ticket.clone();
        cancelled.state = State::Cancelled;
        cancelled.blocked_from = Some(State::Implementing);
        fake.svc.store.save(&mut cancelled).unwrap();
        let retried = retry(&fake.svc, ticket.id).await.unwrap();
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
        fake.svc.store.save(&mut cancelled).unwrap();
        let retried = retry(&fake.svc, ticket.id).await.unwrap();
        assert_eq!(retried.state, State::Queued);
    }

    /// Retry on a cancelled discussion, or a message after Resolve, ends any
    /// rest it was cancelled in: the scheduler starts it at once.
    #[tokio::test]
    async fn retrying_a_cancelled_discussion_ends_its_rest() {
        let fake = Fake::new("").await;
        let d = start_discussion(&fake.svc, "me/app", "Caching?", "", None)
            .await
            .unwrap();
        cancel(&fake.svc, d.id).await.unwrap();
        let retried = retry(&fake.svc, d.id).await.unwrap();
        assert_eq!(retried.state, State::Implementing);
        assert!(fake.svc.store.active_run(d.id).unwrap().is_some());
        let pending: Vec<i64> = fake.svc.retries.lock().unwrap().iter().copied().collect();
        assert!(pending.contains(&d.id));
    }

    #[tokio::test]
    async fn retries_an_active_ticket_in_error_backoff() {
        let fake = Fake::new("").await;
        let ticket = fake.claim(5).await;
        let retried = retry(&fake.svc, ticket.id).await.unwrap();
        assert_eq!(retried.state, State::Queued);
        let pending: Vec<i64> = fake.svc.retries.lock().unwrap().iter().copied().collect();
        assert!(pending.contains(&ticket.id));
    }

    #[tokio::test]
    async fn refuses_to_retry_done_and_blocked_tickets() {
        let fake = Fake::new("").await;
        let mut ticket = fake.claim(5).await;
        for state in [State::Done, State::Blocked, State::AwaitingReview] {
            ticket.state = state;
            fake.svc.store.save(&mut ticket).unwrap();
            assert!(retry(&fake.svc, ticket.id).await.is_err());
        }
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
        let mode = Some(AdoptMode::Takeover);
        let Claimed::Queued(ticket) = claim(&fake.svc, pr_url, opts(None, mode)).await.unwrap()
        else {
            unreachable!("a new PR is adopted")
        };
        assert_eq!(ticket.origin, Origin::Adopted);
        assert_eq!(ticket.pr_number(), Some(100));
        assert_eq!(
            ticket.impl_data().unwrap().adopt_mode,
            Some(AdoptMode::Takeover)
        );
        assert_eq!(ticket.branch.as_deref(), Some("amaru/adopt-100"));
        assert!(matches!(
            claim(&fake.svc, pr_url, opts(None, mode)).await.unwrap(),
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
        let Claimed::Queued(ticket) =
            claim(&fake.svc, pr_url, opts(None, Some(AdoptMode::Takeover)))
                .await
                .unwrap()
        else {
            unreachable!("a new PR is adopted")
        };
        assert_eq!(
            ticket.branch.as_deref(),
            Some("amaru/adopt-100"),
            "must not reuse the PR's head_ref to avoid overwriting upstream branches"
        );
    }

    fn drain_wake_ids(svc: &Services) -> Vec<i64> {
        svc.wake_ids
            .lock()
            .map(|mut ids| std::mem::take(&mut *ids))
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn guide_on_awaiting_review_wakes_with_ticket_id() {
        let fake = Fake::new("").await;
        let ticket = fake.claim(5).await;
        let mut waiting = ticket.clone();
        waiting.state = State::AwaitingReview;
        fake.svc.store.save(&mut waiting).unwrap();
        guide(&fake.svc, ticket.id, "fix the tests", "op")
            .await
            .unwrap();
        let ids = drain_wake_ids(&fake.svc);
        assert!(
            ids.contains(&ticket.id),
            "guidance should queue a wake for the ticket"
        );
    }

    #[tokio::test]
    async fn guide_on_blocked_wakes_without_ticket_id() {
        let fake = Fake::new("").await;
        let ticket = fake.claim(5).await;
        let mut blocked = ticket.clone();
        blocked.state = State::Blocked;
        blocked.blocked_from = Some(State::Implementing);
        blocked.reason = Some("the checks fail".into());
        fake.svc.store.save(&mut blocked).unwrap();
        let t = guide(&fake.svc, ticket.id, "try again", "op")
            .await
            .unwrap();
        assert_eq!(t.state, State::Implementing);
        // The agent is told why it stopped: no workflow waits on the page.
        let pending = fake.svc.store.pending_guidance(ticket.id).unwrap();
        assert_eq!(pending[0].stopped.as_deref(), Some("the checks fail"));
        let ids = drain_wake_ids(&fake.svc);
        assert!(
            ids.is_empty(),
            "blocked path goes through after_reopening(), not queue_wake()"
        );
    }

    #[tokio::test]
    async fn skip_checks_non_blocked_wakes_with_ticket_id() {
        let fake = Fake::new("").await;
        let ticket = fake.claim(5).await;
        let mut checking = ticket.clone();
        checking.state = State::Checking;
        fake.svc.store.save(&mut checking).unwrap();
        skip_checks(&fake.svc, ticket.id, "op").await.unwrap();
        let ids = drain_wake_ids(&fake.svc);
        assert!(
            ids.contains(&ticket.id),
            "skip_checks should queue a wake for the ticket"
        );
    }

    #[tokio::test]
    async fn retry_cancelled_wakes_scheduler() {
        let fake = Fake::new("").await;
        let ticket = fake.claim(5).await;
        let mut cancelled = ticket.clone();
        cancelled.state = State::Cancelled;
        cancelled.blocked_from = Some(State::Implementing);
        fake.svc.store.save(&mut cancelled).unwrap();
        retry(&fake.svc, ticket.id).await.unwrap();
        let ids = drain_wake_ids(&fake.svc);
        assert!(ids.is_empty(), "retry uses bare notify, not queue_wake");
    }

    /// The loser of a claim race reads the winner's ticket as already
    /// claimed: the winner's row is complete as soon as it is visible, so the
    /// loser's lookup never meets a half-written row.
    #[tokio::test]
    async fn a_claim_that_loses_the_race_is_already_claimed() {
        let fake = Fake::new("").await;
        let mut winner = Ticket::new(0, "me/app".into(), 6, "t".into(), Origin::Manual);
        assert!(fake.svc.store.insert_unchecked(&mut winner).unwrap());
        let mut loser = Ticket::new(0, "me/app".into(), 6, "t".into(), Origin::Manual);
        assert!(!fake.svc.store.insert_unchecked(&mut loser).unwrap());
        let claimed = claim(&fake.svc, "me/app#6", opts(None, None))
            .await
            .unwrap();
        assert!(
            matches!(&claimed, Claimed::Exists(t) if t.id == winner.id),
            "a second claim queued another ticket"
        );
        assert_eq!(
            fake.svc.store.events(winner.id, 0).unwrap()[0].kind,
            "CLAIMED"
        );
    }

    #[tokio::test]
    async fn cancel_wakes_scheduler() {
        let fake = Fake::new("").await;
        let ticket = fake.claim(5).await;
        cancel(&fake.svc, ticket.id).await.unwrap();
        let ids = drain_wake_ids(&fake.svc);
        assert!(ids.is_empty(), "cancel uses bare notify, not queue_wake");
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
        fake.forge.close();
        let pr_url = "https://github.com/me/app/pull/100";
        assert!(
            claim(&fake.svc, pr_url, opts(None, Some(AdoptMode::Takeover)))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn claiming_a_pr_without_mode_fails() {
        let fake = Fake::new("").await;
        fake.forge.add_pr(crate::forge::NewPullRequest {
            branch: "fix-bug".into(),
            base: "main".into(),
            title: "Fix a bug".into(),
            body: "Details".into(),
        });
        let pr_url = "https://github.com/me/app/pull/100";
        let err = claim(&fake.svc, pr_url, opts(None, None))
            .await
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("choose babysit or takeover"),
            "expected mode prompt, got: {msg}"
        );
    }

    #[tokio::test]
    async fn babysit_without_push_access_fails() {
        let fake = Fake::with_project("", "fork: bot/app\n").await;
        fake.forge.state().pushable_repos = vec!["bot/app".into()];
        fake.forge.add_pr(crate::forge::NewPullRequest {
            branch: "fix-bug".into(),
            base: "main".into(),
            title: "Fix a bug".into(),
            body: "Details".into(),
        });
        let pr_url = "https://github.com/me/app/pull/100";
        let err = claim(&fake.svc, pr_url, opts(None, Some(AdoptMode::Babysit)))
            .await
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("use takeover instead"),
            "expected push-access error, got: {msg}"
        );
    }

    /// A pull request whose branch is on the upstream itself (a maintainer's
    /// PR) in a fork-configured project (#367): babysit pushes to the upstream,
    /// where the head lives, when the bot can push there, and refuses it
    /// otherwise.
    #[tokio::test]
    async fn push_target_for_an_upstream_branch() {
        let fake = Fake::with_project("", "fork: bot/app\n").await;
        let project = fake.svc.settings.project("me/app").unwrap();
        let pr = crate::forge::PullRequest {
            number: 100,
            url: "https://example.com/pr/100".into(),
            open: true,
            merged: false,
            author: String::new(),
            head_sha: "abc".into(),
            head_ref: "feature".into(),
            head_repo: "me/app".into(),
            base_ref: String::new(),
            maintainer_can_modify: false,
            mergeable: None,
            updated_at: String::new(),
            review_comments: 0,
            requested_reviewers: Vec::new(),
            body: String::new(),
        };

        // The bot can push to the upstream: push the PR's branch there, and
        // store the upstream so `Job::target()` reads it as `fork: None`.
        fake.forge.state().pushable_repos = vec!["me/app".into()];
        let target = push_target(&fake.svc, project, &pr).await.unwrap();
        assert_eq!(target, Some(Some("me/app".into())));

        // The bot cannot push to the upstream: babysit is refused (takeover).
        fake.forge.state().pushable_repos = vec!["bot/app".into()];
        let target = push_target(&fake.svc, project, &pr).await.unwrap();
        assert_eq!(target, None);
    }

    #[tokio::test]
    async fn guidance_on_a_cancelled_ticket_reopens_it_without_the_guard() {
        let fake = Fake::new("").await;
        let ticket = fake.claim(5).await;
        fake.forge.add_pr(crate::forge::NewPullRequest {
            branch: "feat/5".into(),
            base: "main".into(),
            title: "Add it".into(),
            body: String::new(),
        });
        let mut cancelled = ticket.clone();
        cancelled.state = State::Cancelled;
        cancelled.work_on_pull(100);
        cancelled.addressing_feedback = vec!["line-7".into()];
        fake.svc.store.save(&mut cancelled).unwrap();
        let t = guide(&fake.svc, ticket.id, "take another look", "op")
            .await
            .unwrap();
        assert_eq!(t.state, State::AddressingReview);
        let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
        assert!(stored.addressing_feedback.is_empty());
    }

    /// A ticket in a review round is driven by its job: guidance must not
    /// save it (and bump its version under the job) to clear the guard.
    #[tokio::test]
    async fn guidance_during_a_review_round_leaves_the_guard_to_the_job() {
        let fake = Fake::new("").await;
        let ticket = fake.claim(5).await;
        let mut checking = ticket.clone();
        checking.state = State::Checking;
        checking.addressing_feedback = vec!["line-7".into()];
        fake.svc.store.save(&mut checking).unwrap();
        let before = fake.svc.store.get(ticket.id).unwrap().unwrap();
        guide(&fake.svc, ticket.id, "also rename it", "op")
            .await
            .unwrap();
        let after = fake.svc.store.get(ticket.id).unwrap().unwrap();
        assert_eq!(after.version, before.version);
        assert_eq!(after.addressing_feedback, ["line-7"]);
    }
}
