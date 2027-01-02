#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
//! simhub: a small, stateful stand-in for the GitHub API, for Amaru Light's
//! integration tests.
//!
//! It answers only the calls Amaru Light makes, and keeps GitHub's rules
//! where they matter: issues and pull requests share one number sequence,
//! `/issues/{n}` also returns pull requests, a pull request needs its head
//! branch, a merge lands on the base branch of a real Git repository and
//! closes the issues the body names, a fork has no issues until they are
//! turned on, and a login without write access is refused what GitHub
//! refuses it.
//!
//! The daemon reaches it with `github_host: github.localhost`, which gives
//! the real `gh` `GH_HOST=github.localhost` (plain HTTP to
//! `api.github.localhost`), and `HTTP_PROXY` set to [`Simhub::proxy`]. Git
//! reaches the repositories under [`Simhub::remotes`] through
//! `url.<remotes>.insteadOf=https://github.localhost/`.
//!
//! It also serves a small Jira (REST API version 2) under [`Simhub::jira_url`],
//! for projects whose tickets come from Jira, and the routes of
//! Wanaku's management API that Amaru uses under [`Simhub::wanaku_url`].

mod api;
mod git;
mod jira;
mod model;
mod wanaku;

pub use jira::JiraIssue;
pub use model::{ActionsRun, BranchBuild, CheckRun, Comment, Fault, Item, Pr};

use anyhow::{Context, Result, bail};
use model::{Repo, State};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

/// What the server and the test share.
#[derive(Debug)]
struct Hub {
    remotes: PathBuf,
    state: Mutex<State>,
    /// Held while simhub changes a ref of a repository: Git refuses one of two
    /// updates of a ref at the same time.
    refs: tokio::sync::Mutex<()>,
}

impl Hub {
    fn lock(&self) -> MutexGuard<'_, State> {
        // A panic while holding the lock leaves the state as it was; a test
        // that panicked has failed already.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn path(&self, repo: &str) -> PathBuf {
        self.remotes.join(format!("{repo}.git"))
    }
}

