//! Test doubles shared by the lifecycle and scheduler tests: an in-memory
//! forge, a scripted agent CLI and local git remotes.

use crate::{
    db::Store,
    forge::{
        Feedback, Forge, ForkError, Issue, IssueComment, NewPullRequest, PullRequest, Reaction,
        RefKind, ResolvedRef, Selector, Target, TicketSource,
    },
    lifecycle::Services,
    process,
    prompts::Prompts,
    settings::Settings,
    ticket::{Origin, Ticket},
    worktree::Workspace,
};
use anyhow::Result;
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
if [ -f "$dir/sign-out-now" ]; then
  rm "$dir/sign-out-now"; touch "$dir/signed-out"
  echo "Not logged in" >&2; exit 1
fi
if [ -f "$dir/stall" ]; then
  rm "$dir/stall"
  echo '{"type":"system","subtype":"init","session_id":"sess-1"}'
  sleep 30
fi
if [ -f "$dir/fail" ]; then
  echo '{"type":"result","is_error":true,"result":"API overloaded","session_id":"sess-1"}'; exit 2
fi
c() { git -c user.name=agent -c user.email=agent@example.com "$@"; }
if [ -f "$dir/tamper" ]; then
  git remote set-url origin "file://$dir/nowhere.git"
  git remote set-url --push upstream "file://$dir/nowhere.git"
fi
mkdir -p .amaru
case "$prompt" in
  *'"contract": 2'*) echo step >> feature.txt; c add feature.txt; c commit -qm step
    next=$(ls "$dir"/step-* 2>/dev/null | sort | head -n 1)
    if [ -n "$next" ]; then cp "$next" .amaru/result.json; rm "$next"
    else echo '{"contract":2,"outcome":"completed","summary":"Did the step"}' > .amaru/result.json; fi ;;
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
    echo '{"status":"done","summary":"Followed the guidance"}' > .amaru/result.json ;;
  *"You are analyzing issue"*) if [ ! -f "$dir/no-analysis" ]; then printf 'Root cause: the parser.\n' > .amaru/analysis.md; fi
    echo '{"status":"done","summary":"Analyzed"}' > .amaru/result.json ;;
  *"You are writing tests"*) echo tested >> tests.txt; c add tests.txt; c commit -qm tests
    echo '{"status":"done","summary":"Added the tests","complete":true}' > .amaru/result.json ;;
  *"You are working on issue"*) echo done >> feature.txt; c add feature.txt; c commit -qm feature
    if [ -f "$dir/report-blocked" ]; then echo '{"status":"blocked","summary":"Needs a product decision","blocker":{"kind":"decision","detail":"Choose the API"}}' > .amaru/result.json
    elif [ -f "$dir/block" ]; then cp "$dir/block" .amaru/result.json
    else echo '{"status":"done","summary":"Added the feature","complete":true,"assumptions":["Kept the old name"]}' > .amaru/result.json; fi ;;
  *"project check"*) touch fixed.txt; c add fixed.txt; c commit -qm fix
    echo '{"status":"done","summary":"Fixed"}' > .amaru/result.json ;;
  *"Rebase"*) if [ -f "$dir/merge-instead" ]; then c merge -q --no-edit upstream/main
    elif ! c rebase -q upstream/main >/dev/null 2>&1 && [ ! -f "$dir/half-rebase" ]; then
      echo both > feature.txt; c add feature.txt; GIT_EDITOR=true c rebase --continue >/dev/null
    fi
    echo '{"status":"done","summary":"Rebased"}' > .amaru/result.json ;;
  *"received this feedback"*) echo renamed > feature.txt; c commit -qam rename
    echo '{"status":"done","summary":"Renamed","replies":[{"thread_id":"line-7","body":"renamed"}]}' > .amaru/result.json ;;
  *"must hold only your change"*) if [ -f "$dir/keep-stray" ]; then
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
echo '{"type":"result","is_error":false,"result":"ok","session_id":"sess-1"}'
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

