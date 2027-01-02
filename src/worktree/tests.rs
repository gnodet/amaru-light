use super::*;

const ID: [&str; 4] = ["-c", "user.name=test", "-c", "user.email=test@example.com"];

/// A commit whose author is that of the machine's Git.
const fn by_git(message: &str) -> NewCommit<'_> {
    NewCommit {
        message,
        author: None,
    }
}
const FIX: NewCommit<'_> = by_git("fix");
const OUT: NewCommit<'_> = by_git("out");

/// Git on the daemon's own machine.
async fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    super::git(&LocalSite, cwd, args).await
}

pub(super) async fn run(cwd: &Path, args: &[&str]) -> String {
    git(cwd, args).await.unwrap()
}

/// A bare upstream `me/app` with one commit on main, and an empty fork `bot/app`.
async fn remotes(root: &Path) -> String {
    let seed = root.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    run(&seed, &["init", "--quiet", "-b", "main"]).await;
    std::fs::write(seed.join("README"), "hi\n").unwrap();
    run(&seed, &["add", "README"]).await;
    run(
        &seed,
        &[&ID[..], &["commit", "--quiet", "-m", "init"]].concat(),
    )
    .await;
    for (repo, source) in [("me/app.git", "seed"), ("bot/app.git", "seed")] {
        let dest = root.join("remotes").join(repo);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let (src, dst) = (root.join(source), dest.to_string_lossy().into_owned());
        run(
            root,
            &["clone", "--quiet", "--bare", &src.to_string_lossy(), &dst],
        )
        .await;
    }
    format!("file://{}/remotes/", root.display())
}

pub(super) struct Fixture {
    pub(super) dir: tempfile::TempDir,
    pub(super) ws: Workspace,
    pub(super) target: Target,
}

pub(super) async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = remotes(dir.path()).await;
    let ws = Workspace::new(&dir.path().join("state")).with_url_base(&base);
    let target = Target {
        upstream: "me/app".into(),
        fork: Some("bot/app".into()),
    };
    let mirror = ws.sync(&target).await.unwrap();
    run(&mirror, &["config", "user.name", "amaru"]).await;
    run(&mirror, &["config", "user.email", "amaru@example.com"]).await;
    Fixture { dir, ws, target }
}

async fn branches(remote: &Path) -> String {
    run(remote, &["branch", "--list", "amaru/*"]).await
}

/// The files that must stay out of every commit. The MCP files of omp and Grok
/// Build sit in the worktree, not under `.amaru/`.
fn write_amarus_own_files(worktree: &Path) {
    for file in [".amaru/result.json", ".omp/mcp.json", ".grok/config.toml"] {
        let file = worktree.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "{}").unwrap();
    }
}

#[tokio::test]
async fn commits_leftovers_and_pushes_to_the_fork() {
    let Fixture { dir, ws, target } = fixture().await;
    let wt = ws
        .create(&target, "amaru/1-fix", "upstream/main")
        .await
        .unwrap();
    assert_eq!(ws.ahead(&wt, "upstream/main").await.unwrap(), 0);
    std::fs::write(wt.join("fix.txt"), "fixed\n").unwrap();
    write_amarus_own_files(&wt);
    assert!(commit_everything(&ws, &wt, "fix").await);
    assert!(!commit_everything(&ws, &wt, "again").await);
    assert_eq!(ws.ahead(&wt, "upstream/main").await.unwrap(), 1);
    let (log, stat) = ws.summary(&wt, "upstream/main").await.unwrap();
    assert_eq!(log.trim(), "- fix");
    assert!(
        stat.contains("fix.txt") && stat.contains("1 file changed"),
        "{stat}"
    );
    ws.push(&wt, &target, "amaru/1-fix").await.unwrap();
    let remotes = dir.path().join("remotes");
    assert!(
        branches(&remotes.join("bot/app.git"))
            .await
            .contains("amaru/1-fix")
    );
    assert!(
        branches(&remotes.join("me/app.git"))
            .await
            .trim()
            .is_empty()
    );
}

#[tokio::test]
async fn stacks_reuses_and_removes_worktrees() {
    let Fixture {
        dir: _dir,
        ws,
        target,
    } = fixture().await;
    let wt = ws
        .create(&target, "amaru/1-fix", "upstream/main")
        .await
        .unwrap();
    std::fs::write(wt.join("fix.txt"), "fixed\n").unwrap();
    ws.commit_leftovers(&wt, FIX, |_| true).await.unwrap();
    let stacked = ws
        .create(&target, "amaru/2-next", "amaru/1-fix")
        .await
        .unwrap();
    assert_eq!(ws.ahead(&stacked, "upstream/main").await.unwrap(), 1);
    assert_eq!(
        ws.create(&target, "amaru/1-fix", "upstream/main")
            .await
            .unwrap(),
        wt
    );
    ws.remove("me/app", &wt).await.unwrap();
    assert!(!wt.exists());
    // Recreating the worktree keeps the branch's commits.
    let again = ws
        .create(&target, "amaru/1-fix", "upstream/main")
        .await
        .unwrap();
    assert_eq!(ws.ahead(&again, "upstream/main").await.unwrap(), 1);
}

/// Push a branch with one commit to the fork bare repo only, so it is on
/// `origin` but not fetched into the mirror.
async fn push_to_fork(dir: &Path, branch: &str) {
    let seed = dir.join("seed");
    run(&seed, &["checkout", "--quiet", "-b", branch]).await;
    std::fs::write(seed.join("parent.txt"), "parent\n").unwrap();
    run(&seed, &["add", "parent.txt"]).await;
    run(
        &seed,
        &[&ID[..], &["commit", "--quiet", "-m", "parent"]].concat(),
    )
    .await;
    let fork = dir.join("remotes/bot/app.git");
    run(&seed, &["push", "--quiet", &fork.to_string_lossy(), branch]).await;
}

#[tokio::test]
async fn fetches_stacked_base_from_origin() {
    let Fixture { dir, ws, target } = fixture().await;
    let mirror = ws.mirror("me/app");
    push_to_fork(dir.path(), "amaru/1-parent").await;
    // The mirror has not fetched origin, so the branch is not local.
    assert!(
        git(
            &mirror,
            &["rev-parse", "--verify", "--quiet", "amaru/1-parent"]
        )
        .await
        .is_err()
    );
    // Creating a worktree stacked on it fetches the branch from origin.
    let stacked = ws
        .create(&target, "amaru/2-child", "amaru/1-parent")
        .await
        .unwrap();
    assert!(stacked.join(".git").exists());
    assert_eq!(ws.ahead(&stacked, "amaru/1-parent").await.unwrap(), 0);
}

#[tokio::test]
async fn removes_locked_and_unknown_worktrees_and_nothing_else() {
    let Fixture {
        dir: _dir,
        ws,
        target,
    } = fixture().await;
    let kept = ws
        .create(&target, "amaru/1-fix", "upstream/main")
        .await
        .unwrap();
    let locked = ws
        .create(&target, "amaru/2-next", "upstream/main")
        .await
        .unwrap();
    std::fs::create_dir_all(locked.join("target/debug")).unwrap();
    let path = locked.to_string_lossy().into_owned();
    run(&ws.mirror("me/app"), &["worktree", "lock", &path]).await;
    ws.remove("me/app", &locked).await.unwrap();
    assert!(!locked.exists());
    // Removing twice is fine.
    ws.remove("me/app", &locked).await.unwrap();
    // A directory git does not know.
    let stray = ws.path_of("me/app", "amaru/9-stray");
    std::fs::create_dir_all(stray.join("target")).unwrap();
    assert_eq!(ws.worktrees().await.unwrap().len(), 2);
    ws.remove("me/app", &stray).await.unwrap();
    assert!(!stray.exists());
    assert_eq!(ws.worktrees().await.unwrap(), [("me/app".into(), kept)]);
    assert!(ws.remove("me/app", &ws.mirror("me/app")).await.is_err());
    let outside = stray.join("../../mirror/x");
    assert!(ws.remove("me/app", &outside).await.is_err());
}

async fn url(dir: &Path, args: &[&str]) -> String {
    run(dir, &[&["remote", "get-url"][..], args].concat())
        .await
        .trim()
        .to_owned()
}

/// Assert that `dir` fetches and pushes `origin` at `origin` and `upstream`
/// at `me/app`, under the remotes of `root`.
async fn assert_remotes(root: &Path, dir: &Path, origin: &str) {
    let base = format!("file://{}/remotes/", root.display());
    for (name, repo) in [("origin", origin), ("upstream", "me/app")] {
        let want = format!("{base}{repo}.git");
        assert_eq!(url(dir, &[name]).await, want, "{name}");
        assert_eq!(url(dir, &["--push", name]).await, want, "{name} push");
    }
    let names = run(dir, &["remote"]).await;
    assert_eq!(
        names.split_whitespace().collect::<Vec<_>>(),
        ["origin", "upstream"]
    );
}

#[tokio::test]
async fn origin_is_the_fork_and_upstream_the_repository() {
    let Fixture { dir, ws, target } = fixture().await;
    let wt = ws
        .create(&target, "amaru/1-fix", "upstream/main")
        .await
        .unwrap();
    assert_remotes(dir.path(), &ws.mirror("me/app"), "bot/app").await;
    assert_remotes(dir.path(), &wt, "bot/app").await;
}

#[tokio::test]
async fn puts_back_remotes_the_agent_changed() {
    let Fixture { dir, ws, target } = fixture().await;
    let wt = ws
        .create(&target, "amaru/1-fix", "upstream/main")
        .await
        .unwrap();
    let elsewhere = "file:///nowhere.git";
    run(&wt, &["remote", "set-url", "origin", elsewhere]).await;
    run(&wt, &["remote", "set-url", "--push", "upstream", elsewhere]).await;
    run(&wt, &["remote", "add", "fork", elsewhere]).await;
    ws.ensure_remotes(&target, Some(&wt)).await.unwrap();
    assert_remotes(dir.path(), &wt, "bot/app").await;
    // Running it again changes nothing.
    ws.ensure_remotes(&target, Some(&wt)).await.unwrap();
    assert_remotes(dir.path(), &wt, "bot/app").await;
    // The push checks the remotes too, so a change right before it is undone.
    std::fs::write(wt.join("fix.txt"), "fixed\n").unwrap();
    ws.commit_leftovers(&wt, FIX, |_| true).await.unwrap();
    run(&wt, &["remote", "set-url", "--push", "origin", elsewhere]).await;
    ws.push(&wt, &target, "amaru/1-fix").await.unwrap();
    let remotes = dir.path().join("remotes");
    assert!(
        branches(&remotes.join("bot/app.git"))
            .await
            .contains("amaru/1-fix")
    );
    assert!(
        branches(&remotes.join("me/app.git"))
            .await
            .trim()
            .is_empty()
    );
}

