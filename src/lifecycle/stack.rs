//! Stacking a ticket on the tickets it depends on. One parent: the ticket's
//! branch starts from the parent's and its pull request targets it. Several:
//! the daemon builds an integration branch, the ticket's branch with `-base`
//! appended, from the project's base and each parent's branch merged in, in
//! the order of the dependencies, and stacks the ticket on that. The
//! integration branch is the daemon's alone: always rebuilt from scratch and
//! force-pushed, never merged into, since parents are rebased and
//! squash-merged. Two parents that conflict are merged in a temporary
//! worktree, by the agent the first time; Git remembers the resolution
//! (`git rerere`, set on the clone) and replays it at the next rebuilds.

use super::{Job, Phase, Services, blocked};
use crate::{
    contract::Status,
    forge::Target,
    settings::ProjectSettings,
    ticket::{BranchName, Goal, Integration, Kind, KindIn, Origin, StackConflict, Ticket},
    worktree::{Merged, Started},
};
use anyhow::Result;
use serde_json::json;
use std::{future::Future, path::Path, pin::Pin};

/// Who resolved a clash between two parents.
enum Resolver {
    /// Git, replaying a resolution it remembers.
    Memory,
    /// The agent, with its doubts when it did not report the merge `done`.
    Agent(Option<Doubt>),
}

/// What the agent reported on a merge it did not call `done`.
struct Doubt {
    status: Status,
    summary: String,
}

/// The merge turn's future, boxed.
type MergeTurn<'a> = Pin<Box<dyn Future<Output = Result<Option<Doubt>>> + Send + 'a>>;

/// What building the integration branch came to.
enum Build {
    /// The integration commit.
    Built(String),
    /// The parents, by their index, that conflict with each other; one index
    /// alone conflicts with the base.
    Conflict(Vec<usize>),
}

/// A parent, `at`, that does not merge onto `onto`, the commit built from the
/// base and the parents before it, because of the earlier parent `with`.
struct Clash {
    onto: String,
    at: usize,
    with: usize,
}

/// The unfinished ticket of the project that `dependency` names: the one for
/// that issue, or the one that has that pull request, since GitHub numbers both
/// together. Not one that only reviews the pull request, or puts a change on a
/// release branch, and not that of a failed build, whose number is a CI run's.
pub fn parent_ticket(
    svc: &Services,
    project: &ProjectSettings,
    kind: &Kind,
    dependency: u64,
) -> Result<Option<Ticket>> {
    let own = svc.store.open_ticket(&project.repo, kind, dependency)?;
    if own.is_some() || *kind != Kind::GitHub {
        return Ok(own);
    }
    let owners = svc.store.pull_owners(&project.repo, dependency, 0)?;
    let other = |t: &Ticket| matches!(t.goal(), Goal::Review | Goal::Backport);
    Ok(owners
        .into_iter()
        .find(|t| t.kind != Kind::Build && !other(t)))
}

/// Whether `ticket` takes over a pull request, and still has that one: it opens
/// its own later.
pub(super) fn is_taking_over(ticket: &Ticket) -> bool {
    let replaced = ticket.superseded_pr();
    replaced.is_some() && replaced == ticket.pr()
}

/// Whether `ticket` has the code of another branch than the project's base, such
/// as a release branch: its pull request goes there, or that of a ticket below
/// it in its stack does.
fn sits_elsewhere(svc: &Services, project: &ProjectSettings, ticket: &Ticket) -> Result<bool> {
    let mut seen = vec![ticket.id];
    let mut stack = vec![ticket.clone()];
    while let Some(below) = stack.pop() {
        if !below.is_stacked() {
            if below.base.is_some_and(|b| b != project.base_branch) {
                return Ok(true);
            }
            continue;
        }
        for (&number, branch) in below.stacked_on.iter().zip(below.parent_branches()) {
            let parent = svc.store.stack_parent(&below.repo, number, &branch)?;
            if let Some(parent) = parent.filter(|p| !seen.contains(&p.id)) {
                seen.push(parent.id);
                stack.push(parent);
            }
        }
    }
    Ok(false)
}

/// The branch of `parent` to stack on, once its pull request is open. None for
/// one that sits on another branch than the project's base (`sits_elsewhere`),
/// and for a babysat pull request whose branch is not one of the repository that
/// the project pushes to: its author's fork, or the upstream of a fork project.
pub(super) fn stack_branch(
    svc: &Services,
    project: &ProjectSettings,
    parent: &Ticket,
) -> Result<Option<String>> {
    if !parent.has_pr() || is_taking_over(parent) || sits_elsewhere(svc, project, parent)? {
        return Ok(None);
    }
    let Some(head) = &parent.head_ref else {
        return Ok(parent.branch.clone());
    };
    let on_repo = parent
        .push_to
        .as_ref()
        .is_none_or(|r| r.eq_ignore_ascii_case(&project.repo));
    Ok((on_repo && project.fork.is_none()).then(|| head.clone()))
}

