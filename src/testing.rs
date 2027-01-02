//! Test doubles shared by the lifecycle and scheduler tests: an in-memory
//! forge, a scripted agent CLI, local git remotes, and a `MemorySite` that
//! stores files in a `HashMap` instead of on disk.

use crate::{
    changes::{Notice, Reader},
    db::Store,
    forge::{
        Build, BuildResult, CiRun, CiStatus, FailedJob, Feedback, Forge, ForkError, Identity,
        Issue, IssueComment, Merged as MergedAs, NewPullRequest, NewReview, NotAnIssue,
        OpenedIssue, Pull, PullCommit, PullRequest, Reaction, Received, RefKind, Refused,
        Repository, ResolvedRef, Rights, Selector, Submitted, Target, TicketSource, Verdict,
        body_closes, pr_addresses,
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
  if [ -f "$dir/signed-out" ] || [ -f "$dir/signed-out-${FAKE_AGENT:-claude}" ] || [ -f "$CLAUDE_CONFIG_DIR/signed-out" ]; then echo "Not logged in"; exit 1; fi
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
  sleep 120
fi
# Runs a tool, and is signed out then.
if [ -f "$dir/sign-out-midway" ]; then
  rm "$dir/sign-out-midway"; touch "$dir/signed-out"
  echo '{"type":"system","subtype":"init","session_id":"sess-1"}'
  echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"make"}}]}}'
  echo "Not logged in" >&2; exit 1
fi
# Runs a tool and then hangs, on the prompt that has `hang-on`: once.
if [ -f "$dir/hang-on" ] && printf '%s' "$prompt" | grep -qF -- "$(cat "$dir/hang-on")"; then
  rm "$dir/hang-on"
  echo '{"type":"system","subtype":"init","session_id":"sess-hung"}'
  echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"make"}}]}}'
  sleep 120
fi
while [ -f "$dir/hold" ]; do sleep 0.1; done
# As many turns as `crashes` has lines end before the agent does anything.
if [ -s "$dir/crashes" ]; then
  # Not `sed -i`: BSD sed on macOS reads its next argument as a backup suffix.
  tail -n +2 "$dir/crashes" > "$dir/crashes.tmp"; mv "$dir/crashes.tmp" "$dir/crashes"
  echo '{"type":"system","subtype":"init","session_id":"sess-crashed"}'
  echo '{"type":"result","is_error":true,"result":"API unreachable","session_id":"sess-crashed"}'; exit 1
fi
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
# The first turn of the second runtime fails before it does anything: once.
if [ -f "$dir/fail-other" ] && [ "${FAKE_AGENT:-claude}" = other ]; then
  rm "$dir/fail-other"; echo '{"type":"result","is_error":true,"result":"API overloaded"}'; exit 2
fi
if [ -f "$dir/fail" ]; then
  echo '{"type":"result","is_error":true,"result":"API overloaded","session_id":"sess-1"}'; exit 2
