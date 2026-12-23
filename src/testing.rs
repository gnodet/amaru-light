//! Test doubles shared by the lifecycle and scheduler tests: an in-memory
//! forge, a scripted agent CLI and local git remotes.

use crate::{
    db::Store,
    forge::{
        CiRun, CiStatus, Feedback, Forge, ForkError, Issue, IssueComment, NewPullRequest,
        NewReview, NotAnIssue, Pull, PullRequest, Reaction, RefKind, Refused, Repository,
        ResolvedRef, Rights, Selector, Submitted, Target, TicketSource, Verdict, body_closes,
        pr_addresses,
    },
    lifecycle::Services,
    process,
    prompts::Prompts,
    settings::Settings,
    ticket::{IssueRef, Origin, Ticket},
    worktree::Workspace,
};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

/// Answers like Claude Code and acts on the kind of prompt it receives.
const AGENT: &str = r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1 $2" = "auth status" ]; then
  if [ -f "$dir/signed-out" ] || [ -f "$dir/signed-out-${FAKE_AGENT:-claude}" ]; then echo "Not logged in"; exit 1; fi
  echo "Logged in"; exit 0
fi
prompt=$(cat)
n=$(( $(ls "$dir"/prompt-* 2>/dev/null | wc -l) ))
printf '%s' "$prompt" > "$dir/prompt-$n"
echo "${FAKE_AGENT:-claude} $*" > "$dir/args-$n"
printf '%s' "${CLAUDE_CONFIG_DIR:-}" > "$dir/config-$n"
if [ -f .amaru/mcp.json ]; then cp .amaru/mcp.json "$dir/mcp-$n"; fi
if [ -f "$dir/sign-out-now" ]; then
  rm "$dir/sign-out-now"; touch "$dir/signed-out"
  echo "Not logged in" >&2; exit 1
fi
if [ -f "$dir/stall" ]; then
  rm "$dir/stall"
  echo '{"type":"system","subtype":"init","session_id":"sess-1"}'
  sleep 30
fi
# Runs a tool and then hangs, on the prompt that has `hang-on`: once.
if [ -f "$dir/hang-on" ] && printf '%s' "$prompt" | grep -qF -- "$(cat "$dir/hang-on")"; then
  rm "$dir/hang-on"
  echo '{"type":"system","subtype":"init","session_id":"sess-hung"}'
  echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"make"}}]}}'
  sleep 30
fi
while [ -f "$dir/hold" ]; do sleep 0.1; done
if [ -f "$dir/lose-session" ]; then case "$*" in *"--resume "*)
  rm "$dir/lose-session"; echo "No conversation found with session ID" >&2; exit 1 ;; esac; fi
# Out of usage on the default sign-in: `limit-for` holds the seconds the limit
# lasts from the first turn that meets it (whose prompt has `limit-on`), and
# `limit` when it ends. A refused turn opens a session of its own and does no
# work; with `limit-midway` the first one worked in its session before.
if [ -f "$dir/limit-for" ] && printf '%s' "$prompt" | grep -qF -- "$(cat "$dir/limit-on")"; then
  echo $(( $(date +%s) + $(cat "$dir/limit-for") )) > "$dir/limit"; rm "$dir/limit-for"
fi
if [ -f "$dir/limit" ] && [ -z "${CLAUDE_CONFIG_DIR:-}" ] && [ "$(date +%s)" -lt "$(cat "$dir/limit")" ]; then
  s=sess-refused
  if [ -f "$dir/limit-midway" ]; then rm "$dir/limit-midway"; s=sess-1; fi
  echo "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"$s\"}"
  if [ $s = sess-1 ]; then echo '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"ls"}}]}}'; fi
  if [ ! -f "$dir/limit-untold" ]; then echo "{\"type\":\"rate_limit_event\",\"rate_limit_info\":{\"status\":\"rejected\",\"resetsAt\":$(cat "$dir/limit")}}"; fi
  echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"result\":\"You've hit your limit\",\"session_id\":\"$s\"}"; exit 1
fi
if [ -f "$dir/fail" ]; then
  echo '{"type":"result","is_error":true,"result":"API overloaded","session_id":"sess-1"}'; exit 2
fi
c() { git -c user.name=agent -c user.email=agent@example.com "$@"; }
# Which diff trigger (if any) a review test asked the implement turn to make.
which_diff() { for k in docs migrate spread; do [ -f "$dir/diff-$k" ] && { echo "$k"; return; }; done; }
# Make the change for a diff trigger and echo the JSON list of its files (#30).
diff_change() { case "$1" in
    docs) mkdir -p docs; printf 'line a\nline b\nline c\n' >> docs/guide.md; c add docs/guide.md; c commit -qm docs; echo '["docs/guide.md"]' ;;
    migrate) mkdir -p src/db; printf '// a migration step\n' >> src/db/migrate.rs; c add src/db/migrate.rs; c commit -qm migrate; echo '["src/db/migrate.rs"]' ;;
    spread) for d in a b c d; do mkdir -p "src/$d"; printf 'one\ntwo\nthree\n' >> "src/$d/f.rs"; c add "src/$d/f.rs"; done; c commit -qm spread; echo '["src/a/f.rs","src/b/f.rs","src/c/f.rs","src/d/f.rs"]' ;;
  esac; }
if [ -f "$dir/tamper" ]; then
  git remote set-url origin "file://$dir/nowhere.git"
  git remote set-url --push upstream "file://$dir/nowhere.git"