/// A clone without remotes has none, but one whose settings Git cannot read is
/// a failure: taken for a missing remote, it would be added again.
#[tokio::test]
async fn tells_no_remotes_from_settings_git_cannot_read() {
    let dir = tempfile::tempdir().unwrap();
    run(dir.path(), &["init", "--quiet"]).await;
    let urls = RemoteUrls::read(&LocalSite, dir.path()).await.unwrap();
    assert_eq!((urls.fetch("origin"), urls.push("origin")), (None, None));
    std::fs::write(dir.path().join(".git/config"), "[remote\n").unwrap();
    assert!(RemoteUrls::read(&LocalSite, dir.path()).await.is_err());
}

#[tokio::test]
async fn keeps_remotes_a_url_rewrite_points_elsewhere() {
    let Fixture { dir, ws, target } = fixture().await;
    // A user's own rewrite, as for SSH: `get-url` would show the rewritten
    // URL, which must not count as a changed remote.
    let mirror = ws.mirror("me/app");
    let base = format!("file://{}/remotes/", dir.path().display());
    let rewrite = ["config", "url.https://example.com/.insteadOf", &base];
    run(&mirror, &rewrite).await;
    assert!(
        url(&mirror, &["origin"])
            .await
            .starts_with("https://example.com/")
    );
    let wt = ws
        .create(&target, "amaru/1-fix", "upstream/main")
        .await
        .unwrap();
    ws.ensure_remotes(&target, Some(&wt)).await.unwrap();
}

#[tokio::test]
async fn moves_an_old_clone_to_the_origin_fork_layout() {
    let dir = tempfile::tempdir().unwrap();
    let base = remotes(dir.path()).await;
    let ws = Workspace::new(&dir.path().join("state")).with_url_base(&base);
    // The layout of earlier versions: origin = upstream, fork = the fork.
    let mirror = ws.mirror("me/app");
    std::fs::create_dir_all(mirror.parent().unwrap()).unwrap();
    let (upstream, fork) = (format!("{base}me/app.git"), format!("{base}bot/app.git"));
    let dest = mirror.to_string_lossy().into_owned();
    run(dir.path(), &["clone", "--quiet", &upstream, &dest]).await;
    run(&mirror, &["remote", "add", "fork", &fork]).await;
    let target = Target {
        upstream: "me/app".into(),
        fork: Some("bot/app".into()),
    };
    ws.sync(&target).await.unwrap();
    assert_remotes(dir.path(), &mirror, "bot/app").await;
    run(&mirror, &["rev-parse", "--verify", "upstream/main"]).await;
}

#[tokio::test]
async fn without_a_fork_both_remotes_are_the_repository() {
    let dir = tempfile::tempdir().unwrap();
    let base = remotes(dir.path()).await;
    let ws = Workspace::new(&dir.path().join("state")).with_url_base(&base);
    let target = Target {
        upstream: "me/app".into(),
        fork: None,
    };
    let mirror = ws.sync(&target).await.unwrap();
    assert_remotes(dir.path(), &mirror, "me/app").await;
    run(&mirror, &["rev-parse", "--verify", "upstream/main"]).await;
}

/// A worktree for `amaru/1-fix` with one commit, pushed to the fork, and
/// the commit that push left there.
async fn pushed_branch() -> (Fixture, PathBuf, String) {
    let fx = fixture().await;
    let branch = "amaru/1-fix";
    let wt = fx
        .ws
        .create(&fx.target, branch, "upstream/main")
        .await
        .unwrap();
    assert_eq!(fx.ws.pushed(&wt, branch).await.unwrap(), None);
    std::fs::write(wt.join("fix.txt"), "one\n").unwrap();
    fx.ws
        .commit_leftovers(&wt, by_git("one"), |_| true)
        .await
        .unwrap();
    fx.ws.push(&wt, &fx.target, branch).await.unwrap();
    let first = fx.ws.pushed(&wt, branch).await.unwrap().unwrap();
    (fx, wt, first)
}

async fn commit_all(wt: &Path, message: &str, amend: bool) {
    let mut args = vec!["commit", "--quiet", "--all", "-m", message];
    if amend {
        args.push("--amend");
    }
    run(wt, &[&ID[..], &args[..]].concat()).await;
}

#[tokio::test]
async fn force_push_replaces_only_the_branch_it_expects() {
    let (
        Fixture {
            dir: _dir,
            ws,
            target,
        },
        wt,
        first,
    ) = pushed_branch().await;
    let branch = "amaru/1-fix";
    assert!(ws.contains(&wt, &first).await.unwrap());
    // Rewrite the commit, as a rebase does.
    std::fs::write(wt.join("fix.txt"), "two\n").unwrap();
    commit_all(&wt, "two", true).await;
    assert!(!ws.contains(&wt, &first).await.unwrap());
    assert!(ws.push(&wt, &target, branch).await.is_err());
    // Someone else's push in between is never overwritten.
    let stale = "0000000000000000000000000000000000000001";
    assert!(ws.force_push(&wt, &target, branch, stale).await.is_err());
    assert_eq!(ws.pushed(&wt, branch).await.unwrap().unwrap(), first);
    ws.force_push(&wt, &target, branch, &first).await.unwrap();
    let head = run(&wt, &["rev-parse", "HEAD"]).await;
    assert_eq!(ws.pushed(&wt, branch).await.unwrap().unwrap(), head.trim());
}

#[tokio::test]
async fn sees_an_unfinished_rebase() {
    let (Fixture { dir: _dir, ws, .. }, wt, _) = pushed_branch().await;
    assert_eq!(ws.unfinished(&wt).await.unwrap(), None);
    run(&wt, &["checkout", "--quiet", "-b", "side", "HEAD~1"]).await;
    std::fs::write(wt.join("fix.txt"), "theirs\n").unwrap();
    run(&wt, &["add", "fix.txt"]).await;
    commit_all(&wt, "theirs", false).await;
    assert!(
        git(&wt, &["rebase", "--quiet", "amaru/1-fix"])
            .await
            .is_err()
    );
    assert_eq!(ws.unfinished(&wt).await.unwrap(), Some("a rebase"));
    run(&wt, &["rebase", "--abort"]).await;
    assert_eq!(ws.unfinished(&wt).await.unwrap(), None);
}

/// An agent that resolves a conflict goes on with `git rebase --continue`,
/// which cleans the commit's message up.
#[tokio::test]
async fn a_subject_that_starts_with_an_issue_number_survives_a_conflict() {
    let (Fixture { dir: _dir, ws, .. }, wt, _) = pushed_branch().await;
    run(
        &wt,
        &["checkout", "--quiet", "-b", "other", "upstream/main"],
    )
    .await;
    std::fs::write(wt.join("fix.txt"), "theirs\n").unwrap();
    let subject = "#342: read the attribute";
    ws.commit_leftovers(&wt, by_git(subject), |_| true)
        .await
        .unwrap();
    assert!(git(&wt, &["rebase", "amaru/1-fix"]).await.is_err());
    std::fs::write(wt.join("fix.txt"), "both\n").unwrap();
    run(&wt, &["add", "fix.txt"]).await;
    run(&wt, &["-c", "core.editor=true", "rebase", "--continue"]).await;
    let last = run(&wt, &["log", "-1", "--format=%s"]).await;
    assert_eq!(last.trim(), subject);
}

#[tokio::test]
async fn counts_merge_commits_on_the_branch() {
    let (Fixture { dir: _dir, ws, .. }, wt, _) = pushed_branch().await;
    run(&wt, &["checkout", "--quiet", "-b", "side", "HEAD~1"]).await;
    std::fs::write(wt.join("other.txt"), "x\n").unwrap();
    ws.commit_leftovers(&wt, by_git("other"), |_| true)
        .await
        .unwrap();
    run(&wt, &["checkout", "--quiet", "amaru/1-fix"]).await;
    assert_eq!(ws.merges(&wt, "upstream/main").await.unwrap(), 0);
    let merge = ["merge", "--quiet", "--no-edit", "side"];
    run(&wt, &[&ID[..], &merge[..]].concat()).await;
    assert_eq!(ws.merges(&wt, "upstream/main").await.unwrap(), 1);
}

async fn commit_everything(ws: &Workspace, wt: &Path, message: &str) -> bool {
    let leftovers = ws
        .commit_leftovers(wt, by_git(message), |_| true)
        .await
        .unwrap();
    leftovers.committed
}

#[tokio::test]
async fn clones_again_over_what_a_failed_clone_left() {
    let dir = tempfile::tempdir().unwrap();
    let base = remotes(dir.path()).await;
    let ws = Workspace::new(&dir.path().join("state")).with_url_base(&base);
    let target = Target {
        upstream: "me/app".into(),
        fork: None,
    };
    let mirror = ws.mirror("me/app");
    std::fs::create_dir_all(mirror.join("state/repos")).unwrap();
    ws.sync(&target).await.unwrap();
    assert!(mirror.join("README").is_file());
    assert!(!mirror.join("state").exists());
}

async fn new_branch(ws: &Workspace, target: &Target) -> PathBuf {
    let branch = "amaru/1-fix";
    ws.create(target, branch, "upstream/main").await.unwrap()
}