fi
c() { git -c user.name=agent -c user.email=agent@example.com "$@"; }
# Whether the sentinel file `$1` is there for a runtime other than `other`: the
# weaker agent of an effort climb (#31) insists where the stronger one does not.
weak() { [ -f "$dir/$1" ] && [ "${FAKE_AGENT:-claude}" != other ]; }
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
  *"took it back, because it conflicts"*) if [ -f "$dir/block" ]; then cp "$dir/block" .amaru/result.json; else
      cp .amaru/context/*.md "$dir/"
      cmd=$(printf '%s' "$prompt" | sed -n 's/.*Amaru ran `git \([^`]*\)`.*/\1/p' | head -n1)
      c $cmd >/dev/null 2>&1; n=0
      while [ -e "$(c rev-parse --git-path CHERRY_PICK_HEAD)" ] && [ $n -lt 20 ]; do
        for f in $(c diff --name-only --diff-filter=U); do echo adapted > "$f"; c add "$f"; done
        GIT_EDITOR=true c cherry-pick --continue >/dev/null 2>&1; n=$((n+1))
      done
      echo '{"contract":2,"outcome":"completed","summary":"Adapted the parser"}' > .amaru/result.json
    fi ;;
  *'"contract": 2'*) d=$(which_diff)
    if [ -n "$d" ]; then files=$(diff_change "$d")
      echo "{\"contract\":2,\"outcome\":\"completed\",\"summary\":\"Made the change\",\"files\":$files}" > .amaru/result.json
    else if [ ! -f "$dir/no-commit" ] && [ ! -f "$dir/no-step-commit" ]; then echo step >> feature.txt; c add feature.txt; c commit -qm step; fi
      next=$(ls "$dir"/step-* 2>/dev/null | sort | head -n 1)
      if weak weak-insists-step; then cp "$dir/weak-insists-step" .amaru/result.json
      elif [ -n "$next" ]; then cp "$next" .amaru/result.json; rm "$next"
      else echo '{"contract":2,"outcome":"completed","summary":"Did the step"}' > .amaru/result.json; fi
    fi ;;
  *"did not accept your report"*) answer=$(ls "$dir"/challenge-* 2>/dev/null | sort | head -n 1)
    if [ -n "$answer" ]; then cp "$answer" .amaru/result.json; rm "$answer"
    elif weak weak-insists; then cp "$dir/weak-insists" .amaru/result.json
    elif [ -f "$dir/insist" ]; then cp "$dir/block" .amaru/result.json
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
    if weak weak-insists; then cp "$dir/weak-insists" .amaru/result.json
    elif [ -f "$dir/guided-result" ]; then cp "$dir/guided-result" .amaru/result.json; rm "$dir/guided-result"
    else echo '{"status":"done","summary":"Followed the guidance"}' > .amaru/result.json; fi ;;
  *"You are analyzing issue"*) if [ ! -f "$dir/no-analysis" ]; then printf 'Root cause: the parser.\n' > .amaru/analysis.md; fi
    echo '{"status":"done","summary":"Analyzed"}' > .amaru/result.json ;;
  *"think a topic through"*) echo '{"status":"done","summary":"Shared some thoughts"}' > .amaru/result.json ;;
  *"You are writing tests"*) echo tested >> tests.txt; c add tests.txt; c commit -qm tests
    echo '{"status":"done","summary":"Added the tests","complete":true}' > .amaru/result.json ;;
  *"Continue your work on "*) echo more >> feature.txt; c add feature.txt; c commit -qm more
    echo '{"status":"done","summary":"Finished","complete":true}' > .amaru/result.json ;;
  *"You are working on issue"*|*"You are working on failed CI run"*) d=$(which_diff)
    if [ -n "$d" ]; then files=$(diff_change "$d")
      echo "{\"status\":\"done\",\"summary\":\"Made the change\",\"complete\":true,\"files\":$files}" > .amaru/result.json
    else
      if [ ! -f "$dir/no-commit" ]; then echo done >> feature.txt; c add feature.txt; c commit -qm feature; fi
      if [ -f "$dir/mute" ]; then rm "$dir/mute"
      elif [ -f "$dir/report-blocked" ]; then echo '{"status":"blocked","summary":"Needs a product decision","blocker":{"kind":"decision","detail":"Choose the API"}}' > .amaru/result.json
      elif weak weak-insists; then cp "$dir/weak-insists" .amaru/result.json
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
  *"project check"*) if [ -f "$dir/weak-cannot-fix" ] && [ "${FAKE_AGENT:-claude}" != other ]; then
      echo '{"status":"done","summary":"Tried but could not fix the check"}' > .amaru/result.json
    else touch fixed.txt; c add fixed.txt; c commit -qm fix
      if [ -f "$dir/fix-result" ]; then cp "$dir/fix-result" .amaru/result.json; rm "$dir/fix-result"
      else echo '{"status":"done","summary":"Fixed"}' > .amaru/result.json; fi
    fi ;;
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
  *"You are merging the work"*) if [ -f "$dir/redo-merge" ]; then
      c merge --abort; echo both > clash.txt; c add clash.txt; c commit -qm "by hand"
    elif [ ! -f "$dir/leave-merge" ]; then
      for f in $(c diff --name-only --diff-filter=U); do echo both > "$f"; c add "$f"; done
      c commit -q --no-edit
    fi
    if [ -f "$dir/merge-doubt" ]; then echo '{"status":"blocked","summary":"The sides contradict each other; kept the first","blocker":{"kind":"decision","detail":"Check the merge","tried":["both"]}}' > .amaru/result.json
    elif [ ! -f "$dir/merge-no-result" ]; then echo '{"status":"done","summary":"Merged the parents"}' > .amaru/result.json; fi ;;
  *"Rebase"*) cmd=$(printf '%s' "$prompt" | sed -n 's/.*run `git \([^`]*\)`.*/\1/p' | head -n1)
    [ -z "$cmd" ] && cmd="rebase upstream/main"
    if [ -f "$dir/merge-instead" ]; then c merge -q --no-edit upstream/main
    elif ! c $cmd >/dev/null 2>&1 && [ ! -f "$dir/half-rebase" ]; then
      echo both > feature.txt; c add feature.txt; GIT_EDITOR=true c rebase --continue >/dev/null
    fi
    if [ -f "$dir/rebase-stuck" ]; then rm "$dir/rebase-stuck"
      echo '{"status":"blocked","summary":"Stuck","blocker":{"kind":"access","detail":"Add the token"}}' > .amaru/result.json
    else echo '{"status":"done","summary":"Rebased"}' > .amaru/result.json; fi ;;
  *"received this feedback"*) if [ ! -f "$dir/no-change" ]; then echo renamed > feature.txt; c commit -qam rename; fi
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
    /// The head commit: the one it merged at, as GitHub keeps naming it after
    /// the branch moves on or goes, or the one a test pushed
    /// (`FakeForge::set_head`). `None` reads as `abc`.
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
    /// When set, the repository the runs of `ci_runs` belong to: `ci_run` and
    /// `rerun_failed_jobs` find none of them in another, as GitHub does.
    pub ci_runs_repo: Option<String>,
    /// The newest run of each workflow on the base branch. Their status is
    /// here and not in `ci_runs`.
    pub builds: Vec<Build>,
    /// What `build` says of runs that `builds` does not list; `None` for one
    /// that was cancelled. It does not find any other.
    pub own_builds: std::collections::BTreeMap<u64, Option<Build>>,
    /// The files `file` knows, by repository and path.
    pub files: std::collections::BTreeMap<(String, String), Vec<u8>>,
    /// Calls to `builds`.
    pub build_reads: usize,
    /// What `failed_jobs` gives for any run.
    pub failed_jobs: Vec<FailedJob>,
    /// What `failed_jobs` says of a connection that is gone instead.
    pub logs_outage: Option<&'static str>,
    /// The error that `builds` gives instead: a status of GitHub's, or any other.
    pub builds_error: Option<(Option<u16>, &'static str)>,
    /// Issues opened by the daemon, by number.
    pub issues_opened: Vec<u64>,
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
    /// While the network is down, what `gh` says: what a job or a poll asks
    /// first fails with it.
    pub outage: Option<&'static str>,
    /// The calls that run out of time: `ensure_fork`, `login`.
    pub slow: Vec<&'static str>,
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
    /// Who submitted each of `reviews`.
    pub review_authors: Vec<String>,
    /// Who posted each of `pr_comments`.
    pub comment_authors: Vec<String>,
    /// The error a review with a verdict fails with, as GitHub's 422 for an
    /// account that may only comment.
    pub verdict_error: Option<String>,
    /// The error a review of a commit that is not the newest one fails with, as
    /// after a force push.
    pub commit_error: Option<String>,
    /// The error a review with comments on lines fails with, as GitHub's 422
    /// for a line that the diff does not show.
    pub line_error: Option<String>,
    /// Issues opened, as their title and body: the first is number 501.
    pub opened_issues: Vec<(String, String)>,
    /// The error `create_issue` fails with, as for a tracker without a token.
    pub create_issue_error: Option<String>,
    /// Line comments that were deleted: nobody can reply in their thread.
    pub deleted_comments: Vec<String>,
    /// What `submitted_reviews` and `feedback` give as the reviews.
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
    /// The account on a tracker of its own, such as Jira.
    pub tracker_login: Option<String>,
    /// The login the forge acts as; `login` fails without one.
    pub login: Option<String>,
    /// Calls to `login`.
    pub login_calls: usize,
    /// GitHub accounts that no longer exist, besides `nobody`.
    pub gone_logins: Vec<String>,
    /// When set, `repo_access` waits for a permit before it answers, so a
    /// test can hold one access check while another runs.
    pub access_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// Calls to `repo_access` waiting at the gate, or past it.
    pub access_waits: usize,
    /// How many of the next reads of a pull request fail, as GitHub's 502.
    pub pr_failures: usize,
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
    /// Descriptions written over an open pull request's, as `(pr_number, body)`.
    pub body_edits: Vec<(u64, String)>,
    /// The error `edit_pr_body` fails with, as when GitHub answers 502.
    pub body_edit_error: Option<String>,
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
    /// When set, `issue` waits for a permit before it answers, so a test can
    /// act in the middle of a poll.
    pub issue_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// Calls to `issue` that came to the gate.
    pub issue_waits: usize,
    /// The commits of `pulls`, by pull request, oldest first.
    pub pull_commits: Vec<(u64, PullCommit)>,
    /// Calls to `add_label` waiting at the gate, or past it.
    pub label_waits: usize,
    /// Repositories with their issues turned off: `create_issue` and
    /// `open_issue` refuse them with a 410 and `issues_enabled` says so, as
    /// GitHub does. `ensure_fork` adds
    /// the forks it makes, which GitHub creates without issues.
    pub issues_disabled: Vec<String>,
    /// Issues of another repository than the project's, such as its fork,
    /// with their repository. `eligible`, `issue` and `close_issue` for a
    /// repository that has any read only these there, so that its `#1` is
    /// not the project's `#1` in `issues`.
    pub repo_issues: Vec<(String, Issue)>,
    /// Pull requests of another repository than the project's, such as its
    /// fork: `issue` refuses their numbers and `resolve` names them pull
    /// requests, as GitHub does.
    pub repo_prs: Vec<(String, u64)>,
    /// Every comment on an issue or pull request, with its repository.
    pub commented: Vec<(String, u64, String)>,
    /// Fork branches `sync_fork` brought up to upstream, as `(fork, branch)`.
    pub synced_forks: Vec<(String, String)>,
    /// Calls that fail once, as a daemon that stops at that point sees it:
    /// `open_pr`, `close_pr`, `comment`, `open_issue` and `close_issue` fail before they
    /// act, `open_pr:after`, `close_pr:after`, `comment:after` and
    /// `open_issue:after` after (the answer was lost). The comment `close_pr`
    /// posts fails with `close_pr`.
    pub fail_once: Vec<&'static str>,
    /// Issues that refuse comments, as GitHub refuses them on a locked one.
    pub locked_issues: Vec<(String, u64)>,
}

/// A pull request the forge knows about, opened outside Amaru, with the title
/// and body [`pr_addresses`] matches against.
#[derive(Clone, Debug)]
pub struct ExternalPr {
    pub title: String,
    pub body: String,
    pub pr: PullRequest,
}