/// The dependencies of `blocked_by` that are tickets of the project with a
/// pull request to stack on, as their ticket's number and branch, in order.
/// Dependencies are looked up with `kind`, the child's siblings
/// (`Kind::siblings`): the project's own kind of issue, or the fork's for a
/// fork issue, or as a pull request (`parent_ticket`). An issue whose pull
/// request is not a ticket's only lifts the wait (`waiting_for`).
pub(super) fn stackable_parents(
    svc: &Services,
    project: &ProjectSettings,
    kind: &Kind,
    blocked_by: &[u64],
) -> Result<Vec<(u64, String)>> {
    let mut parents: Vec<(u64, String)> = Vec::new();
    for &dependency in blocked_by {
        let Some(parent) = parent_ticket(svc, project, kind, dependency)? else {
            continue;
        };
        // An issue and its pull request can both be named.
        if parents.iter().any(|(n, _)| *n == parent.number) {
            continue;
        }
        if let Some(branch) = stack_branch(svc, project, &parent)? {
            parents.push((parent.number, branch));
        }
    }
    Ok(parents)
}

/// Whether `parents` are these very `numbers` on these `branches`, in order.
fn same_parents(numbers: &[u64], branches: &[String], parents: &[(u64, String)]) -> bool {
    parents.iter().map(|(n, _)| n).eq(numbers.iter()) && parents.iter().map(|(_, b)| b).eq(branches)
}

/// For a ticket on an integration branch: the parents its issue's
/// dependencies, `blocked_by`, now call for (`stackable_parents`, looked up
/// with the project's own kind of issue), when they differ from the parents
/// it has, in any order: reordering the dependencies alone rebuilds
/// nothing. Parents that merged are left out of the comparison:
/// `Job::drop_merged_parents` takes them out, with an event of its own.
/// None when nothing changed, or for any other ticket, which reads nothing.
/// None too when no parent would be left but a dependency still waits for
/// its pull request (`pending`): the parents stay until it has one, since a
/// ticket that left its integration branch never comes back to it. A
/// dependency that would make a cycle is never wanted (`without_cycles`).
/// Store reads only.
pub(super) fn parents_wanted(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    blocked_by: &[u64],
) -> Result<Option<Vec<(u64, String)>>> {
    if !ticket.on_integration() || !ticket.is_stacked() {
        return Ok(None);
    }
    let mut kept = Vec::new();
    for (number, branch) in ticket.stacked_on.iter().zip(ticket.parent_branches()) {
        if svc
            .store
            .merged_parent(&ticket.repo, *number, &branch)?
            .is_none()
        {
            kept.push((*number, branch));
        }
    }
    let report = ticket.dependencies() != Some(blocked_by);
    let kind = ticket.kind.siblings(project);
    let wanted = without_cycles(
        svc,
        ticket,
        stackable_parents(svc, project, &kind, blocked_by)?,
        report,
    )?;
    let (mut a, mut b) = (kept, wanted.clone());
    a.sort();
    b.sort();
    if a == b || (wanted.is_empty() && pending(svc, project, &kind, blocked_by)?) {
        return Ok(None);
    }
    Ok(Some(wanted))
}

/// `wanted` without the parents that would make a cycle: the ticket itself,
/// which an issue that names its own number finds, and any parent whose
/// stack reaches it. On such a parent each branch would lack the other's
/// new tip after every rebuild, and both would republish without end.
/// `report` logs what is left out, once per change of the issue's list.
fn without_cycles(
    svc: &Services,
    ticket: &Ticket,
    wanted: Vec<(u64, String)>,
    report: bool,
) -> Result<Vec<(u64, String)>> {
    let mut kept = Vec::new();
    for (number, branch) in wanted {
        if !reaches(svc, &ticket.repo, (number, &branch), ticket.id)? {
            kept.push((number, branch));
        } else if report {
            crate::scheduler::log(&format!(
                "{}: #{number} is left out of its parents: it is this ticket, or stacked on it",
                ticket.reference()
            ));
        }
    }
    Ok(kept)
}

/// Whether the ticket `id` is the parent `number` on `branch`, or one that
/// parent's stack sits on, walked through `stacked_on` as `sits_elsewhere`
/// does.
fn reaches(svc: &Services, repo: &str, (number, branch): (u64, &str), id: i64) -> Result<bool> {
    let mut seen = Vec::new();
    let mut stack = vec![(number, branch.to_owned())];
    while let Some((number, branch)) = stack.pop() {
        let Some(below) = svc.store.stack_parent(repo, number, &branch)? else {
            continue;
        };
        if below.id == id {
            return Ok(true);
        }
        if !seen.contains(&below.id) {
            seen.push(below.id);
            stack.extend(
                below
                    .stacked_on
                    .iter()
                    .copied()
                    .zip(below.parent_branches()),
            );
        }
    }
    Ok(false)
}