#[tokio::test]
async fn commits_only_the_new_files_of_the_change() {
    let Fixture {
        dir: _d,
        ws,
        target,
    } = fixture().await;
    let wt = new_branch(&ws, &target).await;
    std::fs::write(wt.join("fix.txt"), "fixed\n").unwrap();
    std::fs::write(wt.join("build.log"), "noise\n").unwrap();
    std::fs::write(wt.join("README"), "changed by a tool\n").unwrap();
    let only_fix = |f: &str| f == "fix.txt";
    let leftovers = ws.commit_leftovers(&wt, FIX, only_fix).await.unwrap();
    assert!(leftovers.committed);
    assert_eq!(leftovers.left, ["build.log"]);
    assert_eq!(ws.untracked(&wt).await.unwrap(), ["build.log"]);
    let changed = ws.changed(&wt, "upstream/main").await.unwrap();
    assert_eq!(changed, ["README", "fix.txt"]);
}

#[tokio::test]
async fn leaves_files_out_of_the_branch() {
    let Fixture {
        dir: _d,
        ws,
        target,
    } = fixture().await;
    let wt = new_branch(&ws, &target).await;
    std::fs::write(wt.join("fix.txt"), "fixed\n").unwrap();
    std::fs::write(wt.join("README"), "changed by a tool\n").unwrap();
    commit_everything(&ws, &wt, "fix").await;
    let leave = async |file: &str| {
        let files = [file.to_owned()];
        ws.leave_out(&wt, "upstream/main", &files, OUT)
            .await
            .unwrap()
    };
    assert!(leave("README").await);
    assert_eq!(ws.changed(&wt, "upstream/main").await.unwrap(), ["fix.txt"]);
    assert_eq!(std::fs::read_to_string(wt.join("README")).unwrap(), "hi\n");
    assert!(leave("fix.txt").await);
    assert!(ws.changed(&wt, "upstream/main").await.unwrap().is_empty());
    assert!(
        !wt.join("fix.txt").exists(),
        "the checks would see a file that is not pushed"
    );
    assert!(!leave("fix.txt").await);
}

/// A throwaway clone of the fork with `branch` checked out, from
/// `origin/<branch>` when it exists or from `main` otherwise.
async fn contributor_clone(dir: &Path, branch: &str) -> PathBuf {
    let fork = dir
        .join("remotes/bot/app.git")
        .to_string_lossy()
        .into_owned();
    let work = dir.join("contrib");
    if !work.exists() {
        run(dir, &["clone", "--quiet", &fork, &work.to_string_lossy()]).await;
    }
    run(&work, &["fetch", "--quiet", "origin"]).await;
    let start = format!("origin/{branch}");
    let base = if git(&work, &["rev-parse", "--verify", "--quiet", &start])
        .await
        .is_ok()
    {
        start
    } else {
        "origin/main".to_owned()
    };
    run(&work, &["checkout", "--quiet", "-B", branch, &base]).await;
    work
}

/// Commit `file` to `branch` in a throwaway clone of the fork and push it, as
/// a contributor pushing to their pull request's branch. Gives the commit.
async fn contributor_push(dir: &Path, branch: &str, file: &str, content: &str) -> String {
    let work = contributor_clone(dir, branch).await;
    std::fs::write(work.join(file), content).unwrap();
    run(&work, &["add", file]).await;
    run(
        &work,
        &[&ID[..], &["commit", "--quiet", "-m", "contrib"]].concat(),
    )
    .await;
    run(&work, &["push", "--quiet", "origin", branch]).await;
    git(&work, &["rev-parse", "HEAD"])
        .await
        .unwrap()
        .trim()
        .to_owned()
}

#[tokio::test]
async fn fetch_pushed_and_foreign_see_the_contributors_commits() {
    let Fixture { dir, ws, target } = fixture().await;
    let wt = new_branch(&ws, &target).await;
    std::fs::write(wt.join("feature.txt"), "amaru\n").unwrap();
    commit_everything(&ws, &wt, "amaru work").await;
    ws.push(&wt, &target, "feat").await.unwrap();
    let seen = ws.head(&wt).await.unwrap();

    // No other push yet: the remote tip is what the worktree pushed.
    assert_eq!(
        ws.fetch_pushed(&wt, "feat").await.unwrap().as_deref(),
        Some(seen.trim())
    );
    assert_eq!(
        ws.foreign(&wt, seen.trim(), Some(seen.trim()))
            .await
            .unwrap(),
        0
    );
    // A branch that is gone on origin.
    assert_eq!(ws.fetch_pushed(&wt, "gone").await.unwrap(), None);

    // The contributor pushes a commit on top: foreign counts it.
    let tip = contributor_push(dir.path(), "feat", "theirs.txt", "theirs\n").await;
    let fetched = ws.fetch_pushed(&wt, "feat").await.unwrap().unwrap();
    assert_eq!(fetched, tip);
    assert_eq!(ws.foreign(&wt, &tip, Some(seen.trim())).await.unwrap(), 1);
    assert_eq!(ws.merge_base(&wt, "HEAD", &tip).await.unwrap(), seen.trim());
}

/// A worktree on `feat` with `feature.txt`, pushed, and an unpushed local
/// `more.txt` commit on top. Gives the worktree and the pushed commit.
async fn amaru_work_on_feat(ws: &Workspace, target: &Target) -> (PathBuf, String) {
    let wt = new_branch(ws, target).await;
    std::fs::write(wt.join("feature.txt"), "amaru\n").unwrap();
    commit_everything(ws, &wt, "amaru base").await;
    ws.push(&wt, target, "feat").await.unwrap();
    let seen = ws.head(&wt).await.unwrap();
    std::fs::write(wt.join("more.txt"), "more\n").unwrap();
    commit_everything(ws, &wt, "amaru more").await;
    (wt, seen)
}

#[tokio::test]
async fn rebase_onto_keeps_the_contributors_commit() {
    let Fixture { dir, ws, target } = fixture().await;
    let (wt, seen) = amaru_work_on_feat(&ws, &target).await;
    // The contributor pushes a non-conflicting commit; take it in.
    let tip = contributor_push(dir.path(), "feat", "theirs.txt", "theirs\n").await;
    ws.fetch_pushed(&wt, "feat").await.unwrap();
    assert!(ws.rebase_onto(&wt, &tip, &seen).await.unwrap());
    // The contributor's commit is in the history, the daemon's work on top.
    assert!(ws.contains(&wt, &tip).await.unwrap());
    assert_eq!(
        std::fs::read_to_string(wt.join("theirs.txt")).unwrap(),
        "theirs\n"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("more.txt")).unwrap(),
        "more\n"
    );
}

/// The branch sits on a commit that its new base dropped, and has a commit of the
/// base merged in that the base reverted since: neither comes back.
#[tokio::test]
async fn rebase_own_leaves_out_the_old_base_and_what_the_new_one_has() {
    let Fixture {
        dir: _d,
        ws,
        target,
    } = fixture().await;
    let wt = new_branch(&ws, &target).await;
    let change = async |branch: &str, file: &str| {
        run(&wt, &["checkout", "--quiet", branch]).await;
        std::fs::write(wt.join(file), "x\n").unwrap();
        run(&wt, &["add", file]).await;
        run(&wt, &["commit", "--quiet", "-m", file]).await;
        ws.head(&wt).await.unwrap()
    };
    run(&wt, &["branch", "new-base"]).await;
    let dropped = change("amaru/1-fix", "dropped").await;
    let reverted = change("new-base", "reverted").await;
    run(&wt, &["revert", "--no-edit", &reverted]).await;
    run(&wt, &["checkout", "--quiet", "amaru/1-fix"]).await;
    run(&wt, &["merge", "--quiet", "--no-edit", &reverted]).await;
    change("amaru/1-fix", "own").await;
    assert!(ws.rebase_own(&wt, "new-base", &dropped).await.unwrap());
    let own = run(&wt, &["log", "--format=%s", "new-base..HEAD"]).await;
    assert_eq!(own.trim(), "own");
    assert!(!wt.join("dropped").exists() && !wt.join("reverted").exists());
}

#[tokio::test]
async fn rebase_onto_aborts_on_a_conflict() {
    let Fixture { dir, ws, target } = fixture().await;
    let (wt, seen) = amaru_work_on_feat(&ws, &target).await;
    // The contributor edits the same file the daemon did: the rebase conflicts
    // and the branch is left exactly as it was.
    let before = ws.head(&wt).await.unwrap();
    let conflict = contributor_push(dir.path(), "feat", "more.txt", "theirs\n").await;
    ws.fetch_pushed(&wt, "feat").await.unwrap();
    assert!(!ws.rebase_onto(&wt, &conflict, &seen).await.unwrap());
    assert_eq!(
        ws.head(&wt).await.unwrap(),
        before,
        "a failed rebase is aborted"
    );
    assert_eq!(ws.unfinished(&wt).await.unwrap(), None);
}

#[tokio::test]
async fn cherry_pick_range_drops_an_already_applied_commit() {
    // A contributor commit whose change the daemon has already made is
    // redundant: the range still applies, the redundant commit dropped and the
    // rest picked, without `cherry-pick --empty=drop` (which needs Git 2.45).
    let Fixture { dir, ws, target } = fixture().await;
    let wt = new_branch(&ws, &target).await;
    std::fs::write(wt.join("feature.txt"), "amaru\n").unwrap();
    commit_everything(&ws, &wt, "amaru base").await;
    ws.push(&wt, &target, "feat").await.unwrap();
    let seen = ws.head(&wt).await.unwrap().trim().to_owned();

    // The contributor pushes a commit the daemon also makes (redundant) and a
    // new one on top.
    contributor_push(dir.path(), "feat", "shared.txt", "shared\n").await;
    let tip = contributor_push(dir.path(), "feat", "theirs.txt", "theirs\n").await;
    ws.fetch_pushed(&wt, "feat").await.unwrap();

    // The daemon has already added the same `shared.txt`.
    std::fs::write(wt.join("shared.txt"), "shared\n").unwrap();
    commit_everything(&ws, &wt, "amaru adds shared").await;

    assert!(ws.cherry_pick_range(&wt, &seen, &tip).await.unwrap());
    assert_eq!(
        std::fs::read_to_string(wt.join("theirs.txt")).unwrap(),
        "theirs\n"
    );
    assert_eq!(ws.unfinished(&wt).await.unwrap(), None);
}