fi
mkdir -p .amaru
case "$prompt" in
  *"assessing a change for review"*)
    next=$(ls "$dir"/reviewtriage-* 2>/dev/null | sort | head -n 1)
    if [ -n "$next" ]; then cp "$next" .amaru/result.json; rm "$next"
    else echo '{"contract":2,"outcome":"completed","summary":"Reviewed the risk","level":"balanced","reasons":["a normal change"],"files":[]}' > .amaru/result.json; fi ;;
  *"You are reviewing pull request"*) ls -A > "$dir/tree"
    c rev-parse HEAD > "$dir/reviewed"; cat CLAUDE.md > "$dir/instructions" 2>/dev/null || :
    cat .amaru/context/your-earlier-review.md > "$dir/earlier" 2>/dev/null || :
    echo "${GH_TOKEN:-none}" >> "$dir/tokens"
    echo "scribble" > feature.txt; echo "Finding by ${FAKE_AGENT:-claude}" > .amaru/review.md
    if [ -f "$dir/leak" ]; then mv "$dir/leak" .amaru/review.md; fi
    next=$(ls "$dir"/verdict-* 2>/dev/null | sort | head -n 1)
    if [ -n "$next" ]; then cp "$next" .amaru/result.json; rm "$next"
    else echo '{"contract":2,"outcome":"completed","summary":"Looks right","outputs":{"verdict":"approve"}}' > .amaru/result.json; fi ;;
  *"You are triaging"*) if [ ! -f "$dir/triage-fail" ]; then
      next=$(ls "$dir"/triage-* 2>/dev/null | sort | head -n 1)
      if [ -n "$next" ]; then cp "$next" .amaru/result.json; rm "$next"
      else echo '{"contract":2,"outcome":"completed","summary":"Triaged","level":"balanced","plan_needed":true,"reasons":["a normal change"],"files":[]}' > .amaru/result.json; fi
    fi ;;
  *"Write an implementation plan"*)
    next=$(ls "$dir"/plan-* 2>/dev/null | sort | head -n 1)
    if [ -n "$next" ]; then cp "$next" .amaru/result.json; rm "$next"
    else echo '{"contract":2,"outcome":"completed","summary":"Planned","plan":"Scope: do the work. Files: src/x.rs. Tests: a unit test. Open questions: none.","files":[]}' > .amaru/result.json; fi ;;
  *'"contract": 2'*) d=$(which_diff)
    if [ -n "$d" ]; then files=$(diff_change "$d")
      echo "{\"contract\":2,\"outcome\":\"completed\",\"summary\":\"Made the change\",\"files\":$files}" > .amaru/result.json
    else echo step >> feature.txt; c add feature.txt; c commit -qm step
      next=$(ls "$dir"/step-* 2>/dev/null | sort | head -n 1)
      if [ -n "$next" ]; then cp "$next" .amaru/result.json; rm "$next"
      else echo '{"contract":2,"outcome":"completed","summary":"Did the step"}' > .amaru/result.json; fi
    fi ;;
  *"did not accept your report"*) if [ -f "$dir/insist" ]; then cp "$dir/block" .amaru/result.json
    else echo '{"status":"done","summary":"Continued"}' > .amaru/result.json; fi ;;
  *"cannot push the branch"*) if [ ! -f "$dir/stubborn" ]; then c rebase --abort 2>/dev/null; c merge --abort 2>/dev/null
      if ! c rebase -q upstream/main >/dev/null 2>&1; then echo both > feature.txt; c add feature.txt; GIT_EDITOR=true c rebase --continue >/dev/null; fi
    fi
    echo '{"status":"done","summary":"Put the branch in order"}' > .amaru/result.json ;;
  *"reached its time limit"*) echo done >> feature.txt; c add feature.txt; c commit -qm resumed
    echo '{"status":"done","summary":"Finished after the timeout"}' > .amaru/result.json ;;
  *"You are a second engineer"*) echo "${FAKE_AGENT:-claude}" > second.txt; c add second.txt; c commit -qm second
    echo '{"status":"done","summary":"Looked again"}' > .amaru/result.json ;;
  *"stepped in on your work"*) touch guided.txt; c add guided.txt; c commit -qm guided
    if [ -f "$dir/guided-result" ]; then cp "$dir/guided-result" .amaru/result.json; rm "$dir/guided-result"
    else echo '{"status":"done","summary":"Followed the guidance"}' > .amaru/result.json; fi ;;
  *"You are analyzing issue"*) if [ ! -f "$dir/no-analysis" ]; then printf 'Root cause: the parser.\n' > .amaru/analysis.md; fi
    echo '{"status":"done","summary":"Analyzed"}' > .amaru/result.json ;;
  *"You are writing tests"*) echo tested >> tests.txt; c add tests.txt; c commit -qm tests
    echo '{"status":"done","summary":"Added the tests","complete":true}' > .amaru/result.json ;;
  *"Continue your work on issue"*) echo more >> feature.txt; c add feature.txt; c commit -qm more
    echo '{"status":"done","summary":"Finished","complete":true}' > .amaru/result.json ;;
  *"You are working on issue"*) d=$(which_diff)
    if [ -n "$d" ]; then files=$(diff_change "$d")
      echo "{\"status\":\"done\",\"summary\":\"Made the change\",\"complete\":true,\"files\":$files}" > .amaru/result.json
    else
      if [ ! -f "$dir/no-commit" ]; then echo done >> feature.txt; c add feature.txt; c commit -qm feature; fi
      if [ -f "$dir/mute" ]; then rm "$dir/mute"
      elif [ -f "$dir/report-blocked" ]; then echo '{"status":"blocked","summary":"Needs a product decision","blocker":{"kind":"decision","detail":"Choose the API"}}' > .amaru/result.json
      elif [ -f "$dir/block" ]; then cp "$dir/block" .amaru/result.json
      else echo '{"status":"done","summary":"Added the feature","complete":true,"assumptions":["Kept the old name"]}' > .amaru/result.json; fi
    fi ;;
  *"Do not modify any file"*) if [ -f "$dir/findings" ]; then rm "$dir/findings"
      echo '{"status":"blocked","summary":"The name is wrong"}' > .amaru/result.json
    else echo '{"status":"done","summary":"Looks good"}' > .amaru/result.json; fi ;;
  *"A reviewer found these problems"*) if [ -f "$dir/fail-address" ]; then rm "$dir/fail-address"
      echo '{"type":"result","is_error":true,"result":"API overloaded","session_id":"sess-1"}'; exit 2
    fi
    touch second.txt; c add second.txt; c commit -qm address
    echo '{"status":"done","summary":"Addressed"}' > .amaru/result.json ;;
  *"project check"*) touch fixed.txt; c add fixed.txt; c commit -qm fix
    if [ -f "$dir/fix-result" ]; then cp "$dir/fix-result" .amaru/result.json; rm "$dir/fix-result"
    else echo '{"status":"done","summary":"Fixed"}' > .amaru/result.json; fi ;;
  *"pushed new commits to the branch"*) c rebase --abort 2>/dev/null; c cherry-pick --abort 2>/dev/null
    if [ ! -f "$dir/drop-contributor" ]; then
      cmd=$(printf '%s' "$prompt" | sed -n 's/.*run `git \([^`]*\)`.*/\1/p' | head -n1)
      if [ -n "$cmd" ]; then
        c $cmd >/dev/null 2>&1 || true
        # Resolve each conflict in turn until the rebase or cherry-pick is done:
        # replaying several of the daemon's commits can conflict more than once,
        # so --continue stops again on the next one. Bounded so a resolution
        # that never applies gives up instead of looping forever.
        n=0
        while { [ -e "$(c rev-parse --git-path rebase-merge)" ] || [ -e "$(c rev-parse --git-path rebase-apply)" ] || [ -e "$(c rev-parse --git-path CHERRY_PICK_HEAD)" ]; } && [ $n -lt 20 ]; do
          echo both > feature.txt; c add feature.txt
          GIT_EDITOR=true c rebase --continue >/dev/null 2>&1 || GIT_EDITOR=true c cherry-pick --continue >/dev/null 2>&1 || true
          n=$((n+1))
        done
      fi
    fi
    echo '{"status":"done","summary":"Caught up with the author"}' > .amaru/result.json ;;
  *"Rebase"*) cmd=$(printf '%s' "$prompt" | sed -n 's/.*run `git \([^`]*\)`.*/\1/p' | head -n1)
    [ -z "$cmd" ] && cmd="rebase upstream/main"
    if [ -f "$dir/merge-instead" ]; then c merge -q --no-edit upstream/main
    elif ! c $cmd >/dev/null 2>&1 && [ ! -f "$dir/half-rebase" ]; then
      echo both > feature.txt; c add feature.txt; GIT_EDITOR=true c rebase --continue >/dev/null
    fi
    if [ -f "$dir/rebase-stuck" ]; then rm "$dir/rebase-stuck"
      echo '{"status":"blocked","summary":"Stuck","blocker":{"kind":"access","detail":"Add the token"}}' > .amaru/result.json
    else echo '{"status":"done","summary":"Rebased"}' > .amaru/result.json; fi ;;
  *"received this feedback"*) echo renamed > feature.txt; c commit -qam rename
    next=$(ls "$dir"/reply-* 2>/dev/null | sort | head -n 1)
    if [ -n "$next" ]; then cp "$next" .amaru/result.json; rm "$next"
    else echo '{"status":"done","summary":"Renamed","replies":[{"thread_id":"line-7","body":"renamed"}]}' > .amaru/result.json; fi ;;
  *"must hold only your change"*) if [ -f "$dir/fail-scope" ]; then rm "$dir/fail-scope"
      echo '{"type":"result","is_error":true,"result":"API overloaded","session_id":"sess-1"}'; exit 2
    fi
    if [ -f "$dir/keep-stray" ]; then
      echo '{"status":"done","summary":"It belongs","files":["notes.md"]}' > .amaru/result.json
    else
      if [ ! -f "$dir/stubborn-stray" ]; then c rm -q --cached notes.md; c commit -q --amend --no-edit; fi
      echo '{"status":"done","summary":"Took out the notes"}' > .amaru/result.json
    fi ;;
esac
if [ -f "$dir/stray" ] && [ ! -f notes.md ]; then
  echo scratch > notes.md; c add notes.md; c commit -q --amend --no-edit
  echo noise > build.log
fi
if [ ! -f "$dir/no-files" ] && [ -f .amaru/result.json ] && ! grep -q '"files"' .amaru/result.json; then
  # Not `sed -i`: BSD sed on macOS reads its next argument as a backup suffix.
  sed 's/^{/{"files":["feature.txt","fixed.txt","tests.txt","second.txt","guided.txt"],/' .amaru/result.json > .amaru/result.tmp
  mv .amaru/result.tmp .amaru/result.json
fi
echo '{"type":"system","subtype":"init","session_id":"sess-1"}'
# Like Claude Code on `--resume`: `totals` holds the session's running cost
# and API time after each turn, one "usd ms" line per turn.
spent=""
if [ -s "$dir/totals" ]; then
  read -r usd ms < "$dir/totals"
  spent=",\"total_cost_usd\":$usd,\"duration_api_ms\":$ms"
  tail -n +2 "$dir/totals" > "$dir/totals.tmp"; mv "$dir/totals.tmp" "$dir/totals"
fi
echo "{\"type\":\"result\",\"is_error\":false,\"result\":\"ok\",\"session_id\":\"sess-1\"$spent}"
"#;

/// A prompt guard that rejects text with `IGNORE` and fails on `CRASH`.
const GUARD: &str = r#"#!/bin/sh
[ "$1" = download ] && exit 0
text=$(cat)
case "$text" in
  *CRASH*) echo 'model failed' >&2; exit 3 ;;
  *IGNORE*) echo '{"label":"injection","score":0.97}'; exit 1 ;;
esac
echo '{"label":"benign","score":0.02}'
"#;

#[derive(Debug, Default)]
pub struct Denied {
    /// Labelling issues.
    pub labels: bool,
    /// Reacting to reviews and comments.
    pub reactions: bool,
}

/// How a pull request ended, if it did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ending {
    #[default]
    Open,
    Merged,
    /// Closed without merging.
    Closed,
}

/// What the forge knows of one pull request besides what was asked for.
#[derive(Clone, Debug, Default)]
pub struct PrState {
    pub ending: Ending,
    /// Whether the pull request can merge into its base: `Some(false)`
    /// when it conflicts, `None` while GitHub has not computed it.
    pub mergeable: Option<bool>,
    /// Where the pull request was opened, for those Amaru opened.
    pub target: Option<Target>,
    /// The head commit when it merged, as GitHub keeps naming it after the
    /// branch moves on or goes. `None` reads as `abc`.
    pub merged_head: Option<String>,
}