impl ForgeState {
    /// Why the forge does not take `review`, as set by a test.
    /// GitHub's refusal of a verdict from the account that opened the pull
    /// request: one of Amaru's own, from the bot's account.
    fn own_verdict(&self, pr: u64, review: &NewReview, me: Option<&str>) -> Option<String> {
        let me = me?;
        let theirs = self
            .pulls
            .iter()
            .find(|p| p.number == pr)
            .map(|p| p.author.clone());
        let ours = usize::try_from(pr.checked_sub(100)?)
            .ok()
            .filter(|i| *i < self.prs.len());
        let author = theirs.or_else(|| ours.map(|_| self.pr_author.clone()))?;
        let own = author.eq_ignore_ascii_case(me) && review.verdict != Verdict::Comment;
        own.then(|| "Review Can not approve your own pull request".to_owned())
    }

    fn refusal(&self, pr: u64, review: &NewReview) -> Option<String> {
        let decides = review.verdict != Verdict::Comment;
        let newest = |p: &Pull| p.number != pr || p.head_sha == review.commit;
        let old = !self.pulls.iter().all(newest);
        let verdict = self.verdict_error.as_ref().filter(|_| decides);
        let commit = self.commit_error.as_ref().filter(|_| old);
        let line = self.line_error.as_ref();
        let line = line.filter(|_| !review.comments.is_empty());
        verdict.or(commit).or(line).cloned()
    }
}

/// GitHub in memory. Copies made with [`FakeForge::acting_as`] share its state
/// and act as another account.
#[derive(Debug, Default)]
pub struct FakeForge {
    state: Arc<Mutex<ForgeState>>,
    /// The login this copy acts as, instead of `ForgeState::login`.
    acting_as: Option<String>,
}

impl FakeForge {
    /// Put a file in a repository, for `file`.
    pub fn put_file(&self, repo: &str, path: &str, file: Vec<u8>) {
        let key = (repo.to_lowercase(), path.to_owned());
        self.state().files.insert(key, file);
    }