#[tokio::test]
async fn cherry_pick_range_aborts_on_a_conflict() {
    // A real conflict is not an empty commit: it is aborted, leaving HEAD as it
    // was, so the caller can give the agent a turn.
    let Fixture { dir, ws, target } = fixture().await;
    let wt = new_branch(&ws, &target).await;
    std::fs::write(wt.join("feature.txt"), "amaru\n").unwrap();
    commit_everything(&ws, &wt, "amaru base").await;
    ws.push(&wt, &target, "feat").await.unwrap();
    let seen = ws.head(&wt).await.unwrap().trim().to_owned();

    // The contributor and the daemon change the same file to different values.
    let tip = contributor_push(dir.path(), "feat", "feature.txt", "theirs\n").await;
    ws.fetch_pushed(&wt, "feat").await.unwrap();
    std::fs::write(wt.join("feature.txt"), "mine\n").unwrap();
    commit_everything(&ws, &wt, "amaru edits feature").await;

    let before = ws.head(&wt).await.unwrap();
    assert!(!ws.cherry_pick_range(&wt, &seen, &tip).await.unwrap());
    assert_eq!(ws.head(&wt).await.unwrap(), before, "a conflict is aborted");
    assert_eq!(ws.unfinished(&wt).await.unwrap(), None);
}

#[tokio::test]
async fn cherry_pick_range_aborts_when_a_pick_fails_before_its_merge() {
    // A pick can fail before git starts the merge, here with an untracked file
    // where a commit adds one. git writes no `CHERRY_PICK_HEAD` but leaves the
    // sequencer and the commit it already picked; the range is still aborted, so
    // HEAD goes back and a later pick is not refused as already in progress.
    let Fixture { dir, ws, target } = fixture().await;
    let wt = new_branch(&ws, &target).await;
    std::fs::write(wt.join("feature.txt"), "amaru\n").unwrap();
    commit_everything(&ws, &wt, "amaru base").await;
    ws.push(&wt, &target, "feat").await.unwrap();
    let seen = ws.head(&wt).await.unwrap().trim().to_owned();

    // The contributor pushes a clean commit, then one that adds `blocked.txt`.
    contributor_push(dir.path(), "feat", "clean.txt", "clean\n").await;
    let tip = contributor_push(dir.path(), "feat", "blocked.txt", "theirs\n").await;
    ws.fetch_pushed(&wt, "feat").await.unwrap();

    // An untracked file sits where the second commit adds one: the pick stops
    // before its merge, after taking the first commit.
    std::fs::write(wt.join("blocked.txt"), "in the way\n").unwrap();
    let before = ws.head(&wt).await.unwrap();
    assert!(!ws.cherry_pick_range(&wt, &seen, &tip).await.unwrap());
    assert_eq!(ws.head(&wt).await.unwrap(), before, "the pick is aborted");
    assert_eq!(ws.unfinished(&wt).await.unwrap(), None);

    // With the obstacle gone, a later pick is not refused as already running.
    std::fs::remove_file(wt.join("blocked.txt")).unwrap();
    assert!(ws.cherry_pick_range(&wt, &seen, &tip).await.unwrap());
    assert_eq!(
        std::fs::read_to_string(wt.join("blocked.txt")).unwrap(),
        "theirs\n"
    );
}

#[test]
fn measures_every_file_or_fails() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("wt");
    std::fs::create_dir_all(root.join("target")).unwrap();
    std::fs::write(root.join("a"), vec![0u8; 100]).unwrap();
    std::fs::write(root.join("target/b"), vec![0u8; 50]).unwrap();
    assert_eq!(measure_usage(&root).unwrap(), 150);

    // A worktree deleted before its walk: gone, not 0 bytes.
    let gone = measure_usage(&dir.path().join("deleted")).unwrap_err();
    assert_eq!(gone.kind(), std::io::ErrorKind::NotFound);

    // A directory that cannot be read fails the measure instead of giving a
    // partial size, where the best-effort walk skips it.
    let locked = root.join("target");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let measured = measure_usage(&root);
    let best_effort = disk_usage(&root);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        measured.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert_eq!(best_effort, 100);
}

/// Push a branch off main with `file` holding `content` to the fork.
async fn fork_branch(dir: &Path, branch: &str, file: &str, content: &str) {
    let seed = dir.join("seed");
    run(&seed, &["checkout", "--quiet", "-B", branch, "main"]).await;
    std::fs::write(seed.join(file), content).unwrap();
    run(&seed, &["add", file]).await;
    run(
        &seed,
        &[&ID[..], &["commit", "--quiet", "-m", branch]].concat(),
    )
    .await;
    let fork = dir.join("remotes/bot/app.git");
    let refspec = format!("+{branch}:{branch}");
    run(
        &seed,
        &["push", "--quiet", &fork.to_string_lossy(), &refspec],
    )
    .await;
}

/// A base named `feature` is gone when `feature/x` becomes one: Git itself
/// cannot keep a ref for both.
#[tokio::test]
async fn keeps_bases_whose_names_begin_alike() {
    assert_eq!(kept_base("a/b%2F"), "refs/amaru/base/a%2Fb%252F");
    let Fixture { dir, ws, target } = fixture().await;
    let bare = dir.path().join("remotes").join("me/app.git");
    run(&bare, &["branch", "feature", "main"]).await;
    let first = ws.fetch_base(&target.upstream, "feature").await.unwrap();
    run(&bare, &["branch", "-D", "feature"]).await;
    run(&bare, &["branch", "feature/x", "main"]).await;
    ws.fetch_base(&target.upstream, "feature/x").await.unwrap();
    let mirror = ws.mirror(&target.upstream);
    ws.resolve(&mirror, &first).await.unwrap();
}

/// Fetch the parents and give them as `merge_parents` takes them.
async fn parents(ws: &Workspace, target: &Target, branches: &[&str]) -> Vec<(String, String)> {
    let mirror = ws.mirror(&target.upstream);
    let mut out = Vec::new();
    for branch in branches {
        let tracking = ws.fetch_ref(target, branch).await.unwrap();
        let tip = ws.resolve(&mirror, &tracking).await.unwrap();
        out.push(((*branch).to_owned(), tip));
    }
    out
}

/// The integration commit of `parents` on `upstream/main`.
async fn built(ws: &Workspace, target: &Target, parents: &[(String, String)]) -> String {
    let merged = ws
        .merge_parents(target, "upstream/main", parents)
        .await
        .unwrap();
    let Merged::Built(tip) = merged else {
        unreachable!("{merged:?}");
    };
    tip
}

#[tokio::test]
async fn merges_the_parents_in_order_onto_the_base() {
    let Fixture { dir, ws, target } = fixture().await;
    fork_branch(dir.path(), "amaru/1-a", "a.txt", "a\n").await;
    fork_branch(dir.path(), "amaru/2-b", "b.txt", "b\n").await;
    let both = parents(&ws, &target, &["amaru/1-a", "amaru/2-b"]).await;
    let tip = built(&ws, &target, &both).await;
    let mirror = ws.mirror("me/app");
    for ancestor in [&both[0].1, &both[1].1, "upstream/main"] {
        assert!(ws.is_ancestor(&mirror, ancestor, &tip).await.unwrap());
    }
    let files = run(&mirror, &["ls-tree", "--name-only", &tip]).await;
    assert_eq!(
        files.split_whitespace().collect::<Vec<_>>(),
        ["README", "a.txt", "b.txt"]
    );
    // One merge per parent, in order: the last brings in the second parent,
    // on top of the one that brought in the first.
    let last = run(&mirror, &["rev-parse", &format!("{tip}^2")]).await;
    assert_eq!(last.trim(), both[1].1);
    let before = run(&mirror, &["rev-parse", &format!("{tip}^1^2")]).await;
    assert_eq!(before.trim(), both[0].1);
}

#[tokio::test]
async fn pushes_and_deletes_an_integration_branch() {
    let Fixture { dir, ws, target } = fixture().await;
    fork_branch(dir.path(), "amaru/1-a", "a.txt", "a\n").await;
    fork_branch(dir.path(), "amaru/2-b", "b.txt", "b\n").await;
    let both = parents(&ws, &target, &["amaru/1-a", "amaru/2-b"]).await;
    let tip = built(&ws, &target, &both).await;
    let name = "amaru/3-c-base";
    ws.push_integration(&target, &tip, name).await.unwrap();
    let fork = dir.path().join("remotes/bot/app.git");
    assert_eq!(run(&fork, &["rev-parse", name]).await.trim(), tip);
    let mirror = ws.mirror("me/app");
    let tracking = run(&mirror, &["rev-parse", &format!("origin/{name}")]).await;
    assert_eq!(tracking.trim(), tip);
    ws.delete_remote_branch(&target, name).await.unwrap();
    assert!(!branches(&fork).await.contains(name));
}

#[tokio::test]
async fn names_the_parents_that_conflict() {
    let Fixture { dir, ws, target } = fixture().await;
    fork_branch(dir.path(), "amaru/1-a", "a.txt", "a\n").await;
    fork_branch(dir.path(), "amaru/2-b", "same.txt", "b\n").await;
    fork_branch(dir.path(), "amaru/4-d", "same.txt", "d\n").await;
    let three = parents(&ws, &target, &["amaru/1-a", "amaru/2-b", "amaru/4-d"]).await;
    let merged = ws
        .merge_parents(&target, "upstream/main", &three)
        .await
        .unwrap();
    let Merged::Clash { at, with, onto } = merged else {
        unreachable!("{merged:?}");
    };
    assert_eq!((at, with), (2, 1));
    // Where it stopped: main with the first two parents merged in.
    let mirror = ws.mirror("me/app");
    for ancestor in [&three[0].1, &three[1].1] {
        assert!(ws.is_ancestor(&mirror, ancestor, &onto).await.unwrap());
    }
}