/// A running simhub. The server stops when this is dropped.
#[derive(Debug)]
pub struct Simhub {
    hub: Arc<Hub>,
    addr: SocketAddr,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Simhub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Simhub {
    /// Start on a free local port, with the repositories under `root`.
    pub async fn start(root: &Path) -> Result<Self> {
        let remotes = root.join("remotes");
        std::fs::create_dir_all(&remotes)?;
        let hub = Arc::new(Hub {
            remotes,
            state: Mutex::default(),
            refs: tokio::sync::Mutex::default(),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let app = api::router(Arc::clone(&hub));
        let server = tokio::spawn(async move {
            // The server only ends when the test drops it.
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self { hub, addr, server })
    }

    /// The value for `HTTP_PROXY`, so that `gh` reaches this server.
    pub fn proxy(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Where the bare repositories are: `<remotes>/<owner>/<name>.git`.
    pub fn remotes(&self) -> &Path {
        &self.hub.remotes
    }

    /// The bare repository of `owner/name`.
    pub fn repo_path(&self, repo: &str) -> PathBuf {
        self.hub.path(repo)
    }

    /// Accept `token` as `login`.
    pub fn add_user(&self, login: &str, token: &str) {
        self.hub.lock().tokens.insert(token.into(), login.into());
    }

    /// Create `owner/name` with one commit on `main` holding `files`.
    pub async fn create_repo(&self, repo: &str, files: &[(&str, &str)]) -> Result<()> {
        let work = self
            .hub
            .remotes
            .join(format!(".seed-{}", repo.replace('/', "-")));
        git::seed(&work, &self.hub.path(repo), files).await?;
        let entry = Repo {
            full_name: repo.into(),
            ..Repo::default()
        };
        self.hub.lock().repos.insert(repo.to_lowercase(), entry);
        Ok(())
    }

    /// Give `login` write access to `repo`.
    pub fn grant(&self, repo: &str, login: &str) -> Result<()> {
        let mut state = self.hub.lock();
        let repo = state.repo_mut(repo).context("no such repository")?;
        repo.writers.push(login.into());
        Ok(())
    }

    /// Put a file on the default branch of `repo`, for the contents API alone.
    pub fn put_file(&self, repo: &str, path: &str, file: Vec<u8>) {
        let key = (repo.to_lowercase(), path.to_owned());
        self.hub.lock().files.insert(key, file);
    }

    /// Turn the issues of `repo` on, as its owner does for a fork in its
    /// settings.
    pub fn enable_issues(&self, repo: &str) -> Result<()> {
        let mut state = self.hub.lock();
        let repo = state.repo_mut(repo).context("no such repository")?;
        repo.has_issues = true;
        Ok(())
    }

    /// Open `issue` (its title, body, author, labels) and give back its
    /// number; the number and state are simhub's.
    pub fn open_issue(&self, repo: &str, issue: Item) -> Result<u64> {
        let mut state = self.hub.lock();
        let repo = state.repo_mut(repo).context("no such repository")?;
        let number = repo.next_number();
        repo.items.push(Item {
            number,
            open: true,
            pr: None,
            ..issue
        });
        Ok(number)
    }

    /// An issue or pull request as simhub holds it.
    pub fn item(&self, repo: &str, number: u64) -> Option<Item> {
        self.hub.lock().repo(repo)?.item(number).cloned()
    }

    /// The pull requests of `repo`, oldest first.
    pub fn pulls(&self, repo: &str) -> Vec<Item> {
        let state = self.hub.lock();
        let items = state
            .repo(repo)
            .map(|r| r.items.clone())
            .unwrap_or_default();
        items.into_iter().filter(|i| i.pr.is_some()).collect()
    }

    /// Merge pull request `number` as a person with the merge button would.
    pub async fn merge(&self, repo: &str, number: u64) -> Result<()> {
        api::merge(&self.hub, repo, number).await
    }

    /// Add a comment to issue or pull request `number` as `user`; gives
    /// back its id.
    pub fn add_comment(&self, repo: &str, number: u64, user: &str, body: &str) -> Result<u64> {
        let comment = Comment {
            user: user.into(),
            body: body.into(),
            ..Comment::default()
        };
        self.add(repo, number, comment, |item| Some(&mut item.comments))
    }

    /// Submit a review of pull request `number`: `state` is `APPROVED`,
    /// `CHANGES_REQUESTED` or `COMMENTED`. Gives back its id.
    pub fn add_review(&self, repo: &str, number: u64, review: Comment) -> Result<u64> {
        self.add(repo, number, review, |item| {
            item.pr.as_mut().map(|pr| &mut pr.reviews)
        })
    }

    /// Submit a review of pull request `number` together with its comment on a line,
    /// as GitHub shows them: nobody sees one without the other. Gives back the ids
    /// of both.
    pub fn add_review_with_line(
        &self,
        repo: &str,
        number: u64,
        (review, mut on_line): (Comment, Comment),
    ) -> Result<(u64, u64)> {
        let mut state = self.hub.lock();
        let (id, line_id) = (state.next_id(), state.next_id());
        let item = state.repo_mut(repo).and_then(|r| r.item_mut(number));
        let item = item.context("no such pull request")?;
        item.touch();
        let pr = item.pr.as_mut().context("no such pull request")?;
        (on_line.id, on_line.review, on_line.created_at) = (line_id, Some(id), model::now());
        pr.line_comments.push(on_line);
        pr.reviews.push(Comment {
            id,
            created_at: model::now(),
            ..review
        });
        Ok((id, line_id))
    }

    /// Have branch protection dismiss the approvals of a pull request at each push.
    pub fn dismiss_stale_approvals(&self, repo: &str) -> Result<()> {
        let mut state = self.hub.lock();
        let repo = state.repo_mut(repo).context("no such repository")?;
        repo.dismisses_stale = true;
        Ok(())
    }

    /// Comment on a line of pull request `number` (`path` and `line` set).
    /// Gives back its id.
    pub fn add_line_comment(&self, repo: &str, number: u64, comment: Comment) -> Result<u64> {
        self.add(repo, number, comment, |item| {
            item.pr.as_mut().map(|pr| &mut pr.line_comments)
        })
    }

    fn add(
        &self,
        repo: &str,
        number: u64,
        comment: Comment,
        list: impl FnOnce(&mut Item) -> Option<&mut Vec<Comment>>,
    ) -> Result<u64> {
        let mut state = self.hub.lock();
        let id = state.next_id();
        let Some(item) = state.repo_mut(repo).and_then(|r| r.item_mut(number)) else {
            bail!("no such issue or pull request");
        };
        item.touch();
        let list = list(item).context("no such issue or pull request")?;
        let created_at = Some(comment.created_at.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(model::now);
        list.push(Comment {
            id,
            created_at,
            ..comment
        });
        Ok(id)
    }

    /// Commit `files` on `branch` of `repo` as a person would, with a clone
    /// and a push. A comment on a line of one of the files that names its commit is
    /// outdated then. Gives back the new commit.
    pub async fn push(&self, repo: &str, branch: &str, files: &[(&str, &str)]) -> Result<String> {
        let work = self
            .hub
            .remotes
            .join(format!(".push-{}", repo.replace('/', "-")));
        let bare = self.hub.path(repo);
        let refs = self.hub.refs.lock().await;
        let pushed = git::push_files(&work, &bare, branch, files, "A change by someone").await?;
        drop(refs);
        self.hub.lock().outdate(repo, branch, files);
        Ok(pushed)
    }

    /// Fork `upstream` for `owner`, as the fork button does. Gives back the
    /// fork's `owner/name`.
    pub async fn fork(&self, upstream: &str, owner: &str) -> Result<String> {
        let name = upstream.split('/').nth(1).context("no repository name")?;
        api::clone_fork(&self.hub, upstream, &format!("{owner}/{name}")).await
    }

    /// As the author of `pull`, push `files` to a new branch `head_ref` of
    /// `head_repo`, started from its `main`, and open a pull request from it
    /// on `repo`. Gives back its number.
    pub async fn open_pull(
        &self,
        repo: &str,
        head: (&str, &str),
        pull: Item,
        files: &[(&str, &str)],
    ) -> Result<u64> {
        let (head_repo, head_ref) = head;
        let work = self
            .hub
            .remotes
            .join(format!(".pull-{}", head_repo.replace('/', "-")));
        let bare = self.hub.path(head_repo);
        let message = format!("{}: {}", pull.user, pull.title);
        let refs = self.hub.refs.lock().await;
        git::push_new_branch(&work, &bare, head_ref, files, &message).await?;
        drop(refs);
        self.propose(repo, head, "main", pull)
    }

    /// Open a pull request on `repo` from a branch that exists already, into
    /// `base`. Gives back its number.
    pub fn propose(&self, repo: &str, head: (&str, &str), base: &str, pull: Item) -> Result<u64> {
        let (head_repo, head_ref) = head;
        let mut state = self.hub.lock();
        let r = state.repo_mut(repo).context("no such repository")?;
        let number = r.next_number();
        r.items.push(Item {
            number,
            open: true,
            created_at: model::now(),
            pr: Some(Pr {
                head_repo: head_repo.into(),
                head_ref: head_ref.into(),
                base: base.into(),
                ..Pr::default()
            }),
            ..pull
        });
        Ok(number)
    }

    /// Replace the body of issue or pull request `number`, as a person
    /// editing it does: its "Blocked by" and "Depends on" lines are read from
    /// the body on each fetch, so this changes its dependencies too.
    pub fn edit_body(&self, repo: &str, number: u64, body: &str) -> Result<()> {
        let mut state = self.hub.lock();
        let item = state.repo_mut(repo).and_then(|r| r.item_mut(number));
        let item = item.context("no such issue or pull request")?;
        item.body = body.into();
        item.touch();
        Ok(())
    }

    /// Close issue or pull request `number` without merging it.
    pub fn close(&self, repo: &str, number: u64) -> Result<()> {
        let mut state = self.hub.lock();
        let item = state.repo_mut(repo).and_then(|r| r.item_mut(number));
        item.context("no such issue or pull request")?.open = false;
        Ok(())
    }

    /// Take `login`'s write access to `repo` away: the API says so, and Git
    /// refuses its pushes, as GitHub does once a permission is gone.
    pub fn revoke(&self, repo: &str, login: &str) -> Result<()> {
        {
            let mut state = self.hub.lock();
            let r = state.repo_mut(repo).context("no such repository")?;
            r.writers.retain(|w| !w.eq_ignore_ascii_case(login));
        }
        let hook = self.hub.path(repo).join("hooks/pre-receive");
        std::fs::create_dir_all(hook.parent().context("hook path has no parent")?)?;
        let script = format!(
            "#!/bin/sh\necho \"Permission to {repo}.git denied to {login}.\" >&2\nexit 1\n"
        );
        std::fs::write(&hook, script)?;
        let mut mode = std::fs::metadata(&hook)?.permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut mode, 0o755);
        std::fs::set_permissions(&hook, mode)?;
        Ok(())
    }

    /// Put `label` on issue or pull request `number`, as a person does.
    pub fn add_label(&self, repo: &str, number: u64, label: &str) -> Result<()> {
        let mut state = self.hub.lock();
        let item = state.repo_mut(repo).and_then(|r| r.item_mut(number));
        let item = item.context("no such issue or pull request")?;
        if !item.labels.iter().any(|l| l == label) {
            item.labels.push(label.to_owned());
        }
        item.touch();
        Ok(())
    }

    /// Ask `login` to review pull request `number`, as a person does.
    pub fn request_review(&self, repo: &str, number: u64, login: &str) -> Result<()> {
        let mut state = self.hub.lock();
        let item = state.repo_mut(repo).and_then(|r| r.item_mut(number));
        let item = item.context("no such pull request")?;
        let pr = item.pr.as_mut().context("not a pull request")?;
        pr.request_review(login);
        item.touch();
        Ok(())
    }

    /// Remove `label` from issue or pull request `number`, as a person does.
    pub fn remove_label(&self, repo: &str, number: u64, label: &str) -> Result<()> {
        let mut state = self.hub.lock();
        let item = state.repo_mut(repo).and_then(|r| r.item_mut(number));
        let item = item.context("no such issue or pull request")?;
        item.labels.retain(|l| l != label);
        item.touch();
        Ok(())
    }

    /// Record a check run on commit `sha` of `repo`, as CI reporting a result
    /// would. It does not touch the pull request: GitHub does not move a pull
    /// request's `updated_at` when a check finishes, so this exercises the
    /// ungated check-runs GET.
    pub fn add_check(&self, repo: &str, sha: &str, name: &str, conclusion: &str) -> Result<()> {
        let mut state = self.hub.lock();
        let id = state.next_id();
        let r = state.repo_mut(repo).context("no such repository")?;
        r.checks.entry(sha.to_owned()).or_default().push(CheckRun {
            id,
            name: name.to_owned(),
            conclusion: conclusion.to_owned(),
            summary: format!("{name} {conclusion}"),
            run: None,
        });
        Ok(())
    }

    /// Complete a GitHub Actions run on commit `sha` of `repo` with one job,
    /// `name`: a new run, or the next attempt of `run`. Gives back its id.
    pub fn finish_run(
        &self,
        repo: &str,
        sha: &str,
        run: Option<u64>,
        (name, conclusion): (&str, &str),
    ) -> Result<u64> {
        let mut state = self.hub.lock();
        let (id, check) = (run.unwrap_or_else(|| state.next_id()), state.next_id());
        let r = state.repo_mut(repo).context("no such repository")?;
        let known = r.runs.entry(id).or_insert_with(|| ActionsRun {
            sha: sha.to_owned(),
            completed: false,
            attempt: 1,
            build: None,
        });
        known.completed = true;
        r.checks.entry(sha.to_owned()).or_default().push(CheckRun {
            id: check,
            name: name.to_owned(),
            conclusion: conclusion.to_owned(),
            summary: format!("{name} {conclusion}"),
            run: Some(id),
        });
        Ok(id)
    }

    /// A push to `main` of `repo` ran `workflow`, which ended as `conclusion`
    /// after it printed `log`. Gives back the id of the run.
    pub fn build(&self, repo: &str, workflow: &str, conclusion: &str, log: &str) -> Result<u64> {
        let mut state = self.hub.lock();
        let id = state.next_id();
        let r = state.repo_mut(repo).context("no such repository")?;
        let build = BranchBuild {
            workflow: workflow.to_owned(),
            branch: "main".to_owned(),
            event: "push".to_owned(),
            conclusion: conclusion.to_owned(),
            log: log.to_owned(),
            created_at: model::now(),
        };
        let run = ActionsRun {
            sha: format!("{id:040x}"),
            completed: true,
            attempt: 1,
            build: Some(build),
        };
        r.runs.insert(id, run);
        Ok(id)
    }

    /// End the attempt a build is at.
    pub fn end_build(&self, repo: &str, id: u64, conclusion: &str) -> Result<()> {
        let mut state = self.hub.lock();
        let run = state.repo_mut(repo).and_then(|r| r.runs.get_mut(&id));
        let run = run.context("no such run")?;
        run.completed = true;
        let build = run.build.as_mut().context("not a build")?;
        conclusion.clone_into(&mut build.conclusion);
        Ok(())
    }

    /// Which attempt a GitHub Actions run is at.
    pub fn run_attempt(&self, repo: &str, run: u64) -> Option<u64> {
        let state = self.hub.lock();
        Some(state.repo(repo)?.runs.get(&run)?.attempt)
    }

    /// Make requests fail as `fault` says.
    pub fn fail(&self, fault: Fault) {
        self.hub.lock().faults.push(fault);
    }

    /// Drop the faults still waiting, so every request gets its route again.
    pub fn clear_faults(&self) {
        self.hub.lock().faults.clear();
    }

    /// The reactions added so far: (node id, content).
    pub fn reactions(&self) -> Vec<(String, String)> {
        self.hub.lock().reactions.clone()
    }

    /// The review-thread node ids resolved so far, in order.
    pub fn resolved_threads(&self) -> Vec<String> {
        self.hub.lock().resolved_threads.clone()
    }

    /// The base URL of the Jira stand-in, for a project's `jira.url`.
    pub fn jira_url(&self) -> String {
        format!("http://{}/jira", self.addr)
    }

    /// Create a Jira issue.
    pub fn add_jira_issue(&self, issue: JiraIssue) {
        self.hub.lock().jira.push(issue);
    }

    /// A Jira issue as simhub holds it.
    pub fn jira_issue(&self, key: &str) -> Option<JiraIssue> {
        let state = self.hub.lock();
        state.jira.iter().find(|i| i.key == key).cloned()
    }

    /// The base URL of the Wanaku stand-in, for `wanaku.api_url`.
    pub fn wanaku_url(&self) -> String {
        format!("http://{}/wanaku", self.addr)
    }

    /// The Wanaku forwards, by name, as simhub holds them.
    pub fn forwards(&self) -> std::collections::BTreeMap<String, serde_json::Value> {
        self.hub.lock().forwards.clone()
    }

    /// Add a forward as an operator would, by hand.
    pub fn add_forward(&self, forward: serde_json::Value) {
        let name = forward["name"].as_str().unwrap_or_default().to_owned();
        self.hub.lock().forwards.insert(name, forward);
    }

    /// The MCP server at `address` offers `entry`, one of `tools`,
    /// `resources` or `prompts`, to the next discovery.
    pub fn offer(&self, address: &str, kind: &str, entry: serde_json::Value) {
        let mut state = self.hub.lock();
        let offers = state.wanaku_offers.entry(address.to_owned()).or_default();
        offers.push((kind.to_owned(), entry));
    }

    /// Whether the MCP server at `address` stops answering Wanaku.
    pub fn set_down(&self, address: &str, down: bool) {
        let mut state = self.hub.lock();
        if down {
            state.wanaku_down.insert(address.to_owned());
        } else {
            state.wanaku_down.remove(address);
        }
    }

    /// Every request so far, as `METHOD /path?query`.
    pub fn requests(&self) -> Vec<String> {
        self.hub.lock().requests.clone()
    }

    /// Requests answered with `304 Not Modified`, as `METHOD /path?query`. A
    /// warm conditional GET lands here instead of costing a full answer.
    pub fn not_modified(&self) -> Vec<String> {
        self.hub.lock().not_modified.clone()
    }

    /// Requests answered with anything but `304 Not Modified`, as
    /// `METHOD /path?query`. Like `not_modified`, a request lands here when it
    /// is answered, while `requests` has it from the moment it comes in.
    pub fn full_cost(&self) -> Vec<String> {
        self.hub.lock().full_cost.clone()
    }

    /// Requests simhub had no route for. A test should assert there are none:
    /// a new call needs a route here first.
    pub fn unknown(&self) -> Vec<String> {
        self.hub.lock().unknown.clone()
    }

    /// Fail unless every request had a route.
    pub fn check_no_unknown(&self) -> Result<()> {
        let unknown = self.unknown();
        if !unknown.is_empty() {
            bail!("simhub has no route for: {unknown:?}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// Read pull request `number` eight times at once: each read fetches its
    /// head. Gives back the head each one shows.
    async fn heads_read_at_once(hub: &Simhub, number: u64) -> Vec<String> {
        let read = || {
            let hub = Arc::clone(&hub.hub);
            tokio::spawn(async move { api::pull(&hub, "me/app", number).await })
        };
        let mut heads = Vec::new();
        for shown in (0..8).map(|_| read()).collect::<Vec<_>>() {
            let shown = shown.await.unwrap().unwrap().unwrap();
            heads.push(shown["head"]["sha"].as_str().unwrap().to_owned());
        }
        heads
    }

    #[tokio::test]
    async fn updates_of_one_pull_request_at_once_all_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let hub = Simhub::start(dir.path()).await.unwrap();
        hub.create_repo("me/app", &[("README", "hi\n")])
            .await
            .unwrap();
        let pull = Item {
            title: "Add one".into(),
            user: "me".into(),
            ..Item::default()
        };
        let head = ("me/app", "one");
        let number = hub
            .open_pull("me/app", head, pull, &[("one", "0\n")])
            .await
            .unwrap();
        for round in 1..=5 {
            // The ref has to move: Git writes nothing when it is up to date.
            let text = format!("{round}\n");
            let pushed = hub.push("me/app", "one", &[("one", &text)]).await.unwrap();
            let heads = heads_read_at_once(&hub, number).await;
            assert!(heads.iter().all(|h| *h == pushed), "{heads:?}");
            let base = hub.repo_path("me/app");
            assert_eq!(git::pull_head(&base, number).await.unwrap(), pushed);
        }
    }
}