    pub fn state(&self) -> MutexGuard<'_, ForgeState> {
        self.state.lock().unwrap()
    }

    /// The same GitHub, as the account `login`: a second account that posts
    /// reviews.
    pub fn acting_as(&self, login: &str) -> Self {
        Self {
            state: Arc::clone(&self.state),
            acting_as: Some(login.to_owned()),
        }
    }

    /// Who this copy acts as.
    fn me(&self, state: &ForgeState) -> Option<String> {
        self.acting_as.clone().or_else(|| state.login.clone())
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
    /// Name the head commit of the latest pull request, as a push moves it.
    pub fn set_head(&self, sha: &str) {
        let index = self.latest();
        self.state().pr_states[index].merged_head = Some(sha.into());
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
    /// Open an issue on another repository than the project's: see
    /// `ForgeState::repo_issues`.
    pub fn add_repo_issue(&self, repo: &str, number: u64, title: &str) {
        let issue = Issue {
            number,
            title: title.into(),
            body: "Please add it".into(),
            open: true,
            ..Issue::default()
        };
        self.state().repo_issues.push((repo.to_owned(), issue));
    }
    pub fn add_repo_pr(&self, repo: &str, number: u64) {
        self.state().repo_prs.push((repo.to_owned(), number));
    }
    fn is_repo_pr(&self, repo: &str, number: u64) -> bool {
        let state = self.state();
        let mut prs = state.repo_prs.iter();
        prs.any(|(r, n)| r.eq_ignore_ascii_case(repo) && *n == number)
    }
    /// The issues of `repo` when it is another repository than the
    /// project's: see `ForgeState::repo_issues`.
    fn other_repo(&self, repo: &str) -> Option<Vec<Issue>> {
        let state = self.state();
        let mut found = state.repo_issues.iter();
        let mine: Vec<Issue> = found
            .by_ref()
            .filter(|(r, _)| r.eq_ignore_ascii_case(repo))
            .map(|(_, i)| i.clone())
            .collect();
        (!mine.is_empty()).then_some(mine)
    }
    /// What `issue` answers for `number` of another repository than the
    /// project's, `None` for the project's.
    fn repo_issue(&self, repo: &str, number: u64) -> Option<Result<Issue>> {
        if self.is_repo_pr(repo, number) {
            return Some(Err(NotAnIssue(format!("{repo}#{number}")).into()));
        }
        let issues = self.other_repo(repo)?;
        let issue = issues.into_iter().find(|i| i.number == number);
        Some(issue.with_context(|| format!("{repo}#{number}: Not Found (HTTP 404)")))
    }
    /// The comments on `repo`'s issue or pull request `number`.
    pub fn comments_on(&self, repo: &str, number: u64) -> Vec<String> {
        let state = self.state();
        let on = state.commented.iter();
        on.filter(|(r, n, _)| r.eq_ignore_ascii_case(repo) && *n == number)
            .map(|(_, _, c)| c.clone())
            .collect()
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
            // A reporter, so a comment the tests add as "alice" is trusted
            // (the reporter), the way the lifecycle now filters comments.
            author: "alice".into(),
            ..Issue::default()
        })
    }
    /// Mark a pull request the forge knows closed without merging it.
    /// Fail `call` if a test asked it to fail once.
    fn fault(&self, call: &str) -> Result<()> {
        let mut state = self.state();
        if let Some(at) = state.fail_once.iter().position(|c| *c == call) {
            state.fail_once.remove(at);
            bail!("{call} failed (HTTP 502)");
        }
        Ok(())
    }
    /// Whether the pull request at `index` is in `repo`, as GitHub numbers
    /// each repository's own: one Amaru opened is in its target's upstream,
    /// one added by a test in any repository.
    fn in_repo(&self, index: usize, repo: &str) -> bool {
        let state = self.state();
        let target = state.pr_states.get(index).and_then(|s| s.target.as_ref());
        target.is_none_or(|t| t.upstream.eq_ignore_ascii_case(repo))
    }
    /// The index of pull request `number` among those Amaru opened, if it is
    /// one; Not Found when it is one, but not in `repo`.
    fn own_index(&self, repo: &str, number: u64) -> Result<Option<usize>> {
        let index = number
            .checked_sub(100)
            .and_then(|i| usize::try_from(i).ok());
        if let Some(index) = index.filter(|i| *i < self.state().prs.len()) {
            anyhow::ensure!(
                self.in_repo(index, repo),
                "{repo}#{number}: Not Found (HTTP 404)"
            );
        }
        Ok(index)
    }
    fn close_known_pr(&self, repo: &str, number: u64) -> Result<()> {
        let index = self.own_index(repo, number)?;
        let mut state = self.state();
        let own = index.filter(|i| *i < state.pr_states.len());
        if let Some(index) = own {
            let ending = &mut state.pr_states[index].ending;
            if *ending == Ending::Merged {
                return Err(merged_refusal(repo, number));
            }
            *ending = Ending::Closed;
            return Ok(());
        }
        if let Some(pull) = state.pulls.iter_mut().find(|p| p.number == number) {
            pull.open = false;
            return Ok(());
        }
        let external = state.external_prs.iter_mut();
        let Some(external) = external.into_iter().find(|e| e.pr.number == number) else {
            return Err(not_found());
        };
        if external.pr.merged {
            return Err(merged_refusal(repo, number));
        }
        external.pr.open = false;
        Ok(())
    }
    /// GitHub's 410 for a repository with its issues turned off, which
    /// refuses an issue whichever call opens it.
    fn take_issues(&self, repo: &str) -> Result<()> {
        let state = self.state();
        let mut off = state.issues_disabled.iter();
        if off.any(|r| r.eq_ignore_ascii_case(repo)) {
            let message = format!("Issues are disabled for {repo} (HTTP 410)");
            return Err(crate::forge::Refused {
                status: 410,
                message,
            }
            .into());
        }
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
            body: pr.body.clone(),
        }
    }
    /// One of `ForgeState::pulls`, as a pull request to follow.
    fn their_pr(&self, number: u64) -> Option<PullRequest> {
        let state = self.state();
        let pull = state.pulls.iter().find(|p| p.number == number)?.clone();
        // As GitHub counts them; the feedback is of every pull request here.
        let lines = state
            .feedback
            .iter()
            .filter(|f| f.kind == crate::forge::FeedbackKind::LineComment);
        let review_comments = lines.count() as u64;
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
            review_comments,
            requested_reviewers: pull.requested_reviewers,
            body: pull.body,
        })
    }
    /// A pull request someone opened (`push_pull`), with the title its author
    /// wrote, as GitHub resolves it.
    fn their_ref(&self, number: u64) -> Option<ResolvedRef> {
        let state = self.state();
        let p = state.pulls.iter().find(|p| p.number == number)?;
        Some(ResolvedRef {
            kind: RefKind::PullRequest,
            title: p.title.clone(),
            author: p.author.clone(),
            open: p.open,
            ..Default::default()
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
            None if state.external_prs.iter().any(|e| e.pr.number == number) => {
                (RefKind::PullRequest, "Theirs".into(), "alice".into(), true)
            }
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

/// GitHub's 422 for a change to the state of a merged pull request.
fn merged_refusal(repo: &str, number: u64) -> anyhow::Error {
    let message = format!(
        "{repo}#{number}: state cannot be changed. The pull request has been merged. (HTTP 422)"
    );
    crate::forge::Refused {
        status: 422,
        message,
    }
    .into()
}

#[async_trait]
impl TicketSource for FakeForge {
    async fn eligible(&self, repo: &str, _: &Selector) -> Result<Vec<Issue>> {
        if let Some(issues) = self.other_repo(repo) {
            return Ok(issues.into_iter().filter(|i| i.open).collect());
        }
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
        let gate = {
            let mut state = self.state();
            state.issue_waits += usize::from(state.issue_gate.is_some());
            state.issue_gate.clone()
        };
        if let Some(gate) = gate {
            gate.acquire().await?.forget();
        }
        self.state().connected()?;
        if self.state().missing.contains(&number) {
            return Err(not_found());
        }
        if let Some(found) = self.repo_issue(repo, number) {
            return found;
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
    async fn comment(&self, repo: &str, number: u64, body: &str) -> Result<()> {
        self.fault("comment")?;
        {
            let mut state = self.state();
            state.connected()?;
            let locked = |(r, n): &(String, u64)| r.eq_ignore_ascii_case(repo) && *n == number;
            if state.locked_issues.iter().any(locked) {
                bail!(Refused {
                    status: 403,
                    message: "Unable to create comment because issue is locked.".into(),
                });
            }
            state.comments.push((number, body.into()));
            state.commented.push((repo.to_owned(), number, body.into()));
        }
        self.fault("comment:after")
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
        state.connected()?;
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
    async fn create_issue(&self, repo: &str, title: &str, body: &str) -> Result<OpenedIssue> {
        self.take_issues(repo)?;
        let mut state = self.state();
        if let Some(error) = &state.create_issue_error {
            bail!("{error}");
        }
        state.opened_issues.push((title.into(), body.into()));
        let number = 500 + state.opened_issues.len();
        Ok(OpenedIssue {
            name: format!("{repo}#{number}"),
            url: format!("https://github.com/{repo}/issues/{number}"),
        })
    }
    /// Like GitHub, also the comments Amaru posted, after the ones a test
    /// added. It posts from an ordinary account, whose comments GitHub does
    /// not mark as a bot's.
    async fn all_comments(&self, _: &str, number: u64) -> Result<Vec<IssueComment>> {
        let state = self.state();
        if state.missing.contains(&number) {
            return Err(not_found());
        }
        let on = state.issue_comments.iter().filter(|(n, _)| *n == number);
        let mut all: Vec<IssueComment> = on.map(|(_, c)| c.clone()).collect();
        // A pull request's comments are those of the issue with its number.
        let posted = state.comments.iter().chain(&state.pr_comments);
        let posted = posted.filter(|(n, _)| *n == number);
        all.extend(posted.enumerate().map(|(i, (_, body))| IssueComment {
            id: format!("posted-{i}"),
            author: "amaru-bot".into(),
            body: body.clone(),
            created_at: String::new(),
            author_is_bot: false,
        }));
        Ok(all)
    }
    async fn signed_in_as(&self, _: &str) -> Result<Option<String>> {
        Ok(self.state().tracker_login.clone())
    }
    async fn comments_since(&self, _: &str, number: u64, _: &str) -> Result<Vec<IssueComment>> {
        let state = self.state();
        let on = state.issue_comments.iter().filter(|(n, _)| *n == number);
        Ok(on.map(|(_, c)| c.clone()).collect())
    }
    async fn resolve(&self, repo: &str, number: u64) -> Result<ResolvedRef> {
        if self.is_repo_pr(repo, number) {
            return Ok(ResolvedRef {
                kind: RefKind::PullRequest,
                title: format!("PR #{number}"),
                open: true,
                ..Default::default()
            });
        }
        Ok(self
            .their_ref(number)
            .unwrap_or_else(|| self.resolve_ref(number)))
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

impl ForgeState {
    /// Whether the runs of `ci_runs` can be found in `repo` (`ci_runs_repo`).
    fn ci_run_in(&self, repo: &str) -> Result<()> {
        match &self.ci_runs_repo {
            Some(theirs) if !theirs.eq_ignore_ascii_case(repo) => Err(not_found()),
            _ => Ok(()),
        }
    }

    /// Whether this read of a pull request fails (`pr_failures`).
    fn fail_pr(&mut self) -> bool {
        let fails = self.pr_failures > 0;
        self.pr_failures = self.pr_failures.saturating_sub(1);
        fails
    }

    /// Fail as `gh` does when it runs out of time, if `call` is slow.
    fn in_time(&self, call: &str) -> Result<()> {
        if self.slow.contains(&call) {
            return Err(process::OutOfTime(format!("gh api {call} failed: TimedOut")).into());
        }
        Ok(())
    }

    /// Fail as `gh` does without a network, when it is down.
    fn connected(&self) -> Result<()> {
        self.outage
            .map_or(Ok(()), |said| Err(process::Unreachable(said.into()).into()))
    }
}

/// `run` after somebody started its failed jobs again.
const fn again(run: CiRun) -> CiRun {
    CiRun {
        status: CiStatus::Running,
        attempt: run.attempt + 1,
    }
}

#[async_trait]
impl Forge for FakeForge {
    async fn file(&self, repo: &str, path: &str, _max: u64) -> Result<Option<Vec<u8>>> {
        let key = (repo.to_lowercase(), path.to_owned());
        Ok(self.state().files.get(&key).cloned())
    }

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
        state.connected()?;
        state.in_time("login")?;
        self.me(&state).context("no login set")
    }
    /// GitHub gives the account `login` the id 7; `nobody` and the
    /// `gone_logins` do not exist.
    async fn identity(&self, login: &str) -> Result<Option<Identity>> {
        let state = self.state();
        state.connected()?;
        let gone = login == "nobody" || state.gone_logins.iter().any(|l| l == login);
        Ok((!gone).then(|| Identity {
            name: format!("The {login}"),
            email: format!("7+{login}@users.noreply.github.com"),
        }))
    }
    /// Like GitHub, the newest pull request of the branch in the target's
    /// upstream.
    async fn find_pr(&self, target: &Target, branch: &str) -> Result<Option<PullRequest>> {
        let count = self.state().prs.len();
        let index = (0..count)
            .rev()
            .find(|i| self.state().prs[*i].branch == branch && self.in_repo(*i, &target.upstream));
        Ok(index.map(|i| self.pr_for(i)))
    }
    /// Like GitHub, make the fork as a copy of the upstream repository when
    /// it is missing.
    async fn ensure_fork(&self, target: &Target) -> Result<()> {
        let remotes = {
            let mut state = self.state();
            state.fork_checks += 1;
            state.connected()?;
            state.in_time("ensure_fork")?;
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
        self.fault("open_pr")?;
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
        self.fault("open_pr:after")?;
        Ok(self.pr_for(index))
    }
    async fn open_pulls(&self, _: &str) -> Result<Vec<Pull>> {
        let state = self.state();
        Ok(state.pulls.iter().filter(|p| p.open).cloned().collect())
    }
    async fn closed_pulls(&self, _: &str) -> Result<Vec<Pull>> {
        let state = self.state();
        Ok(state.pulls.iter().filter(|p| !p.open).cloned().collect())
    }
    async fn pull_commits(&self, _: &str, number: u64) -> Result<Vec<PullCommit>> {
        let state = self.state();
        let found = state.pull_commits.iter().filter(|(n, _)| *n == number);
        Ok(found.map(|(_, commit)| commit.clone()).collect())
    }
    async fn pull(&self, _: &str, number: u64) -> Result<Pull> {
        let state = self.state();
        let found = state.pulls.iter().find(|p| p.number == number);
        found.cloned().ok_or_else(not_found)
    }
    async fn submit_review(&self, _: &str, pr: u64, review: &NewReview) -> Result<Option<String>> {
        let mut state = self.state();
        let me = self.me(&state);
        let message = state
            .refusal(pr, review)
            .or_else(|| state.own_verdict(pr, review, me.as_deref()));
        if let Some(message) = message {
            let status = 422;
            return Err(Refused { status, message }.into());
        }
        state.reviews.push((pr, review.clone()));
        state.review_authors.push(me.clone().unwrap_or_default());
        // As on GitHub, a review answers the request for it.
        for pull in state.pulls.iter_mut().filter(|p| p.number == pr) {
            pull.requested_reviewers.retain(|r| Some(r) != me.as_ref());
        }
        let n = state.reviews.len();
        Ok(Some(format!(
            "https://example.com/pr/{pr}#pullrequestreview-{n}"
        )))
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
    async fn pr(&self, repo: &str, number: u64) -> Result<PullRequest> {
        if self.state().fail_pr() {
            bail!("HTTP 502: Bad gateway");
        }
        if let Some(pr) = self.their_pr(number) {
            return Ok(pr);
        }
        self.own_index(repo, number)?;
        if let Some(e) = self
            .state()
            .external_prs
            .iter()
            .find(|e| e.pr.number == number)
        {
            return Ok(e.pr.clone());
        }
        let index = number.checked_sub(100).ok_or_else(not_found)?;
        let mut pr = self.pr_for(usize::try_from(index)?);
        let next = {
            let mut state = self.state();
            (!state.mergeable_reads.is_empty()).then(|| state.mergeable_reads.remove(0))
        };
        if let Some(mergeable) = next {
            pr.mergeable = mergeable;
        }
        Ok(pr)
    }
    async fn feedback(&self, _: &str, _: &PullRequest) -> Result<Received> {
        let state = self.state();
        Ok(Received {
            feedback: state.feedback.clone(),
            reviews: state.submitted.clone(),
        })
    }
    async fn line_threads(&self, _: &str, _: &PullRequest) -> Result<Vec<Feedback>> {
        let state = self.state();
        let mut lines = state.feedback.clone();
        lines.retain(|f| f.kind == crate::forge::FeedbackKind::LineComment);
        Ok(lines)
    }
    async fn ci_run(&self, repo: &str, run: u64) -> Result<CiRun> {
        let state = self.state();
        state.ci_run_in(repo)?;
        state.ci_runs.get(&run).copied().context("no such run")
    }
    /// Like GitHub, takes only a completed run, and lists its failed checks no
    /// more: the new try reports its own.
    async fn rerun_failed_jobs(&self, repo: &str, run: u64) -> Result<()> {
        let mut state = self.state();
        state.ci_run_in(repo)?;
        if let Some(message) = state.rerun_error.clone() {
            return Err(Refused {
                status: 403,
                message,
            }
            .into());
        }
        if let Some(build) = state.builds.iter_mut().find(|b| b.id == run) {
            anyhow::ensure!(build.result != BuildResult::Open, "already running");
            build.result = BuildResult::Open;
            build.run = again(build.run);
            state.reruns.push(run);
            return Ok(());
        }
        let known = state.ci_runs.get_mut(&run).context("no such run")?;
        anyhow::ensure!(known.status == CiStatus::Completed, "already running");
        *known = again(*known);
        state.reruns.push(run);
        state.feedback.retain(|f| f.ci_run != Some(run));
        Ok(())
    }
    async fn builds(&self, _: &str, _: &str) -> Result<Vec<Build>> {
        let mut state = self.state();
        state.build_reads += 1;
        match state.builds_error {
            Some((Some(status), why)) => bail!(Refused {
                status,
                message: why.into()
            }),
            Some((None, why)) => bail!(why),
            None => {}
        }
        Ok(state.builds.clone())
    }
    async fn build(&self, _: &str, run: u64) -> Result<Option<Build>> {
        let state = self.state();
        if let Some(build) = state.own_builds.get(&run) {
            return Ok(build.clone());
        }
        match state.builds.iter().find(|b| b.id == run) {
            Some(build) => Ok(Some(build.clone())),
            None => Err(not_found()),
        }
    }
    async fn failed_jobs(&self, _: &str, _: u64, limit: usize) -> Result<Vec<FailedJob>> {
        let state = self.state();
        if let Some(why) = state.logs_outage {
            bail!(process::Unreachable(why.into()));
        }
        Ok(state.failed_jobs.iter().take(limit).cloned().collect())
    }
    async fn open_issue(&self, repo: &str, text: (&str, &str), mark: &str) -> Result<u64> {
        self.take_issues(repo)?;
        self.fault("open_issue")?;
        let (title, body) = text;
        let number = {
            let mut state = self.state();
            let same = state
                .issues
                .iter()
                .find(|i| i.open && i.body.contains(mark));
            if let Some(issue) = same {
                return Ok(issue.number);
            }
            let number = 50 + state.issues_opened.len() as u64;
            state.issues_opened.push(number);
            state.issues.push(Issue {
                number,
                title: title.into(),
                body: body.into(),
                open: true,
                ..Issue::default()
            });
            // Without a label, the intake does not list it.
            state.unlisted.push(number);
            number
        };
        self.fault("open_issue:after")?;
        Ok(number)
    }
    /// Like GitHub, on `repo`: an issue of another repository than the
    /// project's (see `ForgeState::repo_issues`) is closed there, never the
    /// project's issue with the same number.
    async fn close_issue(&self, repo: &str, number: u64) -> Result<()> {
        self.fault("close_issue")?;
        let mut state = self.state();
        let other = state
            .repo_issues
            .iter_mut()
            .find(|(r, i)| r.eq_ignore_ascii_case(repo) && i.number == number);
        if let Some((_, issue)) = other {
            issue.open = false;
            return Ok(());
        }
        drop(state);
        self.update_issue(number, |i| i.open = false);
        Ok(())
    }
    async fn reply(&self, _: &str, _: u64, to: &Feedback, body: &str) -> Result<()> {
        if self.state().deleted_comments.contains(&to.id) {
            return Err(not_found());
        }
        self.state().replies.push((to.id.clone(), body.into()));
        Ok(())
    }
    async fn comment_on_pr(&self, _: &str, pr: u64, body: &str) -> Result<()> {
        let mut state = self.state();
        let me = self.me(&state).unwrap_or_default();
        state.pr_comments.push((pr, body.into()));
        state.comment_authors.push(me);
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
    async fn edit_pr_body(&self, _: &str, pr: u64, body: &str) -> Result<()> {
        let mut state = self.state();
        if let Some(error) = state.body_edit_error.clone() {
            bail!(error);
        }
        state.body_edits.push((pr, body.to_owned()));
        // Pull request `100 + i` is `prs[i]`, as in `retarget_pr`.
        let index = pr.checked_sub(100).and_then(|i| usize::try_from(i).ok());
        if let Some(found) = index.and_then(|i| state.prs.get_mut(i)) {
            found.body = body.to_owned();
        }
        for pull in state.pulls.iter_mut().filter(|p| p.number == pr) {
            pull.body = body.to_owned();
        }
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
    async fn close_pr(&self, repo: &str, number: u64) -> Result<()> {
        self.fault("close_pr")?;
        self.close_known_pr(repo, number)?;
        self.fault("close_pr:after")
    }
    /// Bring the fork's bare repository branch up to the one of the
    /// repository it was cloned from, as the GitHub adapter does: a branch
    /// with commits upstream lacks fails with `ForkDiverged` and is left as
    /// it is, every time; one that is not behind is left as it is; any other
    /// is fast-forwarded.
    async fn sync_fork(&self, fork: &str, branch: &str) -> Result<()> {
        let remotes = self.state().remotes.clone();
        let remotes = remotes.ok_or_else(|| anyhow::anyhow!("no remotes to sync {fork}"))?;
        let bare = remotes.join(format!("{fork}.git"));
        if !bare.exists() {
            return Err(not_found());
        }
        let upstream = try_git(&bare, &["config", "remote.origin.url"]).await?;
        let wanted = format!("refs/heads/{branch}");
        try_git(&bare, &["fetch", "-q", upstream.trim(), &wanted]).await?;
        let count = |range: String| {
            let bare = bare.clone();
            async move { try_git(&bare, &["rev-list", "--count", &range]).await }
        };
        if count(format!("FETCH_HEAD..{wanted}")).await?.trim() != "0" {
            return Err(crate::forge::ForkDiverged::error(fork, branch));
        }
        if count(format!("{wanted}..FETCH_HEAD")).await?.trim() == "0" {
            return Ok(());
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

/// The notices waiting for `reader` now.
pub(crate) async fn told(reader: &mut Reader) -> Vec<Notice> {
    let mut all = Vec::new();
    while let Ok(Some(n)) = tokio::time::timeout(Duration::from_millis(20), reader.next()).await {
        all.push(n);
    }
    all
}

pub struct Fake {
    pub dir: tempfile::TempDir,
    pub forge: Arc<FakeForge>,
    pub svc: Arc<Services>,
}

/// The ways GitHub merges a pull request.
#[derive(Clone, Copy, Debug)]
pub enum Merge {
    Commit,
    Squash,
    Rebase,
}

async fn try_git(cwd: &Path, args: &[&str]) -> Result<String> {
    process::capture("git", args, cwd, Duration::from_secs(60)).await
}

async fn git(cwd: &Path, args: &[&str]) {
    git_out(cwd, args).await;
}

/// What Git answers, without the identity the host may set in the environment:
/// that wins over the `user.name` and `user.email` the people here commit with.
async fn git_out(cwd: &Path, args: &[&str]) -> String {
    let without = [
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
    ];
    let spec = process::Spec {
        program: "git".into(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        without: without.map(str::to_owned).to_vec(),
        cwd: cwd.to_path_buf(),
        timeout: Duration::from_secs(60),
        ..process::Spec::default()
    };
    let out = process::capture_spec(&spec).await;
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

/// A new database that took what the daemon file `config` declares, and the
/// settings in effect.
fn adopted(config: &Path) -> (Store, Settings) {
    let mut file = Settings::load(config).unwrap();
    let store = Store::open(&file.state_dir().join("amaru.db")).unwrap();
    crate::configure::adopt(&store, &mut file).unwrap();
    assert_eq!(file.sources.problems, Vec::<String>::new());
    let settings = file.compose(&store.stored().unwrap());
    (store, settings)
}

/// The services of a fake daemon in `dir`, on the in-memory `forge`.
fn services(dir: &Path, (store, settings): (Store, Settings), forge: &Arc<FakeForge>) -> Services {
    Services {
        store: Arc::new(store),
        workspace: workspace(dir, &settings),
        settings: Arc::new(settings),
        source: forge.clone(),
        pulls: forge.clone(),
        forge: forge.clone(),
        reviewer: None,
        prompts: Prompts::default(),
        classifier: None,
        plugin_host: dir.join("plugin-host"),
        sign_ins: Arc::default(),
        rights: Arc::default(),
        retries: Arc::default(),
        errors: Arc::default(),
        limit_stops: Arc::default(),
        cleaning: Arc::default(),
        wake: Arc::default(),
        wake_ids: Arc::default(),
        slots: Arc::default(),
        hub: None,
    }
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

/// Switch `agent`'s cloud back ends off in its own environment, which wins over
/// the daemon's: a test run where `CLAUDE_CODE_USE_VERTEX` is set, as in an
/// agent's session, must not make the runtime wait for cloud credentials.
pub fn off_the_cloud(agent: &mut crate::settings::AgentSettings) {
    for switch in agent.driver.cli().cloud {
        agent.env.insert((*switch).to_owned(), "0".to_owned());
    }
}

/// How often a test looks, every 50 ms, for what must happen before it gives
/// up. Only a hang takes that long: a ticket starts more than a hundred
/// processes, which takes many seconds on a busy machine that scans each one.
pub const PATIENCE: usize = 1200;

/// A pull request's description without the marker that opens Amaru's part
/// of it, so that a test reads its first line as a person does.
pub fn opening(body: &str) -> &str {
    match body.split_once('\n') {
        Some((first, rest)) if first.starts_with("<!-- amaru:description") => rest,
        _ => body,
    }
}

/// Write the executable `script` to `path` from a process of its own. Written
/// here, a process that another test starts meanwhile could hold it open for
/// writing, and running it would fail with "Text file busy".
pub fn write_script(path: &Path, script: &str) {
    let written = std::process::Command::new("sh")
        .args(["-c", r#"printf %s "$2" > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .arg(script)
        .status()
        .unwrap();
    assert!(written.success(), "cannot write {}", path.display());
}

/// Write the scripted guard command to `path`.
fn write_guard(path: &Path) {
    std::fs::write(path, GUARD).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(path, mode).unwrap();
}

/// The store and settings of the files [`write_settings`] writes, with review
/// rounds that start at the first comment, as the tests that do not wait for
/// reviewers expect, unless `extra`, the project file's own settings, sets
/// `review.quiet_period`.
fn without_quiet_period(
    root: &Path,
    (check, extra): (&str, &str),
    guard: &str,
) -> (Store, Settings) {
    let (store, mut settings) = adopted(&write_settings(root, check, extra, guard));
    if !extra.contains("quiet_period") {
        for project in &mut settings.projects {
            project.review.quiet_period = crate::settings::Span::secs(0);
        }
    }
    (store, settings)
}

/// Worktrees of the repositories in `remotes` under `root`.
fn workspace(root: &Path, settings: &Settings) -> Workspace {
    let url_base = format!("file://{}/remotes/", root.display());
    Workspace::new(&settings.state_dir()).with_url_base(&url_base)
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

    /// The bot is `amaru-bot` (`bot_login`), and the reviews go out from a
    /// second account, `amaru-review`, whose token is in `AMARU_REVIEW_TOKEN`;
    /// `extra` is in the project file.
    pub async fn reviewing_apart(extra: &str) -> Self {
        let daemon =
            "guard: {enabled: false}\nbot_login: amaru-bot\nreview_token_env: AMARU_REVIEW_TOKEN\n";
        let mut fake = Self::build("", extra, daemon).await;
        fake.forge.state().login = Some("amaru-bot".into());
        let reviewer = fake.forge.acting_as("amaru-review");
        let mut svc = Services::clone(&fake.svc);
        svc.reviewer = Some(Arc::new(crate::lifecycle::Reviewer::new(Arc::new(
            reviewer,
        ))));
        fake.svc = Arc::new(svc);
        fake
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
        let (store, settings) = without_quiet_period(dir.path(), (check, extra), &guard);
        let forge = forge_in(dir.path());
        let svc = Arc::new(services(dir.path(), (store, settings), &forge));
        Self { dir, forge, svc }
    }

    /// New tickets of `me/app` run on the bare `claude` runtime, without the
    /// project's profile.
    pub fn choose_runtime(&self) {
        crate::actions::choose_default_agent(&self.svc, "me/app", Some("claude")).unwrap();
    }

    /// Another project of the daemon, for accounts limited to it. The services
    /// do not know it: only the store does.
    pub fn store_project(&self, repo: &str) {
        let project = format!("repo: {repo}\nagent: claude\nintake: {{labels: [amaru]}}\n");
        let project = serde_yaml::from_str(&project).unwrap();
        self.svc.store.save_project(&project).unwrap();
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
            fork_first: project.fork.clone().filter(|_| project.promote.is_some()),
        };
        self.svc.store.claim_issue("me/app", &new).unwrap().unwrap()
    }

    /// Claim issue `number` of the project's fork `bot/app`, as the intake
    /// does with `intake.fork_issues`.
    pub async fn claim_fork(&self, number: u64) -> Ticket {
        let issue = self.forge.issue("bot/app", number).await.unwrap();
        let kind = crate::ticket::Kind::Fork("bot/app".into());
        let new = crate::db::NewIssue {
            kind: &kind,
            issue: &issue,
            goal: crate::ticket::Goal::Implement,
            origin: Origin::Manual,
            fork_first: None,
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

    /// What the Insights page counts of all tickets.
    pub fn work(&self) -> crate::insights::Work {
        let to = chrono::Utc::now() + chrono::Duration::hours(1);
        let from = to - chrono::Duration::days(1);
        let (first, last) = (from.to_rfc3339(), to.to_rfc3339());
        let span = crate::db::Span {
            repo: None,
            from: &first,
            to: &last,
        };
        let moved = self.svc.store.moved(span).unwrap();
        crate::insights::Work::count(&moved, crate::insights::Period { from, to })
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

    /// Commit `content` to `file` on `main` of the fork `bot/app`, which
    /// upstream then lacks: as a pull request merged inside the fork would.
    pub async fn fork_commit(&self, file: &str, content: &str) {
        let root = self.dir.path();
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

    /// Reset `main` of the fork `bot/app` to upstream's, as a person does by
    /// hand once the fork diverged.
    pub async fn reset_fork_main(&self) {
        let root = self.dir.path();
        let bare = root.join("remotes/bot/app.git");
        let upstream = root.join("remotes/me/app.git");
        git(&bare, &["fetch", "-q", &upstream.to_string_lossy(), "main"]).await;
        git(&bare, &["update-ref", "refs/heads/main", "FETCH_HEAD"]).await;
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
    pub async fn push_commit(&self, branch: &str, file: &str, content: impl AsRef<[u8]>) {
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
        if let Some(dir) = work.join(file).parent() {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(work.join(file), content).unwrap();
        git(&work, &["add", "-f", file]).await;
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
    pub async fn push_pull(&self, number: u64, file: &str, content: impl AsRef<[u8]>) -> String {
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

    /// Keep the commits of pull request `number` as the forge lists them.
    async fn record_commits(&self, number: u64, head: &str) {
        let range = format!("main..{head}");
        let log = ["log", "--reverse", "--format=%H %ae %aI", &range];
        let log = self.upstream_git(&log).await.unwrap();
        for line in log.lines() {
            let mut parts = line.split(' ').map(str::to_owned);
            let mut part = || parts.next().unwrap();
            let commit = PullCommit {
                sha: part(),
                author_email: part(),
                authored_at: part(),
            };
            self.forge.state().pull_commits.push((number, commit));
        }
    }

    async fn rebase_onto_main(&self, bare: &Path, number: u64, head: &str) -> String {
        let work = self.dir.path().join(format!("rebase-{number}"));
        let (from, to) = (bare.to_string_lossy(), work.to_string_lossy());
        git(bare, &["clone", "-q", &from, &to]).await;
        git(&work, &["fetch", "-q", "origin", head]).await;
        let id = [
            "-c",
            "user.name=GitHub",
            "-c",
            "user.email=noreply@github.com",
        ];
        let pick = ["cherry-pick", "main..FETCH_HEAD"];
        git(&work, &[&id[..], &pick].concat()).await;
        git(&work, &["push", "-q", "origin", "main"]).await;
        git_out(&work, &["rev-parse", "HEAD"]).await
    }

    /// Merge an open pull request the way that `how` says, as a person does on
    /// GitHub, with these labels on it.
    pub async fn merge_pull(&self, number: u64, how: Merge, labels: &[&str]) {
        let head = format!("refs/pull/{number}/head");
        self.record_commits(number, &head).await;
        let bare = self.dir.path().join("remotes/me/app.git");
        let main = "refs/heads/main";
        let commit = match how {
            Merge::Commit => land_commit(&bare, main, &head, number, false).await,
            Merge::Squash => land_commit(&bare, main, &head, number, true).await,
            Merge::Rebase => self.rebase_onto_main(&bare, number, &head).await,
        };
        git(&bare, &["update-ref", main, &commit]).await;
        self.update_pull(number, |p| {
            p.open = false;
            p.labels = labels.iter().map(|l| (*l).to_owned()).collect();
            p.merged = Some(MergedAs {
                at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                commit,
            });
        });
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

/// Words that open an instruction to the reader.
const INSTRUCTIONS: &[&str] = &[
    "add", "answer", "approve", "ask", "cancel", "change", "check", "choose", "claim", "close",
    "comment", "create", "delete", "do", "edit", "enable", "fill", "fix", "give", "go", "grant",
    "install", "keep", "make", "merge", "never", "open", "pick", "push", "rebase", "reject",
    "remove", "rename", "restart", "restate", "retry", "run", "see", "set", "sign", "start", "try",
    "unblock", "update", "use", "wait", "write",
];

/// `text`, which Amaru posts on an issue, tells nobody what to do: no clause
/// opens with an instruction or says "must". The prompt guard takes one for an
/// injection.
pub fn assert_indicative(text: &str) {
    let clauses = text.split(['.', ':', ';', ',', '?', '!', '>', '—', '(', '\n']);
    for clause in clauses {
        let letters = |c: char| c.is_alphabetic() || c == '\'' || c == '`' || c == '-';
        let words = clause
            .split_whitespace()
            .map(|word| word.trim_matches(|c| !letters(c)).to_lowercase())
            .map(|word| word.trim_matches('-').to_owned())
            .filter(|word| !word.is_empty());
        let mut said = words
            .skip_while(|word| matches!(word.as_str(), "and" | "or" | "then" | "please" | "but"));
        let first = said.next().unwrap_or_default();
        assert!(
            !INSTRUCTIONS.contains(&first.as_str()) && !said.any(|word| word == "must"),
            "`{}` is an instruction in: {text}",
            clause.trim()
        );
    }
}

/// The manifest of a plugin that says `text` to a server.
pub fn plugin_manifest(version: &str) -> serde_json::Value {
    serde_json::json!({
        "api": 1, "id": "say", "name": "Say", "version": version,
        "config": [{ "name": "text", "type": "text", "required": true },
                   { "name": "times", "type": "number" }],
        "outputs": [{ "name": "id", "type": "text", "required": true }],
        "hosts": [{ "name": "api", "address": "https://api.example.com" }],
        "secrets": [{ "name": "TOKEN", "host": "api", "required": true }]
    })
}

/// A plugin file of that manifest.
pub fn plugin_file(version: &str) -> Vec<u8> {
    use amaru_plugin::stand_in::{Act, file};
    let manifest = plugin_manifest(version).to_string();
    file(&manifest, Act::Complete(r#"{"id":"7"}"#)).unwrap()
}

/// That file as a marketplace lists it.
pub fn plugin_offer(version: &str) -> serde_json::Value {
    let manifest: amaru_plugin::manifest::Manifest =
        serde_json::from_value(plugin_manifest(version)).unwrap();
    serde_json::json!({
        "file": format!("say/say-{version}.wasm"),
        "digest": amaru_plugin::manifest::digest(&plugin_file(version)),
        "manifest": manifest,
    })
}

/// A step that runs version 1.0.0 of it.
pub fn plugin_step(digest: &str) -> crate::workflow::model::PluginStep {
    serde_json::from_value(serde_json::json!({
        "plugin": "say", "version": "1.0.0", "digest": digest,
        "config": { "text": "{{ticket.title}}" },
        "outputs": plugin_manifest("1.0.0")["outputs"]
    }))
    .unwrap()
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
        let pr = ticket.pr_number().unwrap();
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

    #[tokio::test]
    async fn a_repository_without_issues_refuses_new_ones() {
        let fake = Fake::new("").await;
        let forge = &fake.forge;
        forge.state().issues_disabled.push("bot/app".into());
        let error = forge.create_issue("bot/app", "t", "b").await.unwrap_err();
        assert!(crate::forge::is_not_found(&error), "a typed 410: {error:#}");
        // `open_issue` posts through the same call on GitHub.
        let error = forge.open_issue("bot/app", ("t", "b"), "m").await;
        assert!(crate::forge::is_not_found(&error.unwrap_err()));
        assert!(forge.state().issues_opened.is_empty());
        assert!(!forge.issues_enabled("bot/app").await.unwrap());
        assert!(forge.issues_enabled("me/app").await.unwrap());
    }

    #[tokio::test]
    async fn closing_a_pull_request_posts_nothing_and_refuses_unknown_numbers() {
        let fake = Fake::new("").await;
        let pr = published(&fake).await.pr().unwrap().number;
        let posted = || {
            let state = fake.forge.state();
            (state.comments.len(), state.pr_comments.len())
        };
        let before = posted();
        fake.forge.close_pr("me/app", pr).await.unwrap();
        let closed = fake.forge.pr("me/app", pr).await.unwrap();
        assert!(!closed.open && !closed.merged);
        assert_eq!(posted(), before, "closing posts nothing");
        // One people opened for others to review closes too.
        let pull = Pull {
            number: 77,
            open: true,
            ..Pull::default()
        };
        fake.forge.state().pulls.push(pull);
        fake.forge.close_pr("me/app", 77).await.unwrap();
        assert!(!fake.forge.state().pulls[0].open);
        let error = fake.forge.close_pr("me/app", 1).await.unwrap_err();
        assert!(crate::forge::is_not_found(&error), "{error:#}");
    }

    #[tokio::test]
    async fn closing_a_merged_pull_request_keeps_it_merged() {
        let fake = Fake::new("").await;
        let pr = published(&fake).await.pr_number().unwrap();
        fake.forge.merge().await;
        let error = fake.forge.close_pr("me/app", pr).await.unwrap_err();
        let refused = error.downcast_ref::<crate::forge::Refused>();
        assert_eq!(refused.map(|r| r.status), Some(422), "{error:#}");
        assert!(fake.forge.pr("me/app", pr).await.unwrap().merged);
    }

    /// Commit `content` to `file` on `main` of the fork `bot/app`, as
    /// someone pushing to it.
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
    async fn syncing_a_fork_fast_forwards_it() {
        let (fake, fork) = forked().await;
        assert!(!fake.forge.issues_enabled("bot/app").await.unwrap());
        fake.upstream_commit("new.txt", "new\n").await;
        fake.forge.sync_fork("bot/app", "main").await.unwrap();
        let upstream_main = fake.upstream_git(&["rev-parse", "main"]).await.unwrap();
        assert_eq!(fork_main(&fork).await, upstream_main);
        // Up to date: nothing to do.
        fake.forge.sync_fork("bot/app", "main").await.unwrap();
        assert_eq!(fake.forge.state().synced_forks.len(), 1);
    }

    /// Call `sync_fork` on `bot/app` twice: a fork with commits of its own
    /// blocks both times, and keeps its branch as it was.
    async fn blocks_twice(fake: &Fake, fork: &Path) {
        let ours = fork_main(fork).await;
        for _ in 0..2 {
            let error = fake.forge.sync_fork("bot/app", "main").await.unwrap_err();
            assert!(error.is::<crate::forge::ForkDiverged>(), "{error:#}");
            assert_eq!(fork_main(fork).await, ours, "no merge commit");
        }
        assert!(fake.forge.state().synced_forks.is_empty());
    }

    #[tokio::test]
    async fn a_diverged_fork_blocks_on_every_call_and_keeps_its_commit() {
        let (fake, fork) = forked().await;
        fake.fork_commit("fork.txt", "mine\n").await;
        fake.upstream_commit("new.txt", "new\n").await;
        blocks_twice(&fake, &fork).await;
    }

    #[tokio::test]
    async fn a_fork_ahead_but_not_behind_blocks_too() {
        // Its own commits would show in a pull request from it.
        let (fake, fork) = forked().await;
        fake.fork_commit("fork.txt", "mine\n").await;
        blocks_twice(&fake, &fork).await;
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

/// An in-memory Site double: files live in a HashMap, not on the server's
/// disk. Missing reads return `Ok(None)`, removing a missing file succeeds.
/// Process calls delegate to `LocalSite`.
#[derive(Debug, Default)]
pub struct MemorySite {
    files: std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Vec<u8>>>,
}

#[async_trait::async_trait]
impl crate::site::Site for MemorySite {
    fn run_watched<'a>(
        &'a self,
        spec: &'a crate::process::Spec,
        cancel: Option<crate::process::Cancel>,
        on_line: &'a mut (dyn FnMut(&str) -> crate::process::Line + Send),
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = anyhow::Result<crate::process::Output>> + Send + 'a>,
    > {
        crate::site::LocalSite.run_watched(spec, cancel, on_line)
    }

    async fn exists(&self, path: &std::path::Path) -> anyhow::Result<bool> {
        Ok(self.files.lock().unwrap().contains_key(path))
    }

    async fn read(&self, path: &std::path::Path) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(self.files.lock().unwrap().get(path).cloned())
    }

    async fn write(&self, path: &std::path::Path, data: &[u8], _mode: u32) -> anyhow::Result<()> {
        self.files
            .lock()
            .unwrap()
            .insert(path.to_path_buf(), data.to_vec());
        Ok(())
    }

    async fn remove(&self, path: &std::path::Path) -> anyhow::Result<()> {
        self.files.lock().unwrap().remove(path);
        Ok(())
    }

    async fn make_dir(&self, _path: &std::path::Path) -> anyhow::Result<()> {
        Ok(())
    }

    async fn replace_dir(
        &self,
        dir: &std::path::Path,
        files: Vec<(String, Vec<u8>)>,
    ) -> anyhow::Result<()> {
        let mut map = self.files.lock().unwrap();
        map.retain(|k, _| !k.starts_with(dir));
        for (name, data) in files {
            map.insert(dir.join(name), data);
        }
        Ok(())
    }

    async fn subdirs(&self, _dir: &std::path::Path) -> anyhow::Result<Vec<std::path::PathBuf>> {
        Ok(Vec::new())
    }

    fn host(&self) -> Option<&str> {
        Some("memory-host")
    }
}

/// A fake forge whose remotes are under `dir`, and the URL base of its
/// clones.
fn forge_in(dir: &Path) -> Arc<FakeForge> {
    let forge = Arc::new(FakeForge::default());
    forge.state().remotes = Some(dir.join("remotes"));
    forge
}