#[tokio::test]
async fn names_a_parent_that_conflicts_with_the_base_alone() {
    let Fixture { dir, ws, target } = fixture().await;
    fork_branch(dir.path(), "amaru/1-a", "a.txt", "a\n").await;
    fork_branch(dir.path(), "amaru/5-e", "README", "e\n").await;
    let seed = dir.path().join("seed");
    run(&seed, &["checkout", "--quiet", "main"]).await;
    std::fs::write(seed.join("README"), "changed\n").unwrap();
    let commit = [&ID[..], &["commit", "--quiet", "-am", "main"]].concat();
    run(&seed, &commit).await;
    let upstream = dir.path().join("remotes/me/app.git");
    let upstream = upstream.to_string_lossy();
    run(&seed, &["push", "--quiet", &upstream, "main"]).await;
    ws.sync(&target).await.unwrap();
    let two = parents(&ws, &target, &["amaru/1-a", "amaru/5-e"]).await;
    let merged = ws
        .merge_parents(&target, "upstream/main", &two)
        .await
        .unwrap();
    assert_eq!(merged, Merged::Base(1));
}

/// Two parents that change `same.txt` each their own way, and where their
/// merge stops: on main with the first merged in.
async fn clashing_parents(f: &Fixture) -> (Vec<(String, String)>, String) {
    clashing_parents_in(f, "same.txt").await
}

/// As [`clashing_parents`], with the two parents changing `file`.
async fn clashing_parents_in(f: &Fixture, file: &str) -> (Vec<(String, String)>, String) {
    fork_branch(f.dir.path(), "amaru/1-a", file, "a\n").await;
    fork_branch(f.dir.path(), "amaru/2-b", file, "b\n").await;
    let both = parents(&f.ws, &f.target, &["amaru/1-a", "amaru/2-b"]).await;
    let merged = f.ws.merge_parents(&f.target, "upstream/main", &both);
    let Merged::Clash {
        at: 1,
        with: 0,
        onto,
    } = merged.await.unwrap()
    else {
        unreachable!("the parents do not clash");
    };
    (both, onto)
}

/// Resolve the merge left in `dir` with `same.txt` holding both sides.
async fn resolve_by_hand(dir: &Path) {
    std::fs::write(dir.join("same.txt"), "a\nb\n").unwrap();
    run(dir, &["add", "same.txt"]).await;
    run(dir, &["commit", "--quiet", "--no-edit"]).await;
}

#[tokio::test]
async fn a_merge_left_to_resolve_counts_once_it_is_committed() {
    let f = fixture().await;
    let (both, onto) = clashing_parents(&f).await;
    let (ws, target) = (&f.ws, &f.target);
    let dir = ws.merge_dir("me/app", "amaru/3-c-base");
    let pair = (both[1].0.as_str(), both[1].1.as_str());
    let files = ws.conflicting_files(target, &onto, pair.1).await.unwrap();
    assert_eq!(files, ["same.txt"]);
    let started = ws.start_merge(target, &dir, &onto, pair).await.unwrap();
    assert_eq!(started, Started::Left(vec!["same.txt".to_owned()]));
    // Unfinished, the merge does not count.
    let finished = ws.finished_merge(&dir, &onto, pair, &files);
    assert_eq!(finished.await.unwrap(), None);
    resolve_by_hand(&dir).await;
    let finished = ws.finished_merge(&dir, &onto, pair, &files);
    let commit = finished.await.unwrap().unwrap();
    // The sweep never lists it, and it goes with the rest of the clone's
    // worktrees.
    assert!(ws.worktrees().await.unwrap().iter().all(|(_, p)| p != &dir));
    ws.remove("me/app", &dir).await.unwrap();
    assert!(!dir.exists());
    let mirror = ws.mirror("me/app");
    let shown = run(&mirror, &["show", &format!("{commit}:same.txt")]).await;
    assert_eq!(shown, "a\nb\n");
}

#[tokio::test]
async fn a_merge_with_markers_left_does_not_count() {
    let f = fixture().await;
    let (both, onto) = clashing_parents(&f).await;
    let dir = f.ws.merge_dir("me/app", "amaru/3-c-base");
    let pair = (both[1].0.as_str(), both[1].1.as_str());
    let started = f.ws.start_merge(&f.target, &dir, &onto, pair).await;
    assert!(matches!(started.unwrap(), Started::Left(_)));
    // Committed as it is, conflict markers and all.
    run(&dir, &["commit", "--quiet", "--all", "--no-edit"]).await;
    let files = ["same.txt".to_owned()];
    let finished = f.ws.finished_merge(&dir, &onto, pair, &files);
    assert_eq!(finished.await.unwrap(), None);
}

/// A name Git would quote is checked for markers as it is.
#[tokio::test]
async fn markers_left_in_a_file_with_an_accented_name_do_not_count() {
    let f = fixture().await;
    let (both, onto) = clashing_parents_in(&f, "café.txt").await;
    let dir = f.ws.merge_dir("me/app", "amaru/3-c-base");
    let pair = (both[1].0.as_str(), both[1].1.as_str());
    let files = f.ws.conflicting_files(&f.target, &onto, pair.1).await;
    let files = files.unwrap();
    assert_eq!(files, ["café.txt"]);
    let started = f.ws.start_merge(&f.target, &dir, &onto, pair).await;
    assert_eq!(started.unwrap(), Started::Left(files.clone()));
    // Committed as it is, conflict markers and all.
    run(&dir, &["commit", "--quiet", "--all", "--no-edit"]).await;
    let finished = f.ws.finished_merge(&dir, &onto, pair, &files);
    assert_eq!(finished.await.unwrap(), None);
}

/// A merge of the second clashing parent left in progress at `dir`, with
/// its branch and tip, and the commit it started from.
async fn merge_left(f: &Fixture, dir: &Path) -> ((String, String), String) {
    let (both, onto) = clashing_parents(f).await;
    let pair = (both[1].0.as_str(), both[1].1.as_str());
    let started = f.ws.start_merge(&f.target, dir, &onto, pair).await;
    assert!(matches!(started.unwrap(), Started::Left(_)));
    (both[1].clone(), onto)
}

#[tokio::test]
async fn a_merge_redone_by_hand_does_not_count() {
    let f = fixture().await;
    let dir = f.ws.merge_dir("me/app", "amaru/3-c-base");
    let ((branch, parent), onto) = merge_left(&f, &dir).await;
    // Aborted, and the change made again as a plain commit.
    run(&dir, &["merge", "--abort"]).await;
    std::fs::write(dir.join("same.txt"), "a\nb\n").unwrap();
    run(&dir, &["commit", "--quiet", "--all", "-m", "by hand"]).await;
    let files = ["same.txt".to_owned()];
    let finished = f.ws.finished_merge(&dir, &onto, (&branch, &parent), &files);
    assert_eq!(finished.await.unwrap(), None);
}

#[tokio::test]
async fn a_merge_with_a_commit_on_top_does_not_count() {
    let f = fixture().await;
    let dir = f.ws.merge_dir("me/app", "amaru/3-c-base");
    let ((branch, parent), onto) = merge_left(&f, &dir).await;
    resolve_by_hand(&dir).await;
    std::fs::write(dir.join("extra.txt"), "x\n").unwrap();
    run(&dir, &["add", "extra.txt"]).await;
    run(&dir, &["commit", "--quiet", "-m", "extra"]).await;
    let files = ["same.txt".to_owned()];
    let finished = f.ws.finished_merge(&dir, &onto, (&branch, &parent), &files);
    assert_eq!(finished.await.unwrap(), None);
    // Nor does a merge of another commit than the parent.
    let other = f.ws.finished_merge(&dir, &onto, (&branch, &onto), &files);
    assert_eq!(other.await.unwrap(), None);
}

/// The message of `commit` in the clone of `me/app`.
async fn message(ws: &Workspace, commit: &str) -> String {
    let mirror = ws.mirror("me/app");
    run(&mirror, &["log", "-1", "--format=%B", commit]).await
}

#[tokio::test]
async fn resolved_merges_carry_no_comment_lines() {
    let f = fixture().await;
    let dir = f.ws.merge_dir("me/app", "amaru/3-c-base");
    let ((branch, parent), onto) = merge_left(&f, &dir).await;
    resolve_by_hand(&dir).await;
    let files = ["same.txt".to_owned()];
    let finished = f.ws.finished_merge(&dir, &onto, (&branch, &parent), &files);
    let by_hand = finished.await.unwrap().unwrap();
    let expected = "Merge amaru/2-b into the integration branch";
    assert_eq!(message(&f.ws, &by_hand).await.trim(), expected);
    // Replayed from memory, the daemon's own commit is as clean.
    f.ws.remove("me/app", &dir).await.unwrap();
    let pair = (branch.as_str(), parent.as_str());
    let started = f.ws.start_merge(&f.target, &dir, &onto, pair).await;
    let Started::Committed(replayed) = started.unwrap() else {
        unreachable!("the resolution was not replayed");
    };
    assert_eq!(message(&f.ws, &replayed).await.trim(), expected);
}

/// The replay makes its worktree and commits the merge even when the
/// clone's hooks fail.
#[tokio::test]
async fn a_resolution_is_replayed_at_the_next_build() {
    let f = fixture().await;
    let (both, onto) = clashing_parents(&f).await;
    let (ws, target) = (&f.ws, &f.target);
    let dir = ws.merge_dir("me/app", "amaru/3-c-base");
    let pair = (both[1].0.as_str(), both[1].1.as_str());
    ws.start_merge(target, &dir, &onto, pair).await.unwrap();
    resolve_by_hand(&dir).await;
    ws.remove("me/app", &dir).await.unwrap();
    failing_hooks(&ws.mirror("me/app"));
    // The second parent gains an unrelated commit; the build starts again.
    add_to_fork_branch(f.dir.path(), "amaru/2-b", "other.txt").await;
    let both = parents(ws, target, &["amaru/1-a", "amaru/2-b"]).await;
    let merged = ws.merge_parents(target, "upstream/main", &both).await;
    let Merged::Clash { onto, .. } = merged.unwrap() else {
        unreachable!("the parents no longer clash");
    };
    let pair = (both[1].0.as_str(), both[1].1.as_str());
    let started = ws.start_merge(target, &dir, &onto, pair).await.unwrap();
    let Started::Committed(commit) = started else {
        unreachable!("the resolution was not replayed: {started:?}");
    };
    let mirror = ws.mirror("me/app");
    let shown = run(&mirror, &["show", &format!("{commit}:same.txt")]).await;
    assert_eq!(shown, "a\nb\n");
    let second = run(&mirror, &["rev-parse", &format!("{commit}^2")]).await;
    assert_eq!(second.trim(), both[1].1);
    ws.remove("me/app", &dir).await.unwrap();
}