/// Whether one of `blocked_by`, issues of `kind`, waits for its pull request
/// (`waits_for_pull`).
fn pending(
    svc: &Services,
    project: &ProjectSettings,
    kind: &Kind,
    blocked_by: &[u64],
) -> Result<bool> {
    for &dependency in blocked_by {
        if waits_for_pull(svc, project, kind, dependency)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `dependency` waits for its pull request: its ticket, found by its
/// issue or its pull request as `parent_ticket` does, is open without one,
/// or it has no ticket yet and none that merged or was cancelled. In a
/// GitHub project, a number that a ticket had as its pull request names one,
/// so it never waits for one. `dependency` is an issue of `kind`: a fork
/// issue's dependencies are fork issues.
fn waits_for_pull(
    svc: &Services,
    project: &ProjectSettings,
    kind: &Kind,
    dependency: u64,
) -> Result<bool> {
    if let Some(ticket) = parent_ticket(svc, project, kind, dependency)? {
        return Ok(!ticket.has_pr());
    }
    let repo = &project.repo;
    if svc.store.was_done(repo, kind, dependency)?
        || svc.store.was_cancelled(repo, kind, dependency)?
    {
        return Ok(false);
    }
    Ok(*kind != Kind::GitHub || !svc.store.had_pull(repo, dependency)?)
}

/// The numbers in `a` that are not in `b`.
fn missing(a: &[u64], b: &[u64]) -> Vec<u64> {
    a.iter().filter(|n| !b.contains(n)).copied().collect()
}

/// The repository the ticket's branches, and so its parents' and its
/// integration branch, are pushed to: the project's push repository. Not for
/// an adopted pull request (`fetch_parent`), which never has an integration
/// branch.
fn project_target(project: &ProjectSettings) -> Target {
    Target {
        upstream: project.repo.clone(),
        fork: project.fork.clone(),
    }
}

/// Fetch the branch of a parent of the stacked `ticket` and give back the ref
/// to read it by. The base of an adopted pull request is a branch of the
/// upstream itself; that of the others is one the daemon pushed. Not from the
/// shared clone's `origin`, which a babysit may point at a contributor's
/// repository.
pub(super) async fn fetch_parent(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    branch: &str,
) -> Result<String> {
    if ticket.origin == Origin::Adopted {
        svc.workspace.fetch_base(&project.repo, branch).await
    } else {
        let target = project_target(project);
        svc.workspace.fetch_ref(&target, branch).await
    }
}

/// Fetch each of `branches` from the push repository and return their tips
/// as commit ids, in order.
async fn fetch_tips(svc: &Services, target: &Target, branches: &[String]) -> Result<Vec<String>> {
    let mirror = svc.workspace.mirror(&target.upstream);
    let mut tips = Vec::with_capacity(branches.len());
    for branch in branches {
        let tracking = svc.workspace.fetch_ref(target, branch).await?;
        tips.push(svc.workspace.resolve(&mirror, &tracking).await?);
    }
    Ok(tips)
}

/// Whether a ticket that waits because its parents conflict should go on
/// waiting: its parents are the same, and none of their branches moved since
/// the merge failed. Git only, no forge call. A failed fetch reads as moved,
/// so that the ticket tries again and says what went wrong.
pub async fn stack_conflict_holds(
    svc: &Services,
    project: &ProjectSettings,
    ticket: &Ticket,
    blocked_by: &[u64],
) -> Result<bool> {
    let Some(conflict) = &ticket.stack_conflict else {
        return Ok(false);
    };
    let kind = ticket.kind.siblings(project);
    let parents = stackable_parents(svc, project, &kind, blocked_by)?;
    if !same_parents(&ticket.stacked_on, &ticket.stacked_branches, &parents) {
        return Ok(false);
    }
    let target = project_target(project);
    match fetch_tips(svc, &target, &ticket.stacked_branches).await {
        Ok(tips) => Ok(tips == conflict.tips),
        Err(e) => {
            crate::scheduler::log(&format!(
                "{}: cannot fetch the parents' branches: {e:#}",
                ticket.reference()
            ));
            Ok(false)
        }
    }
}

/// How a person reads a conflict between parents, or with the base.
fn conflict_text(project: &ProjectSettings, conflict: &StackConflict) -> String {
    let name = |n: &u64| project.issue_name(*n);
    match conflict.parents.as_slice() {
        [a, b] => format!(
            "the pull requests for {} and {}, which this issue depends on, conflict with each other",
            name(a),
            name(b)
        ),
        [a] => format!(
            "the pull request for {}, which this issue depends on, conflicts with {}",
            name(a),
            project.base_branch
        ),
        _ => "the pull requests this issue depends on conflict with each other".to_owned(),
    }
}

impl Job<'_> {
    /// Stack the ticket on `parents`: on the one parent's branch, or on an
    /// integration branch built from several, whose parents then follow the
    /// issue's dependencies, `blocked_by`, as they change (see
    /// `follow_dependencies`). When the parents conflict and the agent's
    /// merge does not resolve it (`merge_all`), the reason the ticket waits;
    /// it is tried again once one of them moves.
    pub(super) async fn stack_on(
        &mut self,
        parents: Vec<(u64, String)>,
        blocked_by: &[u64],
    ) -> Result<Option<String>> {
        let several = parents.len() > 1;
        (self.ticket.stacked_on, self.ticket.stacked_branches) = parents.into_iter().unzip();
        if !several {
            self.ticket.base = self.ticket.stacked_branches.first().cloned();
            return Ok(None);
        }
        self.ticket.follow(blocked_by);
        self.ticket.base = self.ticket.integration_branch();
        self.ensure_fork().await?;
        self.svc.workspace.sync(&self.target()).await?;
        let tips = fetch_tips(self.svc, &self.target(), &self.ticket.stacked_branches).await?;
        let Some(conflict) = self.build_integration(tips).await? else {
            return Ok(None);
        };
        let reason = format!(
            "waiting: {}; it starts again once one of them changes",
            conflict_text(self.project, &conflict)
        );
        self.record_conflict(conflict);
        Ok(Some(reason))
    }

    /// Merge the parents' `tips` onto the project's base and force-push the
    /// result to the integration branch. None when it was built; the
    /// conflicting parents otherwise, with nothing pushed.
    async fn build_integration(&mut self, tips: Vec<String>) -> Result<Option<StackConflict>> {
        let target = self.target();
        let branches = self.ticket.stacked_branches.iter().cloned();
        let pairs: Vec<(String, String)> = branches.zip(tips.iter().cloned()).collect();
        match self.merge_all(&target, &pairs).await? {
            Build::Built(tip) => {
                let branch = self.integration_branch()?;
                self.svc
                    .workspace
                    .push_integration(&target, &tip, &branch)
                    .await?;
                let parents = self.ticket.stacked_on.clone();
                self.ticket.integration = Some(Box::new(Integration {
                    tip,
                    parents,
                    failures: 0,
                }));
                self.ticket.stack_conflict = None;
                Ok(None)
            }
            Build::Conflict(indexes) => {
                let on = &self.ticket.stacked_on;
                let parents = indexes.iter().filter_map(|&i| on.get(i).copied()).collect();
                Ok(Some(StackConflict { parents, tips }))
            }
        }
    }

    /// Merge `pairs` (each parent's branch and tip) onto the project's base.
    /// Those that merge cleanly are merged in the clone; a parent that
    /// conflicts with an earlier one is merged in a temporary worktree, where
    /// Git replays the resolutions it remembers and the agent resolves what
    /// is left (`resolve_clash`). A parent that conflicts with the base alone
    /// is for its own ticket to rebase: no turn is spent on it.
    async fn merge_all(&mut self, target: &Target, pairs: &[(String, String)]) -> Result<Build> {
        let base = format!("upstream/{}", self.project.base_branch);
        let (mut built, mut from) = (base.clone(), 0);
        loop {
            let merged = self
                .svc
                .workspace
                .merge_from(target, &base, pairs, (&built, from));
            match merged.await? {
                Merged::Built(tip) => return Ok(Build::Built(tip)),
                Merged::Base(k) => return Ok(Build::Conflict(vec![k])),
                Merged::Clash { at, with, onto } => {
                    let clash = Clash { onto, at, with };
                    let Some(commit) = self.resolve_clash(target, pairs, &clash).await? else {
                        return Ok(Build::Conflict(vec![with, at]));
                    };
                    (built, from) = (commit, at + 1);
                }
            }
        }
    }

    /// Merge the parent of `clash` in a temporary worktree, and give back the
    /// merge commit, or `None` when it was left unresolved. The worktree is
    /// removed whatever the outcome.
    async fn resolve_clash(
        &mut self,
        target: &Target,
        pairs: &[(String, String)],
        clash: &Clash,
    ) -> Result<Option<String>> {
        let svc = self.svc;
        let dir = merge_dir(svc, &self.ticket);
        let merged = self.merge_in(target, &dir, pairs, clash).await;
        if let Err(e) = svc.workspace.remove(&target.upstream, &dir).await {
            // Safe to go on: the next merge replaces what is left there.
            self.log(&format!(
                "cannot remove the merge worktree {}: {e:#}",
                dir.display()
            ));
        }
        merged
    }

    /// Start the merge of `clash` in `dir`; when Git leaves conflicts, one
    /// agent turn of its own resolves them there. The merge counts only when
    /// it is finished and is a merge of the two expected commits.
    async fn merge_in(
        &mut self,
        target: &Target,
        dir: &Path,
        pairs: &[(String, String)],
        clash: &Clash,
    ) -> Result<Option<String>> {
        let ws = &self.svc.workspace;
        let (branch, parent) = &pairs[clash.at];
        let files = ws.conflicting_files(target, &clash.onto, parent).await?;
        let started = ws.start_merge(target, dir, &clash.onto, (branch, parent));
        if let Started::Committed(commit) = started.await? {
            self.parents_merged(clash, &files, Resolver::Memory)?;
            return Ok(Some(commit));
        }
        let (doubt, stopped) = self.run_merge_turn(dir, pairs, clash).await?;
        let finished = ws.finished_merge(dir, &clash.onto, (branch, parent), &files);
        let Some(commit) = finished.await? else {
            self.log(&format!(
                "the agent did not finish the merge of {branch}: it is left unresolved"
            ));
            if let Some(reason) = stopped {
                self.log(&format!("the merge turn stopped: {reason}"));
                self.note_event("MERGE_TURN_FAILED", &json!({ "reason": reason }));
            }
            return Ok(None);
        };
        self.parents_merged(clash, &files, Resolver::Agent(doubt))?;
        Ok(Some(commit))
    }

    /// Run the merge turn of `clash` in `dir`: the agent's doubts when it
    /// reported anything but `done`, or why the turn stopped. A turn the
    /// agent did not finish, that ran out of time or wrote no result, leaves
    /// the merge unresolved instead of blocking the ticket: the conflict is
    /// recorded as when the agent stops early, and a published ticket stays
    /// in review, unless the agent committed the merge before it stopped.
    /// Other errors (a cancel, a signed-out agent, a crash the scheduler
    /// retries) go on up.
    async fn run_merge_turn(
        &mut self,
        dir: &Path,
        pairs: &[(String, String)],
        clash: &Clash,
    ) -> Result<(Option<Doubt>, Option<String>)> {
        // Before the turn, and outside the handling of its stops: a refusal
        // (an account this project may not use, an `attribution` login that
        // does not exist, remotes that cannot be set) blocks the ticket as
        // any turn's does; it is no conflict. The merge runs on the agent
        // that implements the ticket, worked out once so that the check and
        // the turn agree.
        let agent = self.phase_agent(Phase::Implement)?;
        Box::pin(self.can_turn_in(dir, &agent)).await?;
        // Boxed as `dyn`: the turn's future nests deep under the job's, and
        // checking that the whole job is `Send` would otherwise go past the
        // compiler's recursion limit.
        let turn: MergeTurn<'_> = Box::pin(self.merge_turn(dir, &agent, pairs, clash));
        match turn.await {
            Ok(doubt) => Ok((doubt, None)),
            Err(e) => match e.downcast::<super::Blocked>() {
                Ok(why) => Ok((None, Some(why.0))),
                Err(e) => Err(e),
            },
        }
    }

    /// The agent's turn on a merge of two parents that Git could not resolve
    /// from memory: a session of its own of `agent`, the ticket's implement
    /// agent, in the temporary worktree `dir`. The prompt names branches and
    /// issues only, no text of theirs. Gives back the agent's report when it
    /// is not `done`: its doubts about the merge, which go on the timeline
    /// with it.
    async fn merge_turn(
        &mut self,
        dir: &Path,
        agent: &str,
        pairs: &[(String, String)],
        clash: &Clash,
    ) -> Result<Option<Doubt>> {
        let (ours, theirs) = (&pairs[clash.with].0, &pairs[clash.at].0);
        self.log(&format!(
            "{theirs} conflicts with {ours}: the agent merges them"
        ));
        let prompt = self.merge_prompt(ours, theirs, clash);
        let report = self.turn_in(dir.to_path_buf(), agent, &prompt).await?;
        if report.status == Status::Done {
            return Ok(None);
        }
        self.log(&format!(
            "the agent reported {:?} on the merge: {}",
            report.status, report.summary
        ));
        Ok(Some(Doubt {
            status: report.status,
            summary: report.summary,
        }))
    }

    /// The prompt of the merge turn: branch names and issue numbers only.
    fn merge_prompt(&self, ours: &str, theirs: &str, clash: &Clash) -> String {
        let name = |i: usize| {
            self.ticket
                .stacked_on
                .get(i)
                .map_or_else(String::new, |n| self.project.issue_name(*n))
        };
        let filled = [
            ("issue", self.issue_name()),
            ("repo", self.project.repo.clone()),
            ("base", self.project.base_branch.clone()),
            ("ours", ours.to_owned()),
            ("ours_issue", name(clash.with)),
            ("theirs", theirs.to_owned()),
            ("theirs_issue", name(clash.at)),
        ];
        let vars: Vec<(&str, &str)> = filled.iter().map(|(k, v)| (*k, v.as_str())).collect();
        self.svc.prompts.render("merge_parents", &vars)
    }

    /// Record that the parents of `clash` were merged, and how: `memory`
    /// when Git replayed resolutions it had recorded, `agent` otherwise.
    fn parents_merged(&self, clash: &Clash, files: &[String], by: Resolver) -> Result<()> {
        let on = &self.ticket.stacked_on;
        let parents: Vec<u64> = [clash.with, clash.at]
            .iter()
            .filter_map(|&i| on.get(i).copied())
            .collect();
        let (name, doubt) = match by {
            Resolver::Memory => ("memory", None),
            Resolver::Agent(doubt) => ("agent", doubt),
        };
        self.log(&format!(
            "merged the conflicting parents {parents:?}, resolved by {name}"
        ));
        let mut payload = json!({ "parents": parents, "files": files, "by": name });
        if let Some(doubt) = doubt {
            payload["status"] = json!(doubt.status);
            payload["summary"] = json!(doubt.summary);
        }
        self.event("PARENTS_MERGED", &payload)
    }

    fn integration_branch(&self) -> Result<String> {
        self.ticket
            .integration_branch()
            .ok_or_else(|| anyhow::anyhow!("ticket has no branch"))
    }

    /// Remember the conflict, with an event naming the parents and their tips.
    fn record_conflict(&mut self, conflict: StackConflict) {
        let text = conflict_text(self.project, &conflict);
        self.log(&text);
        self.note_event(
            "STACK_CONFLICT",
            &json!({ "parents": conflict.parents, "tips": conflict.tips, "reason": text }),
        );
        self.ticket.stack_conflict = Some(Box::new(conflict));
    }

    /// Before a ticket on an integration branch is freshened: rebuild the
    /// branch when a parent moved or merged since it was built, and keep its
    /// old tip as the fork point, so the `--onto` rebase replays only the
    /// ticket's own commits. Parents that conflict with each other get a
    /// merge turn of the agent (`merge_all`); when they are left unresolved,
    /// or one conflicts with the base, the branch stays where it is and the
    /// conflict is recorded, and the rebuild is not tried again until one of
    /// them moves.
    pub(super) async fn refresh_integration(&mut self) -> Result<()> {
        if !self.ticket.on_integration() || !self.ticket.is_stacked() {
            return Ok(());
        }
        let target = self.target();
        self.svc.workspace.sync(&target).await?;
        let tips = fetch_tips(self.svc, &target, &self.ticket.stacked_branches).await?;
        if !self.integration_stale(&tips).await? || self.same_conflict(&tips) {
            return Ok(());
        }
        let worktree = self.worktree()?;
        let old = self.ticket.integration.as_ref().map(|i| i.tip.clone());
        let fork = match old {
            Some(old) if self.svc.workspace.contains(&worktree, &old).await? => Some(old),
            _ => None,
        };
        match self.build_integration(tips).await? {
            None => self.rebuilt(fork)?,
            Some(conflict) => self.record_conflict(conflict),
        }
        self.save()
    }

    /// The integration branch was rebuilt: the branch is to be rebased
    /// `--onto` its new tip from `fork`, the old one.
    fn rebuilt(&mut self, fork: Option<String>) -> Result<()> {
        if fork.is_some() {
            self.ticket.fork_point = fork;
        }
        let integration = self.ticket.integration.clone().unwrap_or_default();
        self.log(&format!(
            "rebuilt the integration branch at {}",
            integration.tip
        ));
        self.event(
            "INTEGRATION_REBUILT",
            &json!({ "tip": integration.tip, "parents": integration.parents }),
        )
    }

    /// Whether the conflict recorded last is for these very parent tips.
    fn same_conflict(&self, tips: &[String]) -> bool {
        self.ticket
            .stack_conflict
            .as_ref()
            .is_some_and(|c| c.tips == tips)
    }

    /// Whether the integration branch must be rebuilt: it was built from
    /// other parents (one merged since), a parent's tip is not in it, or it
    /// is gone from the push repository or from the clone.
    async fn integration_stale(&self, tips: &[String]) -> Result<bool> {
        let Some(integration) = &self.ticket.integration else {
            return Ok(true);
        };
        if integration.parents != self.ticket.stacked_on {
            return Ok(true);
        }
        let ws = &self.svc.workspace;
        let mirror = ws.mirror(&self.project.repo);
        // A clone made again since the last build does not have the old
        // integration commit: rebuild rather than compare with nothing.
        if !ws.has_commit(&mirror, &integration.tip).await? {
            return Ok(true);
        }
        for tip in tips {
            if !ws.is_ancestor(&mirror, tip, &integration.tip).await? {
                return Ok(true);
            }
        }
        let branch = self.integration_branch()?;
        match ws.fetch_ref(&self.target(), &branch).await {
            Ok(_) => Ok(false),
            Err(e) => {
                // Rebuilding is safe whatever the cause: the branch is the
                // daemon's alone and is always force-pushed from scratch.
                self.log(&format!("cannot fetch {branch}, rebuilding it: {e:#}"));
                Ok(true)
            }
        }
    }

    /// Make the ticket's parents those its issue's dependencies, as last
    /// read (`Ticket::dependencies`), call for: a dependency added since,
    /// with a pull request to stack on, joins; one removed from the issue,
    /// or whose ticket was cancelled, leaves. Run after the merged parents
    /// were dropped. A shorter, longer or other list makes
    /// `refresh_integration` rebuild the integration branch from the base
    /// and the new list, with the old tip as the fork point; a conflict it
    /// recorded for the old list is cleared, so the new one is tried. With
    /// no parent left, the ticket retargets onto the project's base. Store
    /// reads only, and an event naming the parents added and removed.
    pub(super) async fn follow_dependencies(&mut self) -> Result<()> {
        let Some(wanted) = self.dependency_change()? else {
            return Ok(());
        };
        if wanted.is_empty() {
            return self.retarget_to_base(&[], "its dependencies left").await;
        }
        (self.ticket.stacked_on, self.ticket.stacked_branches) = wanted.into_iter().unzip();
        self.ticket.stack_conflict = None;
        self.save()
    }

    /// The parents the stored dependencies call for when they differ from
    /// the ticket's, with a `PARENTS_CHANGED` event; None otherwise.
    fn dependency_change(&self) -> Result<Option<Vec<(u64, String)>>> {
        let Some(dependencies) = self.ticket.dependencies() else {
            return Ok(None);
        };
        let Some(wanted) = parents_wanted(self.svc, self.project, &self.ticket, dependencies)?
        else {
            return Ok(None);
        };
        let numbers: Vec<u64> = wanted.iter().map(|(n, _)| *n).collect();
        let added = missing(&numbers, &self.ticket.stacked_on);
        let removed = missing(&self.ticket.stacked_on, &numbers);
        self.log(&format!(
            "the issue's dependencies changed: parents {numbers:?} (added {added:?}, removed {removed:?})"
        ));
        self.event(
            "PARENTS_CHANGED",
            &json!({ "added": added, "removed": removed, "parents": numbers }),
        )?;
        Ok(Some(wanted))
    }

    /// Build the integration branch again before the worktree is made from
    /// it, for a ticket that comes back from a terminal state (guidance, a
    /// retry): the branch was deleted when the ticket ended, or is gone for
    /// another reason. Parents that merged meanwhile leave the list, and it
    /// follows the dependencies the issue had when last read; with none left
    /// the ticket goes on from the project's base. Parents that conflict get
    /// a merge turn (`merge_all`); a conflict left unresolved blocks the
    /// ticket, since a worktree cannot be made without its base.
    pub(super) async fn restore_integration(&mut self) -> Result<()> {
        // The branch the ticket's commits sit on, still in its local branch:
        // the fork point for the `--onto` rebase onto the new base, when no
        // other is in force.
        if self.ticket.fork_point.is_none() {
            self.ticket.fork_point = self.ticket.integration.as_ref().map(|i| i.tip.clone());
        }
        let merged = self.restore_parents()?;
        if !self.ticket.is_stacked() {
            let because = if merged.is_empty() {
                "its dependencies left".to_owned()
            } else {
                format!("{} merged", super::history::names(&merged))
            };
            return self.unstack_onto_base(&because).await;
        }
        self.ensure_fork().await?;
        let target = self.target();
        self.svc.workspace.sync(&target).await?;
        let tips = fetch_tips(self.svc, &target, &self.ticket.stacked_branches).await?;
        if let Some(conflict) = self.build_integration(tips).await? {
            let text = conflict_text(self.project, &conflict);
            self.record_conflict(conflict);
            self.save()?;
            return Err(blocked(format!(
                "cannot build the integration branch again: {text}"
            )));
        }
        self.rebuilt(None)?;
        self.save()
    }

    /// The parents of a ticket coming back from a terminal state: those that
    /// did not merge, as the dependencies last read call for. Gives back the
    /// parents that merged.
    fn restore_parents(&mut self) -> Result<Vec<u64>> {
        let split = self.merged_parents()?;
        (self.ticket.stacked_on, self.ticket.stacked_branches) = (split.numbers, split.branches);
        if self.ticket.is_stacked()
            && let Some(wanted) = self.dependency_change()?
        {
            (self.ticket.stacked_on, self.ticket.stacked_branches) = wanted.into_iter().unzip();
        }
        Ok(split.merged)
    }

    /// Every parent of a ticket without a worktree merged or left, as
    /// `because` says: it goes on from the project's base, from the fork
    /// point it kept, and its pull request moves there too.
    async fn unstack_onto_base(&mut self, because: &str) -> Result<()> {
        let base = self.project.base_branch.clone();
        let old = self.ticket.base.replace(base.clone());
        self.ticket.unstack();
        self.ticket.rebase_turns = 0;
        // A give-up on a parent says nothing about the base.
        self.ticket.rebase_given_up_at = None;
        self.ticket.retarget_pending = self.pending_retarget(old.clone());
        self.log(&format!("{because}: retargeted to {base}"));
        self.event(
            "RETARGETED",
            &json!({ "from": old, "to": base, "because": because }),
        )?;
        self.save()?;
        self.retarget_pr(&base).await
    }

    /// The pull request still has `old` as its base on the forge until the
    /// retarget goes through (`Ticket::retarget_pending`), so that branch
    /// stays on the remote. None when there is no pull request to move: none
    /// yet, only the one a takeover replaces, in a fork project one that
    /// targets the base already, as all but an adopted one do, or one opened
    /// on the project's base (`PrTarget::Base`).
    pub(super) fn pending_retarget(&self, old: Option<String>) -> Option<Box<BranchName>> {
        let t = &self.ticket;
        let own = t.has_pr() && t.pr() != t.superseded_pr();
        // A fork project's pull requests target the base branch already,
        // except one inside the fork, which targets its parent's branch there.
        let on_parent =
            (self.project.fork.is_none() || t.origin == Origin::Adopted || self.pr_in_fork())
                && !t.pr_on_base();
        old.filter(|_| own && on_parent).map(BranchName::boxed)
    }

    /// The forge refused to retarget the pull request when the last parent
    /// merged, so the integration branch had to stay: try again while the
    /// retarget is pending (`poll_review` does too), and delete the branch
    /// once the pull request no longer targets it. One forge call per
    /// publish, and only while it is pending.
    pub(super) async fn finish_retarget(&mut self) -> Result<()> {
        if self.ticket.is_stacked() || self.ticket.integration.is_none() {
            return Ok(());
        }
        let base = self.project.base_branch.clone();
        self.retarget_pr(&base).await?;
        if self.ticket.retarget_pending.is_some() {
            return Ok(());
        }
        let branch = self.integration_branch()?;
        if self.delete_integration(&branch).await {
            self.ticket.integration = None;
            self.save()?;
        }
        Ok(())
    }

    /// Delete the integration branch on the push repository; false, logged,
    /// when it could not be, so that the caller keeps `integration` and the
    /// ticket's end tries again.
    pub(super) async fn delete_integration(&self, branch: &str) -> bool {
        match self
            .svc
            .workspace
            .delete_remote_branch(&self.target(), branch)
            .await
        {
            Ok(()) => true,
            Err(e) => {
                self.log(&format!(
                    "cannot delete the integration branch {branch}: {e:#}"
                ));
                false
            }
        }
    }
}

/// Delete the integration branch of a ticket cancelled with its pull request
/// left open, unless that pull request targets it: deleting a pull request's
/// base makes GitHub close it, and cancelling leaves it open on purpose, as
/// `Store::branch_in_use` keeps a cancelled ticket's parent branch. A fork
/// project's pull request targets the base branch, so its integration
/// branch, in the fork, always goes. True when the ticket changed.
pub async fn drop_unused_integration(svc: &Services, ticket: &mut Ticket) -> bool {
    drop_merge_dir(svc, ticket).await;
    let in_fork = svc
        .settings
        .project(&ticket.repo)
        .is_some_and(|p| p.fork.is_some());
    if ticket.has_pr() && !in_fork && ticket.on_integration() {
        return false;
    }
    drop_integration(svc, ticket).await
}

/// How many times deleting an ended ticket's integration branch is tried in
/// all, the first at the ticket's end and the rest one per poll, before the
/// branch is left.
pub const MAX_DELETE_ATTEMPTS: u8 = 3;

/// Where the temporary worktree of `ticket`'s merges of its parents goes. It
/// is named after the ticket, not its branch: a new ticket's branch is not
/// saved before the merge turn, and a daemon stopped during that turn must
/// still find the worktree when the ticket is dropped.
pub(super) fn merge_dir(svc: &Services, ticket: &Ticket) -> std::path::PathBuf {
    let name = format!("ticket-{}", ticket.id);
    svc.workspace.merge_dir(&ticket.repo, &name)
}

/// Remove the temporary worktree a merge of the ticket's parents left, as a
/// daemon stopped during the merge turn does: nothing else would, since the
/// sweep only lists the tickets' worktrees. Best-effort and logged.
async fn drop_merge_dir(svc: &Services, ticket: &Ticket) {
    let dir = merge_dir(svc, ticket);
    if !dir.exists() {
        return;
    }
    if let Err(e) = svc.workspace.remove(&ticket.repo, &dir).await {
        crate::scheduler::log(&format!(
            "{}: cannot remove the merge worktree {}: {e:#}",
            ticket.reference(),
            dir.display()
        ));
    }
}

/// Delete the integration branch of a ticket whose work is over, if the
/// daemon pushed one (`Ticket::integration`), and any merge worktree it
/// left. True when the ticket changed, for the caller to save. Once
/// deleted, `integration` is cleared and its tip kept as the fork point, so
/// that a ticket reopened later builds the branch again and rebases only its
/// own commits onto it. A failure is logged and
/// counted (`Integration::failures`), for [`delete_owed_integrations`] to try
/// again. A plain git push, no forge call. Never rebuilds or pushes the
/// ticket's own branch.
pub async fn drop_integration(svc: &Services, ticket: &mut Ticket) -> bool {
    drop_merge_dir(svc, ticket).await;
    let Some(integration) = ticket.integration.clone() else {
        return false;
    };
    let (Some(project), Some(branch)) = (
        svc.settings.project(&ticket.repo),
        ticket.integration_branch(),
    ) else {
        return false;
    };
    let target = project_target(project);
    if let Err(e) = svc.workspace.delete_remote_branch(&target, &branch).await {
        count_failure(ticket, &branch, &e);
        return true;
    }
    ticket.integration = None;
    if ticket.on_integration() && ticket.fork_point.is_none() {
        ticket.fork_point = Some(integration.tip);
    }
    true
}

/// Log a failed delete of `branch` and count it on the ticket's integration.
fn count_failure(ticket: &mut Ticket, branch: &str, e: &anyhow::Error) {
    let reference = ticket.reference();
    let Some(integration) = ticket.integration.as_mut() else {
        return;
    };
    integration.failures = integration.failures.saturating_add(1);
    let then = if integration.failures < MAX_DELETE_ATTEMPTS {
        "will retry"
    } else {
        "giving up"
    };
    crate::scheduler::log(&format!(
        "{reference}: cannot delete the integration branch {branch} ({then}): {e:#}"
    ));
}

/// Try again to delete the integration branches that ended tickets could not
/// delete, up to [`MAX_DELETE_ATTEMPTS`] in all. Run on every poll: it reads
/// the store, and runs one git push per such branch, no forge call. Tickets
/// with a job running are left to it.
pub async fn delete_owed_integrations(svc: &Services, running: &[i64]) -> Result<()> {
    for mut ticket in svc.store.integrations_to_delete()? {
        let given_up = ticket
            .integration
            .as_ref()
            .is_some_and(|i| i.failures >= MAX_DELETE_ATTEMPTS);
        if given_up || running.contains(&ticket.id) {
            continue;
        }
        if drop_integration(svc, &mut ticket).await {
            // One ticket that cannot be saved (it changed since it was read)
            // must not stop the others: it is tried on the next poll.
            crate::scheduler::log_err(
                svc.store.save(&mut ticket),
                &format!("{}: cannot save the ticket", ticket.reference()),
            );
        }
    }
    Ok(())
}