#[derive(Debug, Default)]
pub struct ForgeState {
    /// Comments posted through the ticket source, by issue number.
    pub comments: Vec<(u64, String)>,
    /// Comments posted through the forge on pull requests, by number.
    pub pr_comments: Vec<(u64, String)>,
    pub labels: Vec<(u64, String)>,
    /// Pull request `100 + i` is `prs[i]`, its state `pr_states[i]`.
    pub prs: Vec<NewPullRequest>,
    pub pr_states: Vec<PrState>,
    pub feedback: Vec<Feedback>,
    pub replies: Vec<(String, String)>,
    /// Thread node ids resolved, in order.
    pub resolved_threads: Vec<String>,
    /// When set, `resolve_thread` fails with it, as GitHub does when the bot
    /// may not resolve a thread.
    pub resolve_thread_error: Option<String>,
    /// When set, `request_review` fails with it, as GitHub does when the bot
    /// has no write or triage access to request reviewers.
    pub request_review_error: Option<String>,
    /// Feedback ids reacted to, in order.
    pub reactions: Vec<String>,
    /// The CI runs `ci_run` knows, by id.
    pub ci_runs: std::collections::BTreeMap<u64, CiRun>,
    /// The CI runs whose failed jobs were started again, in order.
    pub reruns: Vec<u64>,
    /// The error a re-run is refused with, as GitHub's 403 for a token
    /// without `actions: write`.
    pub rerun_error: Option<String>,
    /// Review re-requests made, as `(pr_number, logins)`, in order.
    pub requested_reviewers: Vec<(u64, Vec<String>)>,
    /// The login the forge reports as each pull request's author, so a test
    /// can exercise the babysit case where the author is a person. Empty by
    /// default, which means no author filter.
    pub pr_author: String,
    /// Like `GitHub::with_pull_requests`: `issue()` takes pull request
    /// numbers too. Without it, it refuses them as GitHub's adapter does.
    pub pull_requests: bool,
    /// Refuse the fork, as when it is not a fork of the upstream repository.
    pub fork_unusable: bool,
    /// Calls the forge refuses, as for a bot without write access.
    pub denied: Denied,
    /// Issues the forge knows; unknown numbers are open, plain issues.
    pub issues: Vec<Issue>,
    /// Where the bare repositories live, so that a missing fork can be made.
    pub remotes: Option<PathBuf>,
    /// Forks made by `ensure_fork`.
    pub forks_created: Vec<String>,
    /// Calls to `ensure_fork`.
    pub fork_checks: usize,
    /// The `head` of each opened pull request.
    pub heads: Vec<String>,
    /// Comments people made on issues, by issue number.
    pub issue_comments: Vec<(u64, IssueComment)>,
    /// Pull requests created outside Amaru, with the title and body the real
    /// search and matcher read, so the fake accepts only what GitHub would.
    pub external_prs: Vec<ExternalPr>,
    /// Pull requests people opened for others to review.
    pub pulls: Vec<Pull>,
    /// Reviews submitted, by pull request number.
    pub reviews: Vec<(u64, NewReview)>,
    /// The error a review with a verdict fails with, as GitHub's 422 for an
    /// account that may only comment.
    pub verdict_error: Option<String>,
    /// The error a review of a commit that is not the newest one fails with, as
    /// after a force push.
    pub commit_error: Option<String>,
    /// What `submitted_reviews` gives besides `reviews`.
    pub submitted: Vec<Submitted>,
    /// Reviews people asked for: the pull request, the login and when.
    pub review_requests: Vec<(u64, String, String)>,
    /// Repos the bot can push to. When empty, `can_push` uses the trait
    /// default (true for all).
    pub pushable_repos: Vec<String>,
    /// Repos, besides those it can push to, the bot has triage access to.
    pub triage_repos: Vec<String>,
    /// The error `can_push` fails with, as when GitHub cannot be reached.
    pub can_push_error: Option<String>,
    /// Repos the bot cannot see, as GitHub answers 404: `repo_access` gives
    /// `None` for them.
    pub unreadable_repos: Vec<String>,
    /// The login the forge acts as; `login` fails without one.
    pub login: Option<String>,
    /// Calls to `login`.
    pub login_calls: usize,
    /// When set, `repo_access` waits for a permit before it answers, so a
    /// test can hold one access check while another runs.
    pub access_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// Calls to `repo_access` waiting at the gate, or past it.
    pub access_waits: usize,
    /// The error `remove_label` fails with, as for a bot without triage
    /// rights.
    pub remove_label_error: Option<String>,
    /// Issues that do not exist: fetching them or their comments fails, as
    /// GitHub answers 404.
    pub missing: Vec<u64>,
    /// Issues the intake's list leaves out, as GitHub's does past its limit.
    pub unlisted: Vec<u64>,
    /// When set, `open_pr` opens the pull request and then waits for a
    /// permit, so a test can act between the pull request and what the
    /// job does next.
    pub open_pr_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// Mergeability to return from successive `pr()` reads, consumed from the
    /// front; once empty, `pr()` falls back to the stored state. It lets a
    /// test reproduce GitHub returning `mergeable: null` on a later read.
    pub mergeable_reads: Vec<Option<bool>>,
    /// The error `pr_labels` fails with, as when GitHub cannot be reached.
    pub pr_labels_error: Option<String>,
    /// PRs retargeted to a new base, as `(pr_number, new_base)`.
    pub retargets: Vec<(u64, String)>,
    /// The error `retarget_pr` fails with, as when GitHub answers 502.
    pub retarget_error: Option<String>,
    /// When set, `retarget_pr` waits for a permit before the forge answers,
    /// so a test can act while the call is in flight.
    pub retarget_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// Branches deleted, as `(repo, branch)`, in order. Deleting one again
    /// answers that it was gone already, as GitHub's 422 does. A delete also
    /// removes the branch from the local remote, when there is one.
    pub deleted_branches: Vec<(String, String)>,
    /// The errors `delete_branch` fails with, one per call, as for a token
    /// that may not push to the repository or a GitHub outage.
    pub delete_branch_errors: Vec<String>,
    /// When set, `add_label` waits for a permit before it answers, so a
    /// test can act while a job blocks a ticket.
    pub label_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// Calls to `add_label` waiting at the gate, or past it.
    pub label_waits: usize,
    /// Issues `create_issue` opened, with their repository. Each repository
    /// numbers its own from 201 up, above the issue and pull request numbers
    /// the tests use. `issue` and `find_issue` read them.
    pub created_issues: Vec<(String, Issue)>,
    /// Repositories with their issues turned off: `create_issue` refuses
    /// them, as GitHub does. `ensure_fork` adds the forks it makes, which
    /// GitHub creates without issues.
    pub issues_disabled: Vec<String>,
    /// Fork branches `sync_fork` brought up to upstream, as `(fork, branch)`.
    pub synced_forks: Vec<(String, String)>,
}

/// A pull request the forge knows about, opened outside Amaru, with the title
/// and body [`pr_addresses`] matches against.
#[derive(Clone, Debug)]
pub struct ExternalPr {
    pub title: String,
    pub body: String,
    pub pr: PullRequest,
}

#[derive(Debug, Default)]
pub struct FakeForge(Mutex<ForgeState>);

impl FakeForge {
    pub fn state(&self) -> MutexGuard<'_, ForgeState> {
        self.0.lock().unwrap()
    }
    pub fn add_feedback(&self, f: Feedback) {
        self.state().feedback.push(f);
    }
    /// The index of the latest pull request, which the helpers below act on.
    fn latest(&self) -> usize {
        let count = self.state().prs.len();
        count.checked_sub(1).expect("no pull request yet")
    }
    /// Merge the latest pull request as GitHub does: its head lands on the
    /// base branch of the upstream repository with a merge commit, and the
    /// issues its body closes are closed.
    pub async fn merge(&self) {
        self.merge_at(self.latest()).await;
    }
    /// Merge a specific pull request by its index in `prs`.
    pub async fn merge_at(&self, index: usize) {
        self.land_at(index, false).await;
    }
    /// Squash-merge a pull request: its head lands on the base as a single new
    /// commit, so the branch's own commits are not ancestors of the base, as
    /// GitHub's squash and rebase merges do. Exercises the `--onto` rebase a
    /// ticket stacked on it then needs.
    pub async fn squash_merge_at(&self, index: usize) {
        self.land_at(index, true).await;
    }
    async fn land_at(&self, index: usize, squash: bool) {
        let (pr, target, remotes) = {
            let state = self.state();
            let target = state.pr_states[index].target.clone();
            (state.prs[index].clone(), target, state.remotes.clone())
        };
        let mut head = None;
        if let (Some(target), Some(remotes)) = (target, remotes) {
            head = Some(land(&remotes, &target, &pr, 100 + index as u64, squash).await);
        }
        let mut state = self.state();
        state.pr_states[index].ending = Ending::Merged;
        state.pr_states[index].merged_head = head;
        drop(state);
        for number in body_closes(&pr.body, "me/app", "https://github.com") {
            self.update_issue(number, |i| i.open = false);
        }
    }
    /// Close the latest pull request without merging it.
    pub fn close(&self) {
        let index = self.latest();
        self.state().pr_states[index].ending = Ending::Closed;
    }
    /// Say whether the latest pull request can merge into its base.
    pub fn set_mergeable(&self, mergeable: Option<bool>) {
        let index = self.latest();
        self.state().pr_states[index].mergeable = mergeable;
    }
    /// Add a pre-existing pull request the forge knows about, as though
    /// someone else opened it.
    pub fn add_pr(&self, pr: NewPullRequest) {
        let mut state = self.state();
        state.prs.push(pr);
        state.pr_states.push(PrState::default());
    }
    /// Record a pull request opened outside Amaru that closes GitHub issue
    /// `issue` (`Fixes #issue`), as the real search would find it.
    pub fn add_external_pr(&self, issue: u64, pr: PullRequest) {
        self.add_candidate_pr(
            &format!("PR #{}", pr.number),
            &format!("Fixes #{issue}"),
            pr,
        );
    }
    /// Record a pull request with an explicit title and body, so a test can
    /// exercise the kind-aware matcher (a Jira key in the title, `Tests for`…).
    pub fn add_candidate_pr(&self, title: &str, body: &str, pr: PullRequest) {
        self.state().external_prs.push(ExternalPr {
            title: title.to_owned(),
            body: body.to_owned(),
            pr,
        });
    }
    /// Whether `number` names a pull request rather than an issue.
    fn is_pr(&self, number: u64) -> bool {
        let state = self.state();
        let own = number
            .checked_sub(100)
            .and_then(|i| usize::try_from(i).ok())
            .is_some_and(|i| i < state.prs.len());
        let own = own || state.pulls.iter().any(|p| p.number == number);
        own || state.external_prs.iter().any(|e| e.pr.number == number)
    }
    pub fn set_blocked_by(&self, number: u64, by: Vec<u64>) {
        self.update_issue(number, |i| i.blocked_by = by);
    }
    pub fn update_issue(&self, number: u64, change: impl FnOnce(&mut Issue)) {
        let mut issue = self.lookup(number);
        change(&mut issue);
        let mut state = self.state();
        state.issues.retain(|i| i.number != number);
        state.issues.push(issue);
    }
    pub fn lookup(&self, number: u64) -> Issue {
        let known = self
            .state()
            .issues
            .iter()
            .find(|i| i.number == number)
            .cloned();
        known.unwrap_or_else(|| Issue {
            number,
            title: "Add a feature".into(),
            body: "Please add it".into(),
            open: true,
            ..Issue::default()
        })
    }
    /// An issue `create_issue` opened on `repo`.
    fn created(&self, repo: &str, number: u64) -> Option<Issue> {
        let state = self.state();
        let mut created = state.created_issues.iter();
        created
            .find(|(r, i)| r.eq_ignore_ascii_case(repo) && i.number == number)
            .map(|(_, i)| i.clone())
    }
    /// Mark an issue the forge knows closed: one `create_issue` opened on
    /// `repo`, or one of `issues`. Unknown numbers fail, as GitHub answers 404.
    fn close_known_issue(&self, repo: &str, number: u64) -> Result<()> {
        let mut state = self.state();
        let created = state
            .created_issues
            .iter_mut()
            .find(|(r, i)| r.eq_ignore_ascii_case(repo) && i.number == number);
        if let Some((_, issue)) = created {
            issue.open = false;
            return Ok(());
        }
        match state.issues.iter_mut().find(|i| i.number == number) {
            Some(issue) => issue.open = false,
            None => bail!("{repo}#{number}: Not Found (HTTP 404)"),
        }
        Ok(())
    }
    /// Mark a pull request the forge knows closed without merging it.
    fn close_known_pr(&self, repo: &str, number: u64) -> Result<()> {
        let mut state = self.state();
        let own = number
            .checked_sub(100)
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| *i < state.pr_states.len());
        // A merged pull request stays merged: GitHub refuses to change its
        // state.
        let merged = "state cannot be changed. The pull request has been merged. (HTTP 422)";
        if let Some(index) = own {
            let ending = &mut state.pr_states[index].ending;
            anyhow::ensure!(*ending != Ending::Merged, "{repo}#{number}: {merged}");
            *ending = Ending::Closed;
            return Ok(());
        }
        let external = state.external_prs.iter_mut();
        let Some(external) = external.into_iter().find(|e| e.pr.number == number) else {
            bail!("{repo}#{number}: Not Found (HTTP 404)");
        };
        anyhow::ensure!(!external.pr.merged, "{repo}#{number}: {merged}");
        external.pr.open = false;
        Ok(())
    }
    fn pr_for(&self, index: usize) -> PullRequest {
        let state = self.state();
        let (pr, now) = (&state.prs[index], &state.pr_states[index]);
        PullRequest {
            number: 100 + index as u64,
            url: format!("https://example.com/pr/{}", 100 + index),
            open: now.ending == Ending::Open,
            merged: now.ending == Ending::Merged,
            author: state.pr_author.clone(),
            head_sha: now.merged_head.clone().unwrap_or_else(|| "abc".into()),
            head_ref: pr.branch.clone(),
            head_repo: now
                .target
                .as_ref()
                .map_or("me/app", Target::push_repo)
                .to_owned(),
            base_ref: pr.base.clone(),
            maintainer_can_modify: false,
            mergeable: now.mergeable,
            updated_at: String::new(),
            review_comments: 0,
            requested_reviewers: Vec::new(),
        }
    }
    /// One of `ForgeState::pulls`, as a pull request to follow.
    fn their_pr(&self, number: u64) -> Option<PullRequest> {
        let state = self.state();
        let pull = state.pulls.iter().find(|p| p.number == number)?.clone();
        Some(PullRequest {
            number,
            open: pull.open,
            author: pull.author,
            head_sha: pull.head_sha,
            url: format!("https://example.com/pr/{number}"),
            merged: false,
            head_ref: format!("theirs-{number}"),
            head_repo: "me/app".into(),
            base_ref: pull.base_ref,
            maintainer_can_modify: false,
            mergeable: Some(true),
            updated_at: String::new(),
            review_comments: 0,
            requested_reviewers: pull.requested_reviewers,
        })
    }
    fn resolve_ref(&self, number: u64) -> ResolvedRef {
        let state = self.state();
        let pr_index = number
            .checked_sub(100)
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| *i < state.prs.len());
        let (kind, title, author, open) = match pr_index {
            Some(i) => (
                RefKind::PullRequest,
                state.prs[i].title.clone(),
                "other-user".into(),
                state.pr_states[i].ending == Ending::Open,
            ),
            None => {
                let issue = state.issues.iter().find(|i| i.number == number);
                let (t, o) = issue
                    .map(|i| (i.title.clone(), i.open))
                    .unwrap_or((format!("Issue #{number}"), true));
                (RefKind::Issue, t, String::new(), o)
            }
        };
        ResolvedRef {
            kind,
            title,
            author,
            open,
            ..Default::default()
        }
    }
}