/// Make the clone's commit hooks fail, as one that needs tooling a fresh
/// worktree lacks does.
fn failing_hooks(mirror: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let hooks = mirror.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    for hook in [
        "post-checkout",
        "pre-commit",
        "pre-merge-commit",
        "commit-msg",
    ] {
        let path = hooks.join(hook);
        std::fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// Add a commit with a new `file` to `branch` on the fork.
async fn add_to_fork_branch(dir: &Path, branch: &str, file: &str) {
    let seed = dir.join("seed");
    run(&seed, &["checkout", "--quiet", branch]).await;
    std::fs::write(seed.join(file), "more\n").unwrap();
    run(&seed, &["add", file]).await;
    let commit = [&ID[..], &["commit", "--quiet", "-m", file]].concat();
    run(&seed, &commit).await;
    let fork = dir.join("remotes/bot/app.git");
    run(&seed, &["push", "--quiet", &fork.to_string_lossy(), branch]).await;
}

/// A branch whose commit `x.txt` conflicts with the branch `side`, rebased
/// onto it once with the conflict resolved by hand, then put back: Git has
/// recorded the resolution. Gives back the worktree and the branch's commit.
async fn rebase_resolved_once(ws: &Workspace, target: &Target) -> (PathBuf, String) {
    let wt = new_branch(ws, target).await;
    std::fs::write(wt.join("x.txt"), "mine\n").unwrap();
    assert!(commit_everything(ws, &wt, "mine").await);
    let mine = ws.head(&wt).await.unwrap();
    run(&wt, &["checkout", "--quiet", "-b", "side", "upstream/main"]).await;
    std::fs::write(wt.join("x.txt"), "theirs\n").unwrap();
    assert!(commit_everything(ws, &wt, "theirs").await);
    run(&wt, &["checkout", "--quiet", "amaru/1-fix"]).await;
    assert!(git(&wt, &["rebase", "--quiet", "side"]).await.is_err());
    std::fs::write(wt.join("x.txt"), "both\n").unwrap();
    run(&wt, &["add", "x.txt"]).await;
    let resume = ["-c", "core.editor=true", "rebase", "--continue"];
    run(&wt, &resume).await;
    run(&wt, &["reset", "--quiet", "--hard", &mine]).await;
    (wt, mine)
}

#[tokio::test]
async fn a_rebase_resolved_from_memory_still_reports_the_conflict() {
    let Fixture {
        dir: _d,
        ws,
        target,
    } = fixture().await;
    let mirror = ws.mirror("me/app");
    for (key, value) in [("rerere.enabled", "true"), ("rerere.autoUpdate", "true")] {
        assert_eq!(run(&mirror, &["config", key]).await.trim(), value);
    }
    let (wt, mine) = rebase_resolved_once(&ws, &target).await;
    // Replayed from memory, the rebase still stops, and is given up.
    assert!(!ws.rebase(&wt, "side").await.unwrap());
    assert_eq!(ws.head(&wt).await.unwrap(), mine);
    let fork = format!("{mine}~1");
    assert!(!ws.rebase_onto(&wt, "side", &fork).await.unwrap());
    assert_eq!(ws.head(&wt).await.unwrap(), mine);
    assert_eq!(ws.unfinished(&wt).await.unwrap(), None);
    let cache = run(&mirror, &["rev-parse", "--git-path", "rr-cache"]).await;
    let cache = mirror.join(cache.trim());
    assert!(std::fs::read_dir(cache).unwrap().next().is_some());
}

/// Git creates `.git` at the start of a clone: a second job waits for the end.
#[tokio::test]
async fn waits_for_a_clone_that_is_still_running() {
    let dir = tempfile::tempdir().unwrap();
    let base = remotes(dir.path()).await;
    let ws = Workspace::new(&dir.path().join("state")).with_url_base(&base);
    let target = Target {
        upstream: "me/app".into(),
        fork: None,
    };
    let running = ws.cloning.lock().await;
    git(
        dir.path(),
        &["init", "-q", &ws.mirror("me/app").display().to_string()],
    )
    .await
    .unwrap();
    let wait = std::time::Duration::from_millis(500);
    assert!(tokio::time::timeout(wait, ws.sync(&target)).await.is_err());
    drop(running);
    ws.sync(&target).await.unwrap();
}

/// A file's name is not a pattern that takes other files with it.
#[tokio::test]
async fn leaves_out_only_the_file_named_like_a_pattern() {
    let Fixture {
        dir: _d,
        ws,
        target,
    } = fixture().await;
    let wt = new_branch(&ws, &target).await;
    for name in ["*.txt", "feature.txt"] {
        std::fs::write(wt.join(name), "new\n").unwrap();
    }
    commit_everything(&ws, &wt, "feature").await;
    let files = ["*.txt".to_owned()];
    ws.leave_out(&wt, "upstream/main", &files, OUT)
        .await
        .unwrap();
    assert!(wt.join("feature.txt").exists() && !wt.join("*.txt").exists());
    let changed = ws.changed(&wt, "upstream/main").await.unwrap();
    assert_eq!(changed, ["feature.txt"]);

    // The same for a file that goes back to how the base has it.
    git(&wt, &["reset", "-q", "--hard", "HEAD~1"])
        .await
        .unwrap();
    git(&wt, &["branch", "-f", "base"]).await.unwrap();
    for name in ["*.txt", "feature.txt"] {
        std::fs::write(wt.join(name), "changed\n").unwrap();
    }
    commit_everything(&ws, &wt, "change both").await;
    ws.leave_out(&wt, "base", &files, OUT).await.unwrap();
    assert_eq!(ws.changed(&wt, "base").await.unwrap(), ["feature.txt"]);
    let feature = std::fs::read_to_string(wt.join("feature.txt")).unwrap();
    assert_eq!(feature, "changed\n");
}

/// Commit `change`, a shell script, on top of `main` as the head of pull
/// request #7 of `me/app`. The commit.
async fn open_pull(dir: &Path, change: &str) -> String {
    let seed = dir.join("seed");
    run(&seed, &["checkout", "--quiet", "-B", "theirs", "main"]).await;
    let ran = tokio::process::Command::new("sh")
        .args(["-ec", change])
        .current_dir(&seed)
        .status();
    assert!(ran.await.unwrap().success());
    run(&seed, &["add", "--all", "--force"]).await;
    let commit = [&ID[..], &["commit", "--quiet", "-m", "theirs"]].concat();
    run(&seed, &commit).await;
    let upstream = dir.join("remotes/me/app.git");
    let refspec = "+theirs:refs/pull/7/head";
    let push = ["push", "--quiet", &upstream.to_string_lossy(), refspec];
    run(&seed, &push).await;
    run(&seed, &["rev-parse", "HEAD"]).await.trim().to_owned()
}

async fn read(ws: &Workspace, target: &Target, head: &str) -> PathBuf {
    ws.detached(target, "amaru/review-7", head, "upstream/main")
        .await
        .unwrap()
}

/// A reviewer that wrote where it should not have, and even committed.
async fn scribble(wt: &Path) {
    std::fs::write(wt.join("a.txt"), "scribble").unwrap();
    std::fs::write(wt.join("new.txt"), "scribble").unwrap();
    run(wt, &["add", "new.txt"]).await;
    let commit = [&ID[..], &["commit", "--quiet", "-m", "mine"]].concat();
    run(wt, &commit).await;
    std::fs::write(wt.join("untracked.txt"), "scribble").unwrap();
    std::fs::create_dir_all(wt.join("build")).unwrap();
    std::fs::write(wt.join("build/report.txt"), "scribble").unwrap();
    // What Amaru prepares for every reviewer, and what one of them wrote.
    std::fs::create_dir_all(wt.join(".amaru/context")).unwrap();
    std::fs::write(wt.join(".amaru/context/pr.md"), "context").unwrap();
    std::fs::write(wt.join(".amaru/review.md"), "scribble").unwrap();
}

#[tokio::test]
async fn a_pull_request_to_read_starts_clean_each_time() {
    let Fixture { dir, ws, target } = fixture().await;
    let first = open_pull(dir.path(), "echo one > a.txt; echo build/ > .gitignore").await;
    let head = ws.fetch_pull(&target, 7).await.unwrap();
    assert_eq!(head, first);
    let wt = read(&ws, &target, &head).await;
    assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "one\n");
    scribble(&wt).await;
    // The author rebased meanwhile.
    let second = open_pull(dir.path(), "echo two > a.txt; echo build/ > .gitignore").await;
    assert_eq!(ws.fetch_pull(&target, 7).await.unwrap(), second);
    assert_eq!(read(&ws, &target, &second).await, wt);
    assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "two\n");
    for gone in ["new.txt", "untracked.txt", "build", ".amaru/review.md"] {
        assert!(!wt.join(gone).exists(), "{gone}");
    }
    assert!(wt.join(".amaru/context/pr.md").exists());
    assert_eq!(run(&wt, &["rev-parse", "HEAD"]).await.trim(), second);
    assert!(
        branches(&dir.path().join("remotes/me/app.git"))
            .await
            .trim()
            .is_empty()
    );
}

/// Put files that configure agents on `main` of `me/app`.
async fn agent_rules(dir: &Path) {
    let seed = dir.join("seed");
    std::fs::create_dir_all(seed.join(".claude")).unwrap();
    std::fs::write(seed.join("AGENTS.md"), "ours\n").unwrap();
    std::fs::write(seed.join(".claude/settings.json"), "{}\n").unwrap();
    run(&seed, &["add", "--all"]).await;
    let commit = [&ID[..], &["commit", "--quiet", "-m", "rules"]].concat();
    run(&seed, &commit).await;
    let upstream = dir.join("remotes/me/app.git");
    let push = ["push", "--quiet", &upstream.to_string_lossy(), "main"];
    run(&seed, &push).await;
}