#[derive(Debug, Default)]
pub struct ForgeState {
    pub comments: Vec<(u64, String)>,
    pub labels: Vec<(u64, String)>,
    pub prs: Vec<NewPullRequest>,
    pub feedback: Vec<Feedback>,
    pub replies: Vec<(String, String)>,
    /// Feedback ids reacted to, in order.
    pub reactions: Vec<String>,
    pub ending: Ending,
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
    /// Whether the pull request can merge into its base: `Some(false)`
    /// when it conflicts.
    pub mergeable: Option<bool>,
    /// Comments people made on issues, by issue number.
    pub issue_comments: Vec<(u64, IssueComment)>,
    /// Pull requests created outside Amaru, by issue number they reference.
    pub external_prs: Vec<(u64, PullRequest)>,
    /// Repos the bot can push to. When empty, `can_push` uses the trait
    /// default (true for all).
    pub pushable_repos: Vec<String>,
    /// PRs retargeted to a new base, as `(pr_number, new_base)`.
    pub retargets: Vec<(u64, String)>,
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
    pub fn merge(&self) {
        self.state().ending = Ending::Merged;
    }
    /// Add a pre-existing pull request the forge knows about, as though
    /// someone else opened it.
    pub fn add_pr(&self, pr: NewPullRequest) {
        self.state().prs.push(pr);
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
    fn lookup(&self, number: u64) -> Issue {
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
    fn pr_for(&self, index: usize) -> PullRequest {
        let state = self.state();
        let (ending, mergeable) = (state.ending, state.mergeable);
        let merged = ending == Ending::Merged;
        drop(state);
        PullRequest {
            number: 100 + index as u64,
            url: format!("https://example.com/pr/{}", 100 + index),
            open: ending == Ending::Open,
            merged,
            head_sha: "abc".into(),
            head_ref: format!("pr-{}", 100 + index),
            head_repo: "me/app".into(),
            maintainer_can_modify: false,
            mergeable,
        }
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
                state.ending == Ending::Open,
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

#[async_trait]
impl TicketSource for FakeForge {
    async fn eligible(&self, _: &str, _: &Selector) -> Result<Vec<Issue>> {
        Ok(self
            .state()
            .issues
            .iter()
            .filter(|i| i.open)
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
    async fn issue(&self, _: &str, number: u64) -> Result<Issue> {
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
        let mut state = self.state();
        anyhow::ensure!(
            !state.denied.labels,
            "Must have admin rights to Repository."
        );
        state.labels.push((number, label.into()));
        Ok(())
    }
    async fn remove_label(&self, _: &str, number: u64, label: &str) -> Result<()> {
        self.state()
            .labels
            .retain(|l| *l != (number, label.to_owned()));
        Ok(())
    }
    async fn all_comments(&self, _: &str, number: u64) -> Result<Vec<IssueComment>> {
        let state = self.state();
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
}

#[async_trait]
impl Forge for FakeForge {
    async fn can_push(&self, repo: &str) -> bool {
        let state = self.state();
        if state.pushable_repos.is_empty() {
            return true;
        }
        state
            .pushable_repos
            .iter()
            .any(|r| r.eq_ignore_ascii_case(repo))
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
            if target.fork.is_some() && state.fork_unusable {
                return Err(ForkError("bot/app exists but is not a fork".into()).into());
            }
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
            self.state().forks_created.push(fork.clone());
        }
        Ok(())
    }
    async fn open_pr(&self, target: &Target, pr: &NewPullRequest) -> Result<PullRequest> {
        let index = self.state().prs.len();
        self.state().prs.push(pr.clone());
        self.state().heads.push(target.head(&pr.branch));
        Ok(self.pr_for(index))
    }
    async fn pr(&self, _: &str, number: u64) -> Result<PullRequest> {
        if let Some((_, pr)) = self
            .state()
            .external_prs
            .iter()
            .find(|(_, p)| p.number == number)
        {
            return Ok(pr.clone());
        }
        Ok(self.pr_for(usize::try_from(number - 100)?))
    }
    async fn feedback(&self, _: &str, _: &PullRequest) -> Result<Vec<Feedback>> {
        Ok(self.state().feedback.clone())
    }
    async fn reply(&self, _: &str, _: u64, to: &Feedback, body: &str) -> Result<()> {
        self.state().replies.push((to.id.clone(), body.into()));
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
    async fn retarget_pr(&self, _: &str, pr_number: u64, new_base: &str) -> Result<()> {
        self.state()
            .retargets
            .push((pr_number, new_base.to_owned()));
        Ok(())
    }
    async fn prs_for_issue(&self, _: &str, issue_number: u64) -> Result<Vec<PullRequest>> {
        let state = self.state();
        Ok(state
            .external_prs
            .iter()
            .filter(|(n, _)| *n == issue_number)
            .map(|(_, pr)| pr.clone())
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
        "state_dir: state\npoll_interval: 1s\nagents:\n  claude: {{driver: claude, command: \"{0}\"}}\n  other: {{driver: claude, command: \"{0}\", env: {{FAKE_AGENT: other}}}}\nprojects: [project.yaml]\n{guard}",
        agent.display()
    );
    std::fs::write(root.join("daemon.yaml"), daemon).unwrap();
    root.join("daemon.yaml")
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
        let path = dir.path().join("guard");
        std::fs::write(&path, GUARD).unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let guard = guard.replace("{root}", &dir.path().display().to_string());
        let config = write_settings(dir.path(), check, extra, &guard);
        let settings = Settings::load(&config).unwrap();
        let forge = Arc::new(FakeForge::default());
        forge.state().remotes = Some(dir.path().join("remotes"));
        let url_base = format!("file://{}/remotes/", dir.path().display());
        let svc = Arc::new(Services {
            store: Arc::new(Store::open(&settings.state_dir().join("amaru.db")).unwrap()),
            workspace: Workspace::new(&settings.state_dir()).with_url_base(&url_base),
            settings: Arc::new(settings),
            source: forge.clone(),
            forge: forge.clone(),
            prompts: Prompts::default(),
            sign_ins: Arc::default(),
            retries: Arc::default(),
            wake: Arc::default(),
            wake_ids: Arc::default(),
        });
        Self { dir, forge, svc }
    }

    pub async fn claim(&self, number: u64) -> Ticket {
        self.svc
            .store
            .claim("me/app", number, "Add a feature", Origin::Manual)
            .unwrap()
            .unwrap()
    }

    /// Run a ticket until it waits for review, a human, or is done.
    pub async fn drive(&self, ticket: Ticket) -> Ticket {
        let mut job = crate::lifecycle::Job::new(&self.svc, ticket, None).unwrap();
        job.drive().await.unwrap();
        job.into_ticket()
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
        for (n, result) in results.iter().enumerate() {
            let path = self.dir.path().join(format!("agent/step-{n:02}"));
            std::fs::write(path, result).unwrap();
        }
    }

    pub fn prompts(&self) -> Vec<String> {
        self.agent_files("prompt")
    }

    /// Each turn's `CLAUDE_CONFIG_DIR`, empty when it was not set.
    pub fn config_dirs(&self) -> Vec<String> {
        self.agent_files("config")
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