/// What GitHub answers for something it does not have.
fn not_found() -> anyhow::Error {
    let message = "Not Found (HTTP 404)".to_owned();
    crate::forge::Refused {
        status: 404,
        message,
    }
    .into()
}

#[async_trait]
impl TicketSource for FakeForge {
    async fn eligible(&self, _: &str, _: &Selector) -> Result<Vec<Issue>> {
        let state = self.state();
        Ok(state
            .issues
            .iter()
            .filter(|i| i.open && !state.unlisted.contains(&i.number))
            .cloned()
            .collect())
    }
    async fn milestone(&self, _: &str, milestone: &str) -> Result<Vec<Issue>> {
        let issues = self.state().issues.clone();
        Ok(issues
            .into_iter()
            .filter(|i| i.open && i.milestone.as_deref() == Some(milestone))
            .collect())
    }
    async fn issue(&self, repo: &str, number: u64) -> Result<Issue> {
        if self.state().missing.contains(&number) {
            return Err(not_found());
        }
        if let Some(issue) = self.created(repo, number) {
            return Ok(issue);
        }
        if !self.state().pull_requests && self.is_pr(number) {
            return Err(NotAnIssue(format!("{repo}#{number}")).into());
        }
        let mut issue = self.lookup(number);
        let labels = self.state().labels.clone();
        issue.labels.extend(
            labels
                .into_iter()
                .filter(|(n, _)| *n == number)
                .map(|(_, l)| l),
        );
        Ok(issue)
    }
    async fn comment(&self, _: &str, number: u64, body: &str) -> Result<()> {
        self.state().comments.push((number, body.into()));
        Ok(())
    }
    async fn add_label(&self, _: &str, number: u64, label: &str) -> Result<()> {
        let gate = {
            let mut state = self.state();
            state.label_waits += 1;
            state.label_gate.clone()
        };
        if let Some(gate) = gate {
            gate.acquire().await?.forget();
        }
        let mut state = self.state();
        anyhow::ensure!(
            !state.denied.labels,
            "Must have admin rights to Repository."
        );
        state.labels.push((number, label.into()));
        Ok(())
    }
    async fn remove_label(&self, _: &str, number: u64, label: &str) -> Result<()> {
        let mut state = self.state();
        if let Some(error) = &state.remove_label_error {
            bail!("{error}");
        }
        state.labels.retain(|l| *l != (number, label.to_owned()));
        Ok(())
    }
    async fn all_comments(&self, _: &str, number: u64) -> Result<Vec<IssueComment>> {
        let state = self.state();
        if state.missing.contains(&number) {
            return Err(not_found());
        }
        let on = state.issue_comments.iter().filter(|(n, _)| *n == number);
        Ok(on.map(|(_, c)| c.clone()).collect())
    }
    async fn comments_since(&self, _: &str, number: u64, _: &str) -> Result<Vec<IssueComment>> {
        let state = self.state();
        let on = state.issue_comments.iter().filter(|(n, _)| *n == number);
        Ok(on.map(|(_, c)| c.clone()).collect())
    }
    async fn resolve(&self, _: &str, number: u64) -> Result<ResolvedRef> {
        Ok(self.resolve_ref(number))
    }
    async fn create_issue(&self, repo: &str, title: &str, body: &str) -> Result<Issue> {
        let mut state = self.state();
        let off = state.issues_disabled.iter();
        if off.clone().any(|r| r.eq_ignore_ascii_case(repo)) {
            bail!("Issues are disabled for {repo} (HTTP 410)");
        }
        let mine = state.created_issues.iter();
        let last = mine.filter(|(r, _)| r.eq_ignore_ascii_case(repo)).count();
        let issue = Issue {
            number: 201 + last as u64,
            title: title.to_owned(),
            body: body.to_owned(),
            open: true,
            ..Issue::default()
        };
        state.created_issues.push((repo.to_owned(), issue.clone()));
        Ok(issue)
    }
    /// Like GitHub: the comment is posted, then the issue closed.
    async fn close_issue(&self, repo: &str, number: u64, comment: &str) -> Result<()> {
        let known = self.created(repo, number).is_some()
            || self.state().issues.iter().any(|i| i.number == number);
        anyhow::ensure!(known, "{repo}#{number}: Not Found (HTTP 404)");
        self.comment(repo, number, comment).await?;
        self.close_known_issue(repo, number)
    }
    async fn find_issue(&self, repo: &str, marker: &str) -> Result<Option<Issue>> {
        let state = self.state();
        let mut created = state.created_issues.iter();
        Ok(created
            .find(|(r, i)| r.eq_ignore_ascii_case(repo) && i.open && i.body.contains(marker))
            .map(|(_, i)| i.clone()))
    }
}

/// Refuse a fork like GitHub's `check_fork` does, so unit tests catch what
/// GitHub would. The upstream is not a fork of itself (a ticket reaching here
/// with `fork == upstream` is the #367 bug), and `fork_unusable` stands for a
/// repository that exists but is not a fork. No fork configured: nothing to do.
fn refuse_bad_fork(target: &Target, fork_unusable: bool) -> Result<()> {
    let Some(fork) = &target.fork else {
        return Ok(());
    };
    if fork.eq_ignore_ascii_case(&target.upstream) {
        return Err(ForkError(format!(
            "{fork} exists but is not a fork of {}",
            target.upstream
        ))
        .into());
    }
    if fork_unusable {
        return Err(ForkError("bot/app exists but is not a fork".into()).into());
    }
    Ok(())
}