/// The agents' files are those of `main`, and the rest is the change's.
fn ours(wt: &Path) {
    let rules = std::fs::read_to_string(wt.join("AGENTS.md"));
    assert_eq!(rules.unwrap(), "ours\n");
    let settings = wt.join(".claude/settings.json");
    assert_eq!(std::fs::read_to_string(settings).unwrap(), "{}\n");
    assert!(!wt.join(".claude").is_symlink() && !wt.join(".amaru").is_symlink());
    for gone in [
        "docs/.codex/config.toml",
        "docs/Claude.md",
        ".mcp.json",
        ".omp/mcp.json",
        ".kimi-code/mcp.json",
        ".grok/rules/amaru.md",
        ".agent/SYSTEM.md",
    ] {
        assert!(!wt.join(gone).exists(), "{gone}");
    }
    assert!(wt.join("docs/guide.md").exists());
}

/// Files a pull request adds that would configure an agent, plus a hook and
/// a quoted path.
fn agent_config_change(elsewhere: &Path) -> String {
    format!(
        "echo theirs > AGENTS.md; mkdir -p docs/.codex; echo x > docs/.codex/config.toml
         for d in .omp .kimi-code; do mkdir -p $d; echo x > $d/mcp.json; done
         mkdir -p .grok/rules; echo x > .grok/rules/amaru.md
         mkdir -p .agent; echo x > .agent/SYSTEM.md
         echo x > docs/Claude.md; echo x > .mcp.json; echo x > docs/guide.md
         mkdir -p 'a\"b'; echo x > 'a\"b/CLAUDE.md'
         mkdir -p hooks; echo 'touch hooked' > hooks/post-checkout; chmod +x hooks/post-checkout
         rm -r .claude; ln -s '{0}' .claude; ln -s '{0}' .amaru",
        elsewhere.display()
    )
}

#[tokio::test]
async fn a_pull_request_to_read_configures_no_agent() {
    let Fixture { dir, ws, target } = fixture().await;
    agent_rules(dir.path()).await;
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let change = agent_config_change(&elsewhere);
    let head = open_pull(dir.path(), &change).await;
    ws.fetch_pull(&target, 7).await.unwrap();
    let hooks = ["config", "core.hooksPath", "hooks"];
    run(&ws.mirror(&target.upstream), &hooks).await;
    for _ in 0..2 {
        let wt = read(&ws, &target, &head).await;
        ours(&wt);
        assert!(!wt.join("a\"b/CLAUDE.md").exists(), "git quotes its name");
        assert!(wt.join("hooks/post-checkout").exists() && !wt.join("hooked").exists());
        // The change itself still shows what it does to them.
        let diff = run(&wt, &["diff", "--name-only", "upstream/main...HEAD"]).await;
        assert!(
            diff.contains("AGENTS.md") && diff.contains(".mcp.json"),
            "{diff}"
        );
    }
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[tokio::test]
async fn a_pull_request_cannot_hide_a_submodule_it_changes() {
    let Fixture { dir, ws, target } = fixture().await;
    let module = "[submodule \"lib\"]\\n\\tpath = lib\\n\\turl = x\\n\\tignore = all\\n";
    let commit = "0123456789".repeat(4);
    let long = format!("{}/check.txt", ["a-long-name"; 9].join("/"));
    let change = format!(
        "printf '{module}' > .gitmodules; mkdir -p lib \"$(dirname {long})\"; echo x > {long}
         git update-index --add --cacheinfo 160000,{commit},lib"
    );
    let head = open_pull(dir.path(), &change).await;
    ws.fetch_pull(&target, 7).await.unwrap();
    let wt = read(&ws, &target, &head).await;
    // For a reviewer that runs git itself.
    assert!(!wt.join(".gitmodules").exists());
    // The base can have the setting too.
    std::fs::write(
        wt.join(".gitmodules"),
        module.replace("\\n", "\n").replace("\\t", "\t"),
    )
    .unwrap();
    let range = "upstream/main...HEAD";
    let plain = run(&wt, &["diff", range]).await;
    assert!(!plain.contains(&commit), "git hides it: {plain}");
    let (diff, _) = ws.diff_of(&wt, range, usize::MAX).await.unwrap();
    assert!(
        diff.contains(&format!("+Subproject commit {commit}")),
        "{diff}"
    );
    let (_, stat) = ws.summary(&wt, "upstream/main").await.unwrap();
    assert!(stat.contains("\n lib ") && stat.contains(&long), "{stat}");
}

#[tokio::test]
async fn a_remote_without_a_connection_is_told_from_one_that_refuses() {
    let dir = tempfile::tempdir().unwrap();
    // Nothing listens on port 1.
    let down = git(dir.path(), &["ls-remote", "http://127.0.0.1:1/me/app.git"]);
    let error = down.await.unwrap_err();
    assert!(process::is_unreachable(&error), "{error:#}");
    let gone = git(dir.path(), &["ls-remote", "file:///no/such/repo.git"]);
    let error = gone.await.unwrap_err();
    assert!(!process::is_unreachable(&error), "{error:#}");
}

#[test]
fn only_gits_own_words_tell_that_a_remote_is_unreachable() {
    let unreachable = |stderr: &str| {
        let error = anyhow::anyhow!("git push origin x failed (Code(128)): {stderr}");
        process::is_unreachable(&tell_unreachable(error))
    };
    for stderr in [
        "fatal: unable to access 'https://github.com/a/b/': Could not resolve host: github.com",
        "ssh: connect to host github.com port 22: Connection timed out\nfatal: Could not read from remote repository.",
    ] {
        assert!(unreachable(stderr), "{stderr}");
    }
    for stderr in [
        // A transfer that was cut off after it had started.
        "warning: x\nerror: RPC failed; curl 56 Recv failure: Connection reset by peer",
        // A pre-push hook that needs a database.
        "psql: error: connection refused\nerror: failed to push some refs",
        "remote: fatal: unable to access the store: connection refused",
        "fatal: unable to access 'https://github.com/a/b/': The requested URL returned error: 403",
    ] {
        assert!(!unreachable(stderr), "{stderr}");
    }
}

#[tokio::test]
async fn tracks_a_file_under_a_linked_parent_directory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run(root, &["init", "--quiet", "-b", "main"]).await;
    // `.omp` is a symbolic link to a tracked directory, so Git lists the link,
    // not `.omp/mcp.json` under it: the file is the repository's own, and
    // writing it would follow the link out of the worktree.
    std::fs::create_dir(root.join("real")).unwrap();
    std::fs::write(root.join("real/keep"), "x\n").unwrap();
    std::os::unix::fs::symlink("real", root.join(".omp")).unwrap();
    run(root, &["add", "real", ".omp"]).await;
    run(
        root,
        &[&ID[..], &["commit", "--quiet", "-m", "init"]].concat(),
    )
    .await;
    assert!(tracks(&LocalSite, root, ".omp/mcp.json").await.unwrap());
}

#[tokio::test]
async fn tracks_returns_the_error_when_git_cannot_run() {
    // Not a Git repository: the check fails rather than reporting "not tracked",
    // so a failed check never leads to overwriting the file.
    let dir = tempfile::tempdir().unwrap();
    assert!(
        tracks(&LocalSite, dir.path(), ".omp/mcp.json")
            .await
            .is_err()
    );
    // Nor does a host that went away.
    assert!(tracks(&Gone, dir.path(), ".omp/mcp.json").await.is_err());
}

/// A site whose host went to sleep: every process fails with `HostGone`.
#[derive(Debug)]
struct Gone;

#[async_trait::async_trait]
impl Site for Gone {
    fn run_watched<'a>(
        &'a self,
        _spec: &'a process::Spec,
        _cancel: Option<process::Cancel>,
        _on_line: &'a mut (dyn FnMut(&str) -> process::Line + Send),
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<process::Output>> + Send + 'a>>
    {
        Box::pin(async { Err(crate::site::HostGone("laptop".into()).into()) })
    }

    async fn exists(&self, _: &Path) -> Result<bool> {
        Err(crate::site::HostGone("laptop".into()).into())
    }

    async fn read(&self, _: &Path) -> Result<Option<Vec<u8>>> {
        Err(crate::site::HostGone("laptop".into()).into())
    }

    async fn write(&self, _: &Path, _: &[u8], _: u32) -> Result<()> {
        Err(crate::site::HostGone("laptop".into()).into())
    }

    async fn remove(&self, _: &Path) -> Result<()> {
        Err(crate::site::HostGone("laptop".into()).into())
    }

    async fn make_dir(&self, _: &Path) -> Result<()> {
        Err(crate::site::HostGone("laptop".into()).into())
    }

    async fn replace_dir(&self, _: &Path, _: Vec<(String, Vec<u8>)>) -> Result<()> {
        Err(crate::site::HostGone("laptop".into()).into())
    }

    async fn subdirs(&self, _: &Path) -> Result<Vec<PathBuf>> {
        Err(crate::site::HostGone("laptop".into()).into())
    }

    fn host(&self) -> Option<&str> {
        Some("laptop")
    }
}

#[tokio::test]
async fn a_lost_host_is_an_error_not_an_answer() {
    let dir = tempfile::tempdir().unwrap();
    let mut ws = Workspace::new(dir.path());
    ws.site = Arc::new(Gone);
    let wt = dir.path().join("wt");
    let gone = |e: anyhow::Error| e.downcast_ref::<crate::site::HostGone>().is_some();

    let contains = ws.contains(&wt, "abc").await;
    assert!(gone(contains.unwrap_err()), "contains");
    let leftovers = ws.commit_leftovers(&wt, by_git("msg"), |_| true).await;
    assert!(gone(leftovers.unwrap_err()), "commit_leftovers");
    let left_out = ws
        .leave_out(&wt, "main", &["a".into()], by_git("msg"))
        .await;
    assert!(gone(left_out.unwrap_err()), "leave_out");
    let rebase = ws.rebase(&wt, "main").await;
    assert!(gone(rebase.unwrap_err()), "rebase");
    let onto = ws.rebase_onto(&wt, "main", "abc").await;
    assert!(gone(onto.unwrap_err()), "rebase_onto");
    let urls = RemoteUrls::read(&Gone, &wt).await;
    assert!(gone(urls.err().unwrap()), "RemoteUrls::read");
}

