use super::*;

const ID: [&str; 4] = ["-c", "user.name=test", "-c", "user.email=test@example.com"];

/// Git on the daemon's own machine.
async fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    super::git(&LocalSite, cwd, args).await
}

async fn run(cwd: &Path, args: &[&str]) -> String {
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

struct Fixture {
    dir: tempfile::TempDir,
    ws: Workspace,
    target: Target,
}

async fn fixture() -> Fixture {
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

#[tokio::test]
async fn commits_leftovers_and_pushes_to_the_fork() {
    let Fixture { dir, ws, target } = fixture().await;
    let wt = ws
        .create(&target, "amaru/1-fix", "upstream/main")
        .await
        .unwrap();
    assert_eq!(ws.ahead(&wt, "upstream/main").await.unwrap(), 0);
    std::fs::write(wt.join("fix.txt"), "fixed\n").unwrap();
    std::fs::create_dir_all(wt.join(".amaru")).unwrap();
    std::fs::write(wt.join(".amaru/result.json"), "{}").unwrap();
    // omp's MCP file sits in the worktree, not under .amaru/; it stays out.
    std::fs::create_dir_all(wt.join(".omp")).unwrap();
    std::fs::write(wt.join(".omp/mcp.json"), "{}").unwrap();
    assert!(commit_everything(&ws, &wt, "fix").await);
    assert!(!commit_everything(&ws, &wt, "again").await);
    assert_eq!(ws.ahead(&wt, "upstream/main").await.unwrap(), 1);
    let (log, stat) = ws.summary(&wt, "upstream/main").await.unwrap();
    assert_eq!(log.trim(), "- fix");
    assert!(stat.contains("fix.txt") && !stat.contains(".amaru") && !stat.contains(".omp"));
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
    ws.commit_leftovers(&wt, "fix", |_| true).await.unwrap();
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
    ws.commit_leftovers(&wt, "fix", |_| true).await.unwrap();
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
    fx.ws.commit_leftovers(&wt, "one", |_| true).await.unwrap();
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

#[tokio::test]
async fn counts_merge_commits_on_the_branch() {
    let (Fixture { dir: _dir, ws, .. }, wt, _) = pushed_branch().await;
    run(&wt, &["checkout", "--quiet", "-b", "side", "HEAD~1"]).await;
    std::fs::write(wt.join("other.txt"), "x\n").unwrap();
    ws.commit_leftovers(&wt, "other", |_| true).await.unwrap();
    run(&wt, &["checkout", "--quiet", "amaru/1-fix"]).await;
    assert_eq!(ws.merges(&wt, "upstream/main").await.unwrap(), 0);
    let merge = ["merge", "--quiet", "--no-edit", "side"];
    run(&wt, &[&ID[..], &merge[..]].concat()).await;
    assert_eq!(ws.merges(&wt, "upstream/main").await.unwrap(), 1);
}

async fn commit_everything(ws: &Workspace, wt: &Path, message: &str) -> bool {
    let leftovers = ws.commit_leftovers(wt, message, |_| true).await.unwrap();
    leftovers.committed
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
    let leftovers = ws.commit_leftovers(&wt, "fix", only_fix).await.unwrap();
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
        ws.leave_out(&wt, "upstream/main", &files, "out")
            .await
            .unwrap()
    };
    assert!(leave("README").await);
    assert_eq!(ws.changed(&wt, "upstream/main").await.unwrap(), ["fix.txt"]);
    assert_eq!(std::fs::read_to_string(wt.join("README")).unwrap(), "hi\n");
    assert!(leave("fix.txt").await);
    assert!(ws.changed(&wt, "upstream/main").await.unwrap().is_empty());
    assert!(
        wt.join("fix.txt").exists(),
        "a new file stays in the worktree"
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

/// A site whose host went to sleep: every process fails with `HostGone`.
#[derive(Debug)]
struct Gone;

#[async_trait::async_trait]
impl Site for Gone {
    fn run_watched<'a>(
        &'a self,
        _spec: &'a process::Spec,
        _cancel: Option<process::Cancel>,
        _on_line: &'a mut (dyn FnMut(&str) -> bool + Send),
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
    let leftovers = ws.commit_leftovers(&wt, "msg", |_| true).await;
    assert!(gone(leftovers.unwrap_err()), "commit_leftovers");
    let left_out = ws.leave_out(&wt, "main", &["a".into()], "msg").await;
    assert!(gone(left_out.unwrap_err()), "leave_out");
    let rebase = ws.rebase(&wt, "main").await;
    assert!(gone(rebase.unwrap_err()), "rebase");
    let onto = ws.rebase_onto(&wt, "main", "abc").await;
    assert!(gone(onto.unwrap_err()), "rebase_onto");
    let url = remote_url(&Gone, &wt, "origin", false).await;
    assert!(gone(url.unwrap_err()), "remote_url");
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
    ws.commit_leftovers(&wt, "one", |_| true).await.unwrap();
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
    ws.commit_leftovers(&wt, file, |_| true).await.unwrap();
    wt
}

/// Merge `parents` in the clone of `ws` and push the result to `branch`.
async fn pushes_integration(
    fx: &Fixture,
    ws: &Workspace,
    parents: &[(String, String)],
    branch: &str,
) {
    let merged = ws.merge_parents(&fx.target, "upstream/main", parents).await;
    let merged = merged.unwrap();
    assert!(matches!(merged, Merged::Built(_)), "{merged:?}");
    if let Merged::Built(commit) = merged {
        ws.push_integration(&fx.target, &commit, branch)
            .await
            .unwrap();
        assert_eq!(tip(fx, "bot/app.git", branch).await, Some(commit));
    }
}

/// A host merges the parents in its own clone; the server pushes the
/// result, replaces it, and deletes it.
#[tokio::test]
async fn a_host_pushes_and_deletes_an_integration_branch_through_the_server() {
    let OnHost { fx, ws, handle } = on_host().await;
    ws.sync(&fx.target).await.unwrap();
    let mut parents = Vec::new();
    for (branch, file) in [("amaru/1-a", "a.txt"), ("amaru/2-b", "b.txt")] {
        let wt = host_branch(&ws, &fx.target, branch, file).await;
        parents.push((branch.to_owned(), ws.head(&wt).await.unwrap()));
    }
    let integration = "amaru/3-c-base";
    let mirror = ws.mirror(&fx.target.upstream);
    // The second is not a descendant of the first: a rebuilt branch.
    for parents in [&parents[..], &parents[1..]] {
        pushes_integration(&fx, &ws, parents, integration).await;
    }
    assert_eq!(tip(&fx, "me/app.git", integration).await, None);
    for _ in 0..2 {
        ws.delete_remote_branch(&fx.target, integration)
            .await
            .unwrap();
        assert_eq!(tip(&fx, "bot/app.git", integration).await, None);
    }
    for clone in [mirror, fx.ws.mirror(&fx.target.upstream)] {
        let refs = [
            "for-each-ref",
            "refs/amaru",
            "refs/remotes/origin/amaru/3-c-base",
        ];
        assert_eq!(run(&clone, &refs).await.trim(), "", "{}", clone.display());
    }
    handle.abort();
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
    fork_branch(f.dir.path(), "amaru/1-a", "same.txt", "a\n").await;
    fork_branch(f.dir.path(), "amaru/2-b", "same.txt", "b\n").await;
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