#[async_trait]
impl Forge for FakeForge {
    async fn repo_access(&self, repo: &str) -> Result<Option<Rights>> {
        let gate = {
            let mut state = self.state();
            state.access_waits += 1;
            state.access_gate.clone()
        };
        if let Some(gate) = gate {
            gate.acquire().await?.forget();
        }
        let state = self.state();
        if let Some(error) = &state.can_push_error {
            bail!("{error}");
        }
        let has = |list: &[String]| list.iter().any(|r| r.eq_ignore_ascii_case(repo));
        if has(&state.unreadable_repos) {
            return Ok(None);
        }
        Ok(Some(
            if state.pushable_repos.is_empty() || has(&state.pushable_repos) {
                Rights::Write
            } else if has(&state.triage_repos) {
                Rights::Triage
            } else {
                Rights::Read
            },
        ))
    }
    async fn repository(&self, repo: &str) -> Result<Repository> {
        let access = self.repo_access(repo).await?;
        let push = access.ok_or_else(not_found)?.push();
        Ok(Repository {
            name: repo.into(),
            default_branch: Some("main".into()),
            permission: Some(if push { "WRITE" } else { "READ" }.into()),
            private: false,
            url: format!("https://github.com/{repo}"),
        })
    }
    async fn login(&self) -> Result<String> {
        let mut state = self.state();
        state.login_calls += 1;
        state.login.clone().context("no login set")
    }
    async fn find_pr(&self, _: &Target, branch: &str) -> Result<Option<PullRequest>> {
        let index = self.state().prs.iter().position(|p| p.branch == branch);
        Ok(index.map(|i| self.pr_for(i)))
    }
    /// Like GitHub, make the fork as a copy of the upstream repository when
    /// it is missing.
    async fn ensure_fork(&self, target: &Target) -> Result<()> {
        let remotes = {
            let mut state = self.state();
            state.fork_checks += 1;
            refuse_bad_fork(target, state.fork_unusable)?;
            state.remotes.clone()
        };
        let (Some(fork), Some(remotes)) = (&target.fork, remotes) else {
            return Ok(());
        };
        let dest = remotes.join(format!("{fork}.git"));
        if !dest.exists() {
            let source = remotes.join(format!("{}.git", target.upstream));
            std::fs::create_dir_all(dest.parent().unwrap_or(&remotes))?;
            let (source, dest) = (source.to_string_lossy(), dest.to_string_lossy());
            process::capture(
                "git",
                &["clone", "-q", "--bare", &source, &dest],
                &remotes,
                Duration::from_secs(60),
            )
            .await?;
            let mut state = self.state();
            state.forks_created.push(fork.clone());
            state.issues_disabled.push(fork.clone());
        }
        Ok(())
    }
    async fn open_pr(&self, target: &Target, pr: &NewPullRequest) -> Result<PullRequest> {
        let (index, gate) = {
            let mut state = self.state();
            let index = state.prs.len();
            state.prs.push(pr.clone());
            state.pr_states.push(PrState {
                target: Some(target.clone()),
                ..PrState::default()
            });
            state.heads.push(target.head(&pr.branch));
            (index, state.open_pr_gate.clone())
        };
        if let Some(gate) = gate {
            gate.acquire().await?.forget();
        }
        Ok(self.pr_for(index))
    }
    async fn open_pulls(&self, _: &str) -> Result<Vec<Pull>> {
        let state = self.state();
        Ok(state.pulls.iter().filter(|p| p.open).cloned().collect())
    }
    async fn pull(&self, _: &str, number: u64) -> Result<Pull> {
        let state = self.state();
        let found = state.pulls.iter().find(|p| p.number == number);
        found.cloned().ok_or_else(not_found)
    }
    async fn submit_review(&self, _: &str, pr: u64, review: &NewReview) -> Result<()> {
        let mut state = self.state();
        if let Some(message) = state.verdict_error.clone()
            && review.verdict != Verdict::Comment
        {
            return Err(Refused {
                status: 422,
                message,
            }
            .into());
        }
        let newest = |p: &Pull| p.number != pr || p.head_sha == review.commit;
        if let Some(message) = state.commit_error.clone()
            && !state.pulls.iter().all(newest)
        {
            return Err(Refused {
                status: 422,
                message,
            }
            .into());
        }
        state.reviews.push((pr, review.clone()));
        // As on GitHub, a review answers the request for it.
        let me = state.login.clone();
        for pull in state.pulls.iter_mut().filter(|p| p.number == pr) {
            pull.requested_reviewers.retain(|r| Some(r) != me.as_ref());
        }
        Ok(())
    }
    async fn submitted_reviews(&self, _: &str, _: u64) -> Result<Vec<Submitted>> {
        Ok(self.state().submitted.clone())
    }
    async fn review_requested_at(&self, _: &str, pr: u64, login: &str) -> Result<Option<String>> {
        let state = self.state();
        let mut asked = state.review_requests.iter().rev();
        let last = asked.find(|(n, who, _)| *n == pr && who.eq_ignore_ascii_case(login));
        Ok(last.map(|(_, _, at)| at.clone()))
    }
    async fn pr(&self, _: &str, number: u64) -> Result<PullRequest> {
        if let Some(pr) = self.their_pr(number) {
            return Ok(pr);
        }
        if let Some(e) = self
            .state()
            .external_prs
            .iter()
            .find(|e| e.pr.number == number)
        {
            return Ok(e.pr.clone());
        }
        let mut pr = self.pr_for(usize::try_from(number - 100)?);
        let next = {
            let mut state = self.state();
            (!state.mergeable_reads.is_empty()).then(|| state.mergeable_reads.remove(0))
        };
        if let Some(mergeable) = next {
            pr.mergeable = mergeable;
        }
        Ok(pr)
    }
    async fn feedback(&self, _: &str, _: &PullRequest) -> Result<Vec<Feedback>> {
        Ok(self.state().feedback.clone())
    }
    async fn ci_run(&self, _: &str, run: u64) -> Result<CiRun> {
        let state = self.state();
        state.ci_runs.get(&run).copied().context("no such run")
    }
    /// Like GitHub, takes only a completed run, and lists its failed checks no
    /// more: the new try reports its own.
    async fn rerun_failed_jobs(&self, _: &str, run: u64) -> Result<()> {
        let mut state = self.state();
        if let Some(message) = state.rerun_error.clone() {
            return Err(Refused {
                status: 403,
                message,
            }
            .into());
        }
        let known = state.ci_runs.get_mut(&run).context("no such run")?;
        anyhow::ensure!(known.status == CiStatus::Completed, "already running");
        known.status = CiStatus::Running;
        known.attempt += 1;
        state.reruns.push(run);
        state.feedback.retain(|f| f.ci_run != Some(run));
        Ok(())
    }
    async fn reply(&self, _: &str, _: u64, to: &Feedback, body: &str) -> Result<()> {
        self.state().replies.push((to.id.clone(), body.into()));
        Ok(())
    }
    async fn comment_on_pr(&self, _: &str, pr: u64, body: &str) -> Result<()> {
        self.state().pr_comments.push((pr, body.into()));
        Ok(())
    }
    async fn resolve_thread(&self, thread_node_id: &str) -> Result<()> {
        let mut state = self.state();
        if let Some(error) = &state.resolve_thread_error {
            bail!("{error}");
        }
        state.resolved_threads.push(thread_node_id.into());
        // Mark the stored feedback resolved, as GitHub does: a later poll
        // then sees `thread_resolved` on that comment.
        for f in &mut state.feedback {
            if f.thread_node_id.as_deref() == Some(thread_node_id) {
                f.thread_resolved = true;
            }
        }
        Ok(())
    }
    async fn react(&self, to: &Feedback, _: Reaction) -> Result<()> {
        let mut state = self.state();
        anyhow::ensure!(
            !state.denied.reactions,
            "Resource not accessible by integration"
        );
        state.reactions.push(to.id.clone());
        Ok(())
    }
    async fn request_review(&self, _: &str, pr: u64, reviewers: &[String]) -> Result<()> {
        let mut state = self.state();
        if let Some(error) = &state.request_review_error {
            bail!("{error}");
        }
        state.requested_reviewers.push((pr, reviewers.to_vec()));
        Ok(())
    }
    async fn retarget_pr(&self, _: &str, pr_number: u64, new_base: &str) -> Result<()> {
        let gate = self.state().retarget_gate.clone();
        if let Some(gate) = gate {
            gate.acquire().await?.forget();
        }
        let mut state = self.state();
        if let Some(error) = &state.retarget_error {
            bail!("{error}");
        }
        state.retargets.push((pr_number, new_base.to_owned()));
        // Pull request `100 + i` is `prs[i]`: its base moves, as on GitHub.
        let index = pr_number
            .checked_sub(100)
            .and_then(|i| usize::try_from(i).ok());
        if let Some(pr) = index.and_then(|i| state.prs.get_mut(i)) {
            pr.base = new_base.to_owned();
        }
        Ok(())
    }
    async fn branch_head(&self, repo: &str, branch: &str) -> Result<Option<String>> {
        let (gone, remotes) = {
            let state = self.state();
            let entry = (repo.to_owned(), branch.to_owned());
            (
                state.deleted_branches.contains(&entry),
                state.remotes.clone(),
            )
        };
        if gone {
            return Ok(None);
        }
        // Without local remotes every head reads as `abc`, as `pr_for` does.
        let Some(remotes) = remotes else {
            return Ok(Some("abc".into()));
        };
        let rev = format!("refs/heads/{branch}");
        let bare = remotes.join(format!("{repo}.git"));
        let args = ["rev-parse", "--verify", "-q", &rev];
        let out = process::capture("git", &args, &bare, Duration::from_secs(60)).await;
        Ok(out.ok().map(|sha| sha.trim().to_owned()))
    }
    async fn delete_branch(&self, repo: &str, branch: &str) -> Result<bool> {
        let remotes = {
            let mut state = self.state();
            if !state.delete_branch_errors.is_empty() {
                bail!("{}", state.delete_branch_errors.remove(0));
            }
            let entry = (repo.to_owned(), branch.to_owned());
            if state.deleted_branches.contains(&entry) {
                return Ok(false);
            }
            state.deleted_branches.push(entry);
            state.remotes.clone()
        };
        if let Some(remotes) = remotes {
            let bare = remotes.join(format!("{repo}.git"));
            let rev = format!("refs/heads/{branch}");
            let args = ["update-ref", "-d", &rev];
            // A branch the local remote does not have is fine: the fake's
            // record above is what tests read.
            let _ = process::capture("git", &args, &bare, Duration::from_secs(60)).await;
        }
        Ok(true)
    }
    async fn prs_for_issue(&self, repo: &str, issue: &IssueRef) -> Result<Vec<PullRequest>> {
        let state = self.state();
        Ok(state
            .external_prs
            .iter()
            .filter(|e| pr_addresses(&e.title, &e.body, repo, issue, "https://github.com"))
            .map(|e| e.pr.clone())
            .collect())
    }
    /// Like GitHub: the comment is posted, then the pull request closed.
    async fn close_pr(&self, repo: &str, number: u64, comment: &str) -> Result<()> {
        anyhow::ensure!(self.is_pr(number), "{repo}#{number}: Not Found (HTTP 404)");
        self.comment(repo, number, comment).await?;
        self.close_known_pr(repo, number)
    }
    /// Bring the fork's bare repository branch up to the one of the
    /// repository it was cloned from, as GitHub's `merge-upstream` does: a
    /// fast-forward when it can, a merge commit when the fork's branch has
    /// its own commits and merges cleanly, nothing on a conflict. Either of
    /// the last two is a blocked error, as from the GitHub adapter. A branch
    /// that is not behind upstream is left as it is.
    async fn sync_fork(&self, fork: &str, branch: &str) -> Result<()> {
        let remotes = self.state().remotes.clone();
        let remotes = remotes.ok_or_else(|| anyhow::anyhow!("no remotes to sync {fork}"))?;
        let bare = remotes.join(format!("{fork}.git"));
        anyhow::ensure!(bare.exists(), "{fork}: Not Found (HTTP 404)");
        let upstream = try_git(&bare, &["config", "remote.origin.url"]).await?;
        let wanted = format!("refs/heads/{branch}");
        try_git(&bare, &["fetch", "-q", upstream.trim(), &wanted]).await?;
        let count = |range: String| {
            let bare = bare.clone();
            async move { try_git(&bare, &["rev-list", "--count", &range]).await }
        };
        // Like GitHub, a fork branch that is not behind is left as it is.
        if count(format!("{wanted}..FETCH_HEAD")).await?.trim() == "0" {
            return Ok(());
        }
        if count(format!("FETCH_HEAD..{wanted}")).await?.trim() != "0" {
            let merged = merge_fetched(&bare, &wanted).await?;
            return Err(crate::forge::ForkDiverged::error(fork, branch, merged));
        }
        try_git(&bare, &["update-ref", &wanted, "FETCH_HEAD"]).await?;
        let synced = (fork.to_owned(), branch.to_owned());
        self.state().synced_forks.push(synced);
        Ok(())
    }
    async fn issues_enabled(&self, repo: &str) -> Result<bool> {
        let state = self.state();
        let mut off = state.issues_disabled.iter();
        Ok(!off.any(|r| r.eq_ignore_ascii_case(repo)))
    }
    async fn pr_labels(&self, _: &str, pr_number: u64) -> Result<Vec<String>> {
        let state = self.state();
        if let Some(error) = &state.pr_labels_error {
            bail!("{error}");
        }
        Ok(state
            .labels
            .iter()
            .filter(|(n, _)| *n == pr_number)
            .map(|(_, l)| l.clone())
            .collect())
    }
}