/// The fixture's workspace on host `mac`, which works in `dir/root`; the
/// fixture's own workspace is its publisher.
struct OnHost {
    fx: Fixture,
    ws: Workspace,
    handle: tokio::task::JoinHandle<Result<()>>,
}

async fn on_host() -> OnHost {
    let fx = fixture().await;
    let (hub, handle) = crate::host::remote_test::connected(fx.dir.path()).await;
    let site = Arc::new(crate::host::remote_test::site(&hub));
    let root = hub.root("mac").unwrap();
    let ws = fx.ws.on_host(site, &root);
    OnHost { fx, ws, handle }
}

/// The commit `branch` points to in the bare repository `repo`.
async fn tip(fx: &Fixture, repo: &str, branch: &str) -> Option<String> {
    let bare = fx.dir.path().join("remotes").join(repo);
    let refname = format!("refs/heads/{branch}");
    let args = ["rev-parse", "--verify", "--quiet", &refname];
    git(&bare, &args).await.ok().map(|s| s.trim().to_owned())
}

/// A worktree on the host with one commit, pushed through the server.
async fn host_pushed(on: &OnHost, branch: &str) -> (PathBuf, String) {
    let (fx, ws) = (&on.fx, &on.ws);
    ws.sync(&fx.target).await.unwrap();
    let wt = ws
        .create(&fx.target, branch, "upstream/main")
        .await
        .unwrap();
    let mirror = ws.mirror(&fx.target.upstream);
    let signing = run(&mirror, &["config", "commit.gpgsign"]).await;
    assert_eq!(signing.trim(), "false");
    std::fs::write(wt.join("fix.txt"), "one\n").unwrap();
    ws.commit_leftovers(&wt, by_git("one"), |_| true)
        .await
        .unwrap();
    ws.push(&wt, &fx.target, branch).await.unwrap();
    let first = run(&wt, &["rev-parse", "HEAD"]).await.trim().to_owned();
    assert_eq!(tip(fx, "bot/app.git", branch).await, Some(first.clone()));
    assert_eq!(tip(fx, "me/app.git", branch).await, None);
    (wt, first)
}

#[tokio::test]
async fn a_host_pushes_by_url_and_force_pushes_with_a_lease() {
    let on = on_host().await;
    let (fx, ws) = (&on.fx, &on.ws);
    let branch = "amaru/1-fix";
    let (wt, first) = host_pushed(&on, branch).await;
    // The server's clone is shared: someone else points its `origin` away.
    let publisher = fx.dir.path().join("state/repos/me/app/mirror");
    let away = ["remote", "set-url", "origin", "file:///nowhere"];
    run(&publisher, &away).await;

    // A rebase rewrites the commit: only a push that expects it goes through.
    std::fs::write(wt.join("fix.txt"), "two\n").unwrap();
    commit_all(&wt, "two", true).await;
    let second = run(&wt, &["rev-parse", "HEAD"]).await.trim().to_owned();
    let stale = "0000000000000000000000000000000000000001";
    assert!(ws.force_push(&wt, &fx.target, branch, stale).await.is_err());
    assert_eq!(tip(fx, "bot/app.git", branch).await, Some(first.clone()));
    ws.force_push(&wt, &fx.target, branch, &first)
        .await
        .unwrap();
    assert_eq!(tip(fx, "bot/app.git", branch).await, Some(second));

    let incoming = fx.dir.path().join("state/repos/me/app/incoming");
    assert_eq!(std::fs::read_dir(&incoming).unwrap().count(), 0);
    assert!(!wt.join(".amaru/amaru-1-fix.bundle").exists());
    let refs = run(&publisher, &["for-each-ref", "refs/amaru"]).await;
    assert_eq!(refs.trim(), "");
    on.handle.abort();
}

#[tokio::test]
async fn a_host_pushes_a_branch_without_commits_of_its_own_without_a_bundle() {
    let OnHost { fx, ws, handle } = on_host().await;
    let branch = "amaru/2-nothing";
    ws.sync(&fx.target).await.unwrap();
    let wt = ws
        .create(&fx.target, branch, "upstream/main")
        .await
        .unwrap();
    ws.push(&wt, &fx.target, branch).await.unwrap();
    let base = run(&wt, &["rev-parse", "HEAD"]).await.trim().to_owned();
    assert_eq!(tip(&fx, "bot/app.git", branch).await, Some(base));
    let incoming = fx.dir.path().join("state/repos/me/app/incoming");
    assert!(!incoming.exists(), "a bundle was made");
    handle.abort();
}

async fn host_branch(ws: &Workspace, target: &Target, branch: &str, file: &str) -> PathBuf {
    let wt = ws.create(target, branch, "upstream/main").await.unwrap();
    std::fs::write(wt.join(file), format!("{file}\n")).unwrap();
    ws.commit_leftovers(&wt, by_git(file), |_| true)
        .await
        .unwrap();
    wt
}

#[tokio::test]
async fn two_hosts_publish_at_the_same_time_on_a_first_clone() {
    let fx = fixture().await;
    let (hub, handle) = crate::host::remote_test::connected(fx.dir.path()).await;
    let root = hub.root("mac").unwrap();
    let site = Arc::new(crate::host::remote_test::site(&hub));
    let ws = fx.ws.on_host(Arc::clone(&site) as Arc<dyn Site>, &root);
    ws.sync(&fx.target).await.unwrap();
    let wt1 = host_branch(&ws, &fx.target, "amaru/1-a", "a.txt").await;
    let wt2 = host_branch(&ws, &fx.target, "amaru/2-b", "b.txt").await;
    // Delete the server's mirror so both pushes race on the first clone.
    let mirror = fx.ws.mirror(&fx.target.upstream);
    if mirror.exists() {
        std::fs::remove_dir_all(&mirror).unwrap();
    }
    let (ws1, ws2) = (ws.clone(), ws.clone());
    let target = fx.target.clone();
    let (a, b) = tokio::join!(
        ws1.push(&wt1, &target, "amaru/1-a"),
        ws2.push(&wt2, &target, "amaru/2-b"),
    );
    a.unwrap();
    b.unwrap();
    assert!(tip(&fx, "bot/app.git", "amaru/1-a").await.is_some());
    assert!(tip(&fx, "bot/app.git", "amaru/2-b").await.is_some());
    handle.abort();
}

#[tokio::test]
async fn a_host_clone_uses_the_servers_identity() {
    let on = on_host().await;
    on.ws.sync(&on.fx.target).await.unwrap();
    let mirror = on.ws.mirror(&on.fx.target.upstream);
    let name = run(&mirror, &["config", "user.name"]).await;
    let email = run(&mirror, &["config", "user.email"]).await;
    let server_mirror = on.fx.ws.mirror(&on.fx.target.upstream);
    let server_name = run(&server_mirror, &["config", "user.name"]).await;
    let server_email = run(&server_mirror, &["config", "user.email"]).await;
    assert_eq!(name.trim(), server_name.trim());
    assert_eq!(email.trim(), server_email.trim());
    on.handle.abort();
}

#[tokio::test]
async fn server_identity_does_not_fail_without_a_clone() {
    let dir = tempfile::tempdir().unwrap();
    let mirror = dir.path().join("no-such-mirror");
    let (name, email) = super::server_identity(Some(&mirror)).await;
    assert!(!name.is_empty());
    assert!(!email.is_empty());
}

#[test]
fn git_never_prompts_on_a_host() {
    let on_host = git_spec(&Gone, Path::new("/"), &["status"]);
    assert_eq!(on_host.env.get("GIT_TERMINAL_PROMPT").unwrap(), "0");
    let local = git_spec(&LocalSite, Path::new("/"), &["status"]);
    assert!(local.env.is_empty());
}

/// The daemon's own machine, where git `rebase` and `worktree remove` time
/// out; every other process runs.
#[derive(Debug)]
struct SlowGit;

#[async_trait::async_trait]
impl Site for SlowGit {
    fn run_watched<'a>(
        &'a self,
        spec: &'a process::Spec,
        cancel: Option<process::Cancel>,
        on_line: &'a mut (dyn FnMut(&str) -> process::Line + Send),
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<process::Output>> + Send + 'a>>
    {
        let args: Vec<&str> = spec.args.iter().map(String::as_str).collect();
        let slow = matches!(
            args.as_slice(),
            ["rebase", "--quiet", ..] | ["worktree", "remove", ..]
        );
        if slow {
            let out = process::Output {
                exit: process::Exit::TimedOut,
                stderr: String::new(),
            };
            return Box::pin(async { Ok(out) });
        }
        LocalSite.run_watched(spec, cancel, on_line)
    }

    async fn exists(&self, path: &Path) -> Result<bool> {
        LocalSite.exists(path).await
    }

    async fn read(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        LocalSite.read(path).await
    }

    async fn write(&self, path: &Path, data: &[u8], mode: u32) -> Result<()> {
        LocalSite.write(path, data, mode).await
    }

    async fn remove(&self, path: &Path) -> Result<()> {
        LocalSite.remove(path).await
    }

    async fn make_dir(&self, path: &Path) -> Result<()> {
        LocalSite.make_dir(path).await
    }

    async fn replace_dir(&self, dir: &Path, files: Vec<(String, Vec<u8>)>) -> Result<()> {
        LocalSite.replace_dir(dir, files).await
    }

    async fn subdirs(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        LocalSite.subdirs(dir).await
    }
}

/// A git that times out is a failed rebase, aborted, and a removal that
/// still deletes the files, as before sites existed: only a host that went
/// away is an error (`a_lost_host_is_an_error_not_an_answer`).
#[tokio::test]
async fn a_git_that_times_out_is_a_no_not_an_error() {
    let Fixture {
        dir: _dir,
        mut ws,
        target,
    } = fixture().await;
    let wt = ws
        .create(&target, "amaru/1-fix", "upstream/main")
        .await
        .unwrap();
    ws.site = Arc::new(SlowGit);
    assert!(!ws.rebase(&wt, "upstream/main").await.unwrap());
    assert!(!ws.rebase_onto(&wt, "upstream/main", "HEAD").await.unwrap());
    ws.remove("me/app", &wt).await.unwrap();
    assert!(!wt.exists());
}