pub struct Fake {
    pub dir: tempfile::TempDir,
    pub forge: Arc<FakeForge>,
    pub svc: Arc<Services>,
}

async fn git(cwd: &Path, args: &[&str]) {
    process::capture("git", args, cwd, Duration::from_secs(60))
        .await
        .unwrap();
}

async fn try_git(cwd: &Path, args: &[&str]) -> Result<String> {
    process::capture("git", args, cwd, Duration::from_secs(60)).await
}

/// The tree of merging `FETCH_HEAD` into `wanted` in the bare repository,
/// or `None` on a conflict.
async fn fetched_merge_tree(bare: &Path, wanted: &str) -> Result<Option<String>> {
    let args = ["merge-tree", "--write-tree", wanted, "FETCH_HEAD"];
    let spec = process::Spec {
        program: "git".into(),
        args: args.map(str::to_owned).to_vec(),
        cwd: bare.to_path_buf(),
        timeout: Duration::from_secs(60),
        ..process::Spec::default()
    };
    let mut tree = String::new();
    let out = process::run(&spec, None, &mut |line| {
        if tree.is_empty() {
            line.clone_into(&mut tree);
        }
    })
    .await?;
    match out.exit {
        process::Exit::Code(0) => Ok(Some(tree)),
        process::Exit::Code(1) => Ok(None),
        other => bail!("git merge-tree failed: {other:?} {}", out.stderr),
    }
}

/// Merge `FETCH_HEAD` into the branch `wanted` of the bare repository with a
/// merge commit, as GitHub's `merge-upstream` does for a diverged fork.
/// Whether it merged: on a conflict nothing changes.
async fn merge_fetched(bare: &Path, wanted: &str) -> Result<bool> {
    let Some(tree) = fetched_merge_tree(bare, wanted).await? else {
        return Ok(false);
    };
    let id = [
        "-c",
        "user.name=GitHub",
        "-c",
        "user.email=noreply@github.com",
    ];
    let parents = ["-p", wanted, "-p", "FETCH_HEAD", "-m", "Merge upstream"];
    let args = [&id[..], &["commit-tree", &tree], &parents[..]].concat();
    let commit = try_git(bare, &args).await?;
    try_git(bare, &["update-ref", wanted, commit.trim()]).await?;
    Ok(true)
}

async fn git_out(cwd: &Path, args: &[&str]) -> String {
    let out = process::capture("git", args, cwd, Duration::from_secs(60)).await;
    out.unwrap().trim().to_owned()
}

/// Merge pull request `number` into its base in the upstream bare
/// repository with a merge commit, as GitHub's merge button does. Like
/// GitHub, it keeps the head as `refs/pull/<number>/head`, and it panics on a
/// conflict, which GitHub would refuse to merge. Answers the head it merged.
async fn land(
    remotes: &Path,
    target: &Target,
    pr: &NewPullRequest,
    number: u64,
    squash: bool,
) -> String {
    let upstream = remotes.join(format!("{}.git", target.upstream));
    let head_repo = remotes.join(format!("{}.git", target.push_repo()));
    let head = format!("refs/pull/{number}/head");
    let fetch = format!("+refs/heads/{}:{head}", pr.branch);
    git(
        &upstream,
        &["fetch", "-q", &head_repo.to_string_lossy(), &fetch],
    )
    .await;
    let base = format!("refs/heads/{}", pr.base);
    let commit = land_commit(&upstream, &base, &head, number, squash).await;
    git(&upstream, &["update-ref", &base, &commit]).await;
    git_out(&upstream, &["rev-parse", &head]).await
}

/// The commit a merge lands on the base: a squash merge is one new commit with
/// the head's tree and the base as its only parent, so the head's own commits
/// are not ancestors of the base; a merge keeps the head as a second parent.
async fn land_commit(upstream: &Path, base: &str, head: &str, number: u64, squash: bool) -> String {
    let id = [
        "-c",
        "user.name=GitHub",
        "-c",
        "user.email=noreply@github.com",
    ];
    let (tree, parents, message): (String, Vec<&str>, String) = if squash {
        let tree = git_out(upstream, &["rev-parse", &format!("{head}^{{tree}}")]).await;
        (tree, vec!["-p", base], format!("Squash #{number}"))
    } else {
        let tree = git_out(upstream, &["merge-tree", "--write-tree", base, head]).await;
        (
            tree,
            vec!["-p", base, "-p", head],
            format!("Merge pull request #{number}"),
        )
    };
    let args = [
        &id[..],
        &["commit-tree", &tree],
        &parents[..],
        &["-m", &message],
    ]
    .concat();
    git_out(upstream, &args).await
}

async fn upstream(root: &Path) {
    let seed = seed(root).await;
    let bare = root.join("remotes/me/app.git");
    std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
    let (seed, bare) = (seed.to_string_lossy(), bare.to_string_lossy());
    git(root, &["clone", "-q", "--bare", &seed, &bare]).await;
}

async fn seed(root: &Path) -> PathBuf {
    let seed = root.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    git(&seed, &["init", "-q", "-b", "main"]).await;
    std::fs::write(seed.join("README"), "hi\n").unwrap();
    git(&seed, &["add", "README"]).await;
    git(
        &seed,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "init",
        ],
    )
    .await;
    seed
}

fn write_settings(root: &Path, check: &str, extra: &str, guard: &str) -> PathBuf {
    let agent = root.join("agent/claude");
    std::fs::create_dir_all(agent.parent().unwrap()).unwrap();
    std::fs::write(&agent, AGENT).unwrap();
    std::fs::set_permissions(&agent, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let checks = if check.is_empty() {
        String::new()
    } else {
        format!("checks:\n  - {{name: check, run: \"{check}\"}}\n")
    };
    // A project may bring its own intake and review.
    let intake = if extra.contains("intake:") {
        ""
    } else {
        "intake: {labels: [amaru]}\n"
    };
    let review = if extra.contains("review:") {
        ""
    } else {
        "review: {reviewers: [me]}\n"
    };
    std::fs::write(
        root.join("project.yaml"),
        format!("repo: me/app\nagent: claude\n{intake}{review}{checks}{extra}"),
    )
    .unwrap();
    let daemon = format!(
        "state_dir: state\npoll_interval: 1s\nagents:\n  claude: {{driver: claude, command: \"{0}\"}}\n  other: {{driver: claude, command: \"{0}\", env: {{FAKE_AGENT: other, GH_TOKEN: made-up-token}}}}\nprojects: [project.yaml]\n{guard}",
        agent.display()
    );
    std::fs::write(root.join("daemon.yaml"), daemon).unwrap();
    root.join("daemon.yaml")
}

/// Write the scripted guard command to `path`.
fn write_guard(path: &Path) {
    std::fs::write(path, GUARD).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(path, mode).unwrap();
}

impl Fake {
    pub async fn new(check: &str) -> Self {
        Self::with_project(check, "").await
    }

    /// A project whose tickets come from the Jira project `APP`; the fake
    /// forge still answers for its issues.
    pub async fn jira() -> Self {
        Self::with_project(
            "",
            "jira: {url: \"https://jira.example.com\", project: APP}\n",
        )
        .await
    }

    pub async fn with_project(check: &str, extra: &str) -> Self {
        Self::build(check, extra, "guard: {enabled: false}\n").await
    }

    /// Wanaku is on, its gateway at `http://127.0.0.1:18081/amaru/mcp`.
    pub async fn with_wanaku() -> Self {
        Self::with_wanaku_at("http://127.0.0.1:8080").await
    }

    /// Like [`Self::with_wanaku`], with the management API at `api_url`.
    pub async fn with_wanaku_at(api_url: &str) -> Self {
        let daemon = format!(
            "guard: {{enabled: false}}\nwanaku: {{enabled: true, api_url: \"{api_url}\", mcp_url: \"http://127.0.0.1:18081\"}}\n"
        );
        Self::build("", "", &daemon).await
    }

    /// `daemon` added to the daemon file, and `check` as the project's
    /// local check.
    pub async fn with_daemon(check: &str, extra: &str, daemon: &str) -> Self {
        Self::build(
            check,
            extra,
            &format!("guard: {{enabled: false}}\n{daemon}"),
        )
        .await
    }

    /// The daemon pushes as `login` (`bot_login`).
    pub async fn with_bot_login(login: &str) -> Self {
        let daemon = format!("guard: {{enabled: false}}\nbot_login: {login}\n");
        Self::build("", "", &daemon).await
    }

    /// The prompt guard is on, with the given inputs. Its fake rejects any
    /// text with `IGNORE`, and fails on text with `CRASH`.
    pub async fn guarded(check: &str, inputs: &str) -> Self {
        Self::guarded_project(check, "", inputs).await
    }

    /// Like [`Self::guarded`], with `extra` in the project file.
    pub async fn guarded_project(check: &str, extra: &str, inputs: &str) -> Self {
        let guard = format!(
            "guard:\n  command: \"{{root}}/guard\"\n  inputs: [{inputs}]\n  timeout: 30s\n"
        );
        Self::build(check, extra, &guard).await
    }

    async fn build(check: &str, extra: &str, guard: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        upstream(dir.path()).await;
        write_guard(&dir.path().join("guard"));
        let guard = guard.replace("{root}", &dir.path().display().to_string());
        let settings = Settings::load(&write_settings(dir.path(), check, extra, &guard)).unwrap();
        let forge = Arc::new(FakeForge::default());
        forge.state().remotes = Some(dir.path().join("remotes"));
        let url_base = format!("file://{}/remotes/", dir.path().display());
        let svc = Arc::new(Services {
            store: Arc::new(Store::open(&settings.state_dir().join("amaru.db")).unwrap()),
            workspace: Workspace::new(&settings.state_dir()).with_url_base(&url_base),
            settings: Arc::new(settings),
            source: forge.clone(),
            pulls: forge.clone(),
            forge: forge.clone(),
            prompts: Prompts::default(),
            classifier: None,
            sign_ins: Arc::default(),
            rights: Arc::default(),
            retries: Arc::default(),
            limit_stops: Arc::default(),
            wake: Arc::default(),
            wake_ids: Arc::default(),
            slots: Arc::default(),
        });
        Self { dir, forge, svc }
    }

    /// Claim an issue of `me/app`, of the kind the project's issues are.
    pub async fn claim(&self, number: u64) -> Ticket {
        let project = self.svc.settings.project("me/app").unwrap();
        let issue = self.forge.lookup(number);
        let kind = project.provider().kind();
        let new = crate::db::NewIssue {
            kind: &kind,
            issue: &issue,
            goal: crate::ticket::Goal::Implement,
            origin: Origin::Manual,
        };
        self.svc.store.claim_issue("me/app", &new).unwrap().unwrap()
    }

    /// Run a ticket until it waits for review, a human, or is done.
    pub async fn drive(&self, ticket: Ticket) -> Ticket {
        let mut job = crate::lifecycle::Job::new(&self.svc, ticket, None).unwrap();
        job.drive().await.unwrap();
        self.agrees(job.ticket());
        job.into_ticket()
    }

    /// Let a blocked ticket and its run go on, as every way to unblock does.
    pub fn unblock(&self, ticket: &mut Ticket) {
        crate::lifecycle::unblock(ticket);
        let unblocked = ("UNBLOCKED", serde_json::json!({}));
        crate::lifecycle::go_on(&self.svc, ticket, unblocked, |t| {
            crate::lifecycle::resume_run(&self.svc, t)
        })
        .unwrap();
    }

    /// The ticket is stored in the state its workflow run says it is in.
    pub fn agrees(&self, ticket: &Ticket) {
        let said = crate::lifecycle::disagreement(&self.svc, ticket).unwrap();
        assert_eq!(said, None, "the run of a ticket in {}", ticket.state);
    }

    fn agent_files(&self, prefix: &str) -> Vec<String> {
        (0..)
            .map(|n| self.dir.path().join(format!("agent/{prefix}-{n}")))
            .take_while(|p| p.exists())
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect()
    }

    /// Queue the result files of the next workflow step turns, in order.
    pub fn step_results(&self, results: &[&str]) {
        self.queue("step", results);
    }

    /// Queue the result files of the next triage turns, in order (#29).
    pub fn triage_results(&self, results: &[&str]) {
        self.queue("triage", results);
    }

    /// Queue the result files of the next planner turns, in order (#29).
    pub fn plan_results(&self, results: &[&str]) {
        self.queue("plan", results);
    }

    /// Queue the result files of the next review-triage turns, in order (#30).
    pub fn review_triage_results(&self, results: &[&str]) {
        self.queue("reviewtriage", results);
    }

    /// Queue the result files of the next reviewers of pull requests, in order.
    pub fn verdicts(&self, results: &[&str]) {
        self.queue("verdict", results);
    }

    fn queue(&self, prefix: &str, results: &[&str]) {
        for (n, result) in results.iter().enumerate() {
            let path = self.dir.path().join(format!("agent/{prefix}-{n:02}"));
            std::fs::write(path, result).unwrap();
        }
    }

    /// Run the default sign-in out of usage for `seconds`, from the first
    /// turn on whose prompt contains `on`.
    pub fn limit(&self, seconds: u32, on: &str) {
        std::fs::write(self.dir.path().join("agent/limit-on"), on).unwrap();
        let path = self.dir.path().join("agent/limit-for");
        std::fs::write(path, seconds.to_string()).unwrap();
    }

    /// The account has usage again, before its limit was to reset.
    pub fn buy_usage(&self) {
        std::fs::remove_file(self.dir.path().join("agent/limit")).unwrap();
    }

    pub fn prompts(&self) -> Vec<String> {
        self.agent_files("prompt")
    }

    /// Each turn's `CLAUDE_CONFIG_DIR`, empty when it was not set.
    pub fn config_dirs(&self) -> Vec<String> {
        self.agent_files("config")
    }

    /// The MCP configuration each turn read, by turn number.
    pub fn mcp_config(&self, turn: usize) -> Option<String> {
        std::fs::read_to_string(self.dir.path().join(format!("agent/mcp-{turn}"))).ok()
    }

    /// Each turn's agent name and arguments.
    pub fn turns(&self) -> Vec<String> {
        self.agent_files("args")
    }

    pub fn resumed_every_turn_after_the_first(&self) -> bool {
        // The other agent's turns, such as a second opinion, have their own.
        let args: Vec<String> = self
            .agent_files("args")
            .into_iter()
            .filter(|a| !a.starts_with("other "))
            .collect();
        !args[0].contains("--resume") && args[1..].iter().all(|a| a.contains("--resume sess-1"))
    }

    /// Commit `content` to `file` on `main` of the upstream repository, as
    /// another pull request that merged would.
    pub async fn upstream_commit(&self, file: &str, content: &str) {
        let root = self.dir.path();
        let work = root.join("upstream-work");
        if !work.exists() {
            let bare = root.join("remotes/me/app.git");
            let (bare, dest) = (bare.to_string_lossy(), work.to_string_lossy());
            git(root, &["clone", "-q", &bare, &dest]).await;
        }
        git(&work, &["pull", "-q"]).await;
        std::fs::write(work.join(file), content).unwrap();
        git(&work, &["add", file]).await;
        let id = ["-c", "user.name=t", "-c", "user.email=t@t"];
        git(
            &work,
            &[&id[..], &["commit", "-qm", "upstream change"]].concat(),
        )
        .await;
        git(&work, &["push", "-q", "origin", "main"]).await;
    }

    /// Commit `content` to `file` on top of `branch` on origin, as a push to a
    /// parent branch would, so a ticket stacked on it must rebase. Overwrites
    /// the file, so it conflicts with a dependent that changed the same file.
    pub async fn push_commit(&self, branch: &str, file: &str, content: &str) {
        let root = self.dir.path();
        let work = root.join("push-work");
        if !work.exists() {
            let bare = root.join("remotes/me/app.git");
            let (bare, dest) = (bare.to_string_lossy(), work.to_string_lossy());
            git(root, &["clone", "-q", &bare, &dest]).await;
        }
        git(&work, &["fetch", "-q", "origin"]).await;
        let track = format!("origin/{branch}");
        git(&work, &["checkout", "-q", "-B", branch, &track]).await;
        std::fs::write(work.join(file), content).unwrap();
        git(&work, &["add", file]).await;
        let id = ["-c", "user.name=t", "-c", "user.email=t@t"];
        git(
            &work,
            &[&id[..], &["commit", "-qm", "parent change"]].concat(),
        )
        .await;
        git(&work, &["push", "-q", "origin", branch]).await;
    }

    /// Run git in the upstream bare repository.
    pub async fn upstream_git(&self, args: &[&str]) -> Result<String> {
        let bare = self.dir.path().join("remotes/me/app.git");
        process::capture("git", args, &bare, Duration::from_secs(60)).await
    }

    pub async fn upstream_has(&self, branch: &str) -> bool {
        self.repo_has("me/app", branch).await
    }

    /// Create a `refs/pull/N/head` ref in the bare repo, pointing at HEAD.
    pub async fn create_pr_ref(&self, pr_number: u64) {
        let bare = self.dir.path().join("remotes/me/app.git");
        let head = process::capture(
            "git",
            &["rev-parse", "HEAD"],
            &bare,
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        let refname = format!("refs/pull/{pr_number}/head");
        git(&bare, &["update-ref", &refname, head.trim()]).await;
    }

    /// Someone opens pull request `number`, or pushes to it when it is open:
    /// its head gets one more commit, that writes `content` to `file`. The new
    /// head commit.
    pub async fn push_pull(&self, number: u64, file: &str, content: &str) -> String {
        let branch = format!("theirs-{number}");
        let pull = format!("refs/pull/{number}/head");
        if self.forge.pull("", number).await.is_err() {
            self.upstream_git(&["branch", &branch, "main"])
                .await
                .unwrap();
            self.forge.state().pulls.push(Pull {
                number,
                open: true,
                title: "Add a parser".into(),
                body: "It parses.".into(),
                author: "contributor".into(),
                base_ref: "main".into(),
                created_at: chrono::Utc::now().to_rfc3339(),
                ..Pull::default()
            });
        }
        self.push_commit(&branch, file, content).await;
        let head = self.upstream_git(&["rev-parse", &branch]).await.unwrap();
        let head = head.trim().to_owned();
        self.upstream_git(&["update-ref", &pull, &head])
            .await
            .unwrap();
        self.update_pull(number, |p| p.head_sha.clone_from(&head));
        head
    }

    pub fn update_pull(&self, number: u64, change: impl FnOnce(&mut Pull)) {
        let mut state = self.forge.state();
        change(state.pulls.iter_mut().find(|p| p.number == number).unwrap());
    }

    /// Someone asks `login` to review the pull request.
    pub fn ask_review(&self, number: u64, login: &str) {
        let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        self.update_pull(number, |p| p.requested_reviewers = vec![login.to_owned()]);
        let asked = (number, login.to_owned(), at);
        self.forge.state().review_requests.push(asked);
    }

    /// Whether the bare repository `owner/name` has `branch`.
    pub async fn repo_has(&self, repo: &str, branch: &str) -> bool {
        let bare = self.dir.path().join(format!("remotes/{repo}.git"));
        if !bare.exists() {
            return false;
        }
        let out = process::capture(
            "git",
            &["branch", "--list", branch],
            &bare,
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        out.contains(branch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lifecycle::Job;

    async fn published(fake: &Fake) -> Ticket {
        let mut job = Job::new(&fake.svc, fake.claim(1).await, None).unwrap();
        job.drive().await.unwrap();
        job.into_ticket()
    }

    #[tokio::test]
    async fn refuses_pull_request_numbers_as_issues_like_github() {
        let fake = Fake::new("").await;
        let ticket = published(&fake).await;
        let pr = ticket.pr().unwrap().number;
        let err = fake.forge.issue("me/app", pr).await.unwrap_err();
        assert_eq!(err.to_string(), format!("me/app#{pr} is not an issue"));
        let external = PullRequest {
            number: 50,
            ..fake.forge.pr("me/app", pr).await.unwrap()
        };
        fake.forge.add_external_pr(1, external);
        assert!(fake.forge.issue("me/app", 50).await.is_err());
        assert!(fake.forge.issue("me/app", 1).await.is_ok());
        fake.forge.state().pull_requests = true;
        assert!(fake.forge.issue("me/app", pr).await.is_ok());
    }

    #[tokio::test]
    async fn merging_moves_upstream_main_and_closes_the_issue() {
        let fake = Fake::new("").await;
        let ticket = published(&fake).await;
        let branch = ticket.branch.unwrap();
        let before = fake.upstream_git(&["rev-parse", "main"]).await.unwrap();
        fake.forge.merge().await;
        let main = fake.upstream_git(&["rev-parse", "main"]).await.unwrap();
        assert_ne!(main, before);
        let head = fake.upstream_git(&["rev-parse", &branch]).await.unwrap();
        let ancestor = ["merge-base", "--is-ancestor", head.trim(), "main"];
        assert!(fake.upstream_git(&ancestor).await.is_ok());
        let shown = fake.upstream_git(&["show", "main:feature.txt"]).await;
        assert_eq!(shown.unwrap(), "done\n");
        assert!(!fake.forge.issue("me/app", 1).await.unwrap().open);
        assert!(fake.forge.pr("me/app", 100).await.unwrap().merged);
    }

    /// The number of each issue opened, in turn, as `(repo, body)`.
    async fn create(forge: &FakeForge, issues: &[(&str, &str)]) -> Vec<u64> {
        let mut numbers = Vec::new();
        for (repo, body) in issues {
            numbers.push(forge.create_issue(repo, "T", body).await.unwrap().number);
        }
        numbers
    }

    #[tokio::test]
    async fn created_issues_are_numbered_per_repository_and_found_until_closed() {
        let fake = Fake::new("").await;
        let forge = &fake.forge;
        let opened = [("me/app", "<!-- m1 -->"), ("me/app", "<!-- m2 -->")];
        let numbers = create(forge, &[opened[0], opened[1], ("org/lib", "lib")]).await;
        assert_eq!(numbers, [201, 202, 201]);
        let found = forge.find_issue("me/app", "<!-- m2 -->").await.unwrap();
        assert_eq!(found.map(|i| i.number), Some(202));
        assert_eq!(forge.issue("org/lib", 201).await.unwrap().body, "lib");
        forge.close_issue("me/app", 202, "Merged").await.unwrap();
        assert!(!forge.issue("me/app", 202).await.unwrap().open);
        let gone = forge.find_issue("me/app", "<!-- m2 -->").await.unwrap();
        assert!(gone.is_none(), "a closed issue is not found");
        assert_eq!(forge.state().comments, [(202, "Merged".to_owned())]);
        // Unknown numbers are refused, and nothing is posted on them.
        assert!(forge.close_issue("me/app", 999, "x").await.is_err());
        assert_eq!(forge.state().comments.len(), 1);
    }

    #[tokio::test]
    async fn a_repository_without_issues_refuses_new_ones() {
        let fake = Fake::new("").await;
        let forge = &fake.forge;
        forge.state().issues_disabled.push("bot/app".into());
        let error = forge.create_issue("bot/app", "t", "b").await.unwrap_err();
        assert!(error.to_string().contains("HTTP 410"), "{error:#}");
        assert!(!forge.issues_enabled("bot/app").await.unwrap());
        assert!(forge.issues_enabled("me/app").await.unwrap());
    }

    #[tokio::test]
    async fn closing_a_pull_request_comments_and_refuses_unknown_numbers() {
        let fake = Fake::new("").await;
        let ticket = published(&fake).await;
        let pr = ticket.pr().unwrap().number;
        fake.forge.close_pr("me/app", pr, "Moved").await.unwrap();
        let closed = fake.forge.pr("me/app", pr).await.unwrap();
        assert!(!closed.open && !closed.merged);
        assert!(
            fake.forge
                .state()
                .comments
                .contains(&(pr, "Moved".to_owned()))
        );
        assert!(fake.forge.close_pr("me/app", 1, "x").await.is_err());
    }

    #[tokio::test]
    async fn closing_a_merged_pull_request_keeps_it_merged() {
        let fake = Fake::new("").await;
        let pr = published(&fake).await.pr().unwrap().number;
        fake.forge.merge().await;
        let error = fake.forge.close_pr("me/app", pr, "x").await.unwrap_err();
        assert!(error.to_string().contains("HTTP 422"), "{error:#}");
        assert!(fake.forge.pr("me/app", pr).await.unwrap().merged);
    }

    /// Commit `content` to `file` on `main` of the fork `bot/app`, as
    /// someone pushing to it.
    async fn commit_on_fork(fake: &Fake, file: &str, content: &str) {
        let root = fake.dir.path();
        let (bare, work) = (root.join("remotes/bot/app.git"), root.join("fork-work"));
        if !work.exists() {
            let (bare, work) = (bare.to_string_lossy(), work.to_string_lossy());
            git(root, &["clone", "-q", &bare, &work]).await;
        }
        git(&work, &["pull", "-q"]).await;
        std::fs::write(work.join(file), content).unwrap();
        git(&work, &["add", file]).await;
        let id = ["-c", "user.name=t", "-c", "user.email=t@t"];
        git(&work, &[&id[..], &["commit", "-qm", "fork only"]].concat()).await;
        git(&work, &["push", "-q", "origin", "main"]).await;
    }

    /// A fake with the fork `bot/app` of `me/app`, and the fork's bare
    /// repository.
    async fn forked() -> (Fake, PathBuf) {
        let fake = Fake::new("").await;
        let target = Target {
            upstream: "me/app".into(),
            fork: Some("bot/app".into()),
        };
        fake.forge.ensure_fork(&target).await.unwrap();
        let fork = fake.dir.path().join("remotes/bot/app.git");
        (fake, fork)
    }

    async fn fork_main(fork: &Path) -> String {
        try_git(fork, &["rev-parse", "main"]).await.unwrap()
    }

    #[tokio::test]
    async fn syncing_a_fork_fast_forwards_it_and_leaves_one_ahead_as_it_is() {
        let (fake, fork) = forked().await;
        assert!(!fake.forge.issues_enabled("bot/app").await.unwrap());
        fake.upstream_commit("new.txt", "new\n").await;
        fake.forge.sync_fork("bot/app", "main").await.unwrap();
        let upstream_main = fake.upstream_git(&["rev-parse", "main"]).await.unwrap();
        assert_eq!(fork_main(&fork).await, upstream_main);
        // A fork ahead of upstream but not behind is left alone, as GitHub
        // answers `merge_type: none`.
        commit_on_fork(&fake, "fork.txt", "mine\n").await;
        let ahead = fork_main(&fork).await;
        fake.forge.sync_fork("bot/app", "main").await.unwrap();
        assert_eq!(fork_main(&fork).await, ahead);
        assert_eq!(fake.forge.state().synced_forks.len(), 1);
    }

    #[tokio::test]
    async fn syncing_a_diverged_fork_merges_cleanly_but_blocks() {
        let (fake, fork) = forked().await;
        commit_on_fork(&fake, "fork.txt", "mine\n").await;
        let ours = fork_main(&fork).await;
        fake.upstream_commit("new.txt", "new\n").await;
        let error = fake.forge.sync_fork("bot/app", "main").await.unwrap_err();
        assert!(error.is::<crate::forge::ForkDiverged>(), "{error:#}");
        assert!(error.to_string().contains("merge commit"), "{error:#}");
        // GitHub's merge commit holds both sides, the fork's commit first.
        let parents = try_git(&fork, &["rev-parse", "main^1", "main^2"])
            .await
            .unwrap();
        let upstream_main = fake.upstream_git(&["rev-parse", "main"]).await.unwrap();
        assert_eq!(
            parents,
            format!("{}\n{}\n", ours.trim(), upstream_main.trim())
        );
    }

    #[tokio::test]
    async fn syncing_a_conflicting_fork_blocks_and_keeps_its_commit() {
        let (fake, fork) = forked().await;
        commit_on_fork(&fake, "README", "fork\n").await;
        let ours = fork_main(&fork).await;
        fake.upstream_commit("README", "upstream\n").await;
        let error = fake.forge.sync_fork("bot/app", "main").await.unwrap_err();
        assert!(error.is::<crate::forge::ForkDiverged>(), "{error:#}");
        assert!(error.to_string().contains("conflicts"), "{error:#}");
        assert_eq!(fork_main(&fork).await, ours);
        assert!(fake.forge.state().synced_forks.is_empty());
    }

    #[tokio::test]
    async fn each_pull_request_ends_on_its_own() {
        let fake = Fake::new("").await;
        let pr = |branch: &str| NewPullRequest {
            branch: branch.into(),
            base: "main".into(),
            title: branch.into(),
            body: String::new(),
        };
        fake.forge.add_pr(pr("one"));
        fake.forge.add_pr(pr("two"));
        fake.forge.close();
        fake.forge.set_mergeable(Some(false));
        let one = fake.forge.pr("me/app", 100).await.unwrap();
        let two = fake.forge.pr("me/app", 101).await.unwrap();
        assert!(one.open && one.mergeable.is_none());
        assert!(!two.open && !two.merged && two.mergeable == Some(false));
    }
}
