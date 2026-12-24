use super::*;
use crate::{process, site::LocalSite};
use crate::{
    testing::write_script,
    worktree::tests::{fixture, run},
};
use std::path::PathBuf;

const BASE: &str = "upstream/main";

fn who(name: &str) -> Identity {
    Identity {
        name: name.into(),
        email: format!("{}@example.com", name.to_lowercase()),
    }
}

/// A worktree on a branch of its own.
async fn worktree() -> (tempfile::TempDir, Workspace, PathBuf) {
    let fx = fixture().await;
    let created = fx.ws.create(&fx.target, "amaru/1-fix", BASE).await;
    (fx.dir, fx.ws, created.unwrap())
}

/// Commit a change to `file` as `name`; the commit's id.
async fn commit_as(wt: &Path, name: &str, file: &str, message: &str) -> String {
    std::fs::write(wt.join(file), message).unwrap();
    run(wt, &["add", file]).await;
    let author = who(name);
    let new = NewCommit {
        message,
        author: Some(&author),
    };
    commit(&LocalSite, wt, new).await.unwrap();
    run(wt, &["rev-parse", "HEAD"]).await.trim().to_owned()
}

/// Make the commits of the branch again, committed by `name` whoever the
/// environment of the tests says: the same committer would make the same ids
/// within a second.
async fn rebase_as(wt: &Path, name: &str) {
    let by = who(name);
    let env = [
        ("GIT_COMMITTER_NAME".to_owned(), by.name),
        ("GIT_COMMITTER_EMAIL".to_owned(), by.email),
    ];
    let spec = Spec {
        program: "git".into(),
        args: ["rebase", "-q", "--force-rebase", BASE]
            .map(str::to_owned)
            .to_vec(),
        env: BTreeMap::from(env),
        cwd: wt.to_path_buf(),
        timeout: GIT_TIMEOUT,
        ..Spec::default()
    };
    process::capture_spec(&spec).await.unwrap();
}

/// `author: subject, co-authors` of each commit on the branch, oldest first.
async fn log(wt: &Path) -> Vec<String> {
    let trailers = "%(trailers:key=Co-authored-by,valueonly,separator=%x2C )";
    let format = format!("--format=%an: %s, {trailers}");
    let range = format!("{BASE}..HEAD");
    let out = run(wt, &["log", "--reverse", "--topo-order", &format, &range]).await;
    out.lines().map(str::to_owned).collect()
}

#[tokio::test]
async fn new_commits_get_each_co_author_once() {
    let (_dir, ws, wt) = worktree().await;
    commit_as(&wt, "Ann", "a", "One\n\nWhy.\n\nFixes: #1").await;
    let claude =
        "Two\n\nCo-Authored-By: Claude <c@example.com>\nco-authored-by: B <BOB@example.com>";
    commit_as(&wt, "Bot", "b", claude).await;
    let files = run(&wt, &["rev-parse", "HEAD^{tree}"]).await;
    let dates = ["log", "--format=%an %ae %ad", "--date=raw"];
    let before = run(&wt, &dates).await;
    let people = [who("Bob"), who("Ann")];
    assert!(ws.add_co_authors(&wt, BASE, &[], &people).await.unwrap());
    let expected = [
        // Not herself: she is the author.
        "Ann: One, Bob <bob@example.com>",
        "Bot: Two, Claude <c@example.com>, B <BOB@example.com>, Ann <ann@example.com>",
    ];
    assert_eq!(log(&wt).await, expected);
    let first = run(&wt, &["log", "-1", "--format=%B", "HEAD^"]).await;
    let body = "One\n\nWhy.\n\nFixes: #1\nCo-authored-by: Bob <bob@example.com>";
    assert_eq!(first.trim_end(), body);
    assert_eq!(run(&wt, &["rev-parse", "HEAD^{tree}"]).await, files);
    assert_eq!(run(&wt, &dates).await, before, "authors and dates stay");
    assert_eq!(run(&wt, &["status", "--porcelain"]).await, "");
    let branch = run(&wt, &["symbolic-ref", "--short", "HEAD"]).await;
    assert_eq!(branch.trim(), "amaru/1-fix", "still on its branch");
    let again = ws.add_co_authors(&wt, BASE, &[], &people).await.unwrap();
    assert!(!again, "nothing is left to add");
}

/// What a collaborator pushed keeps its id, and after a rebase its message.
#[tokio::test]
async fn pushed_commits_stay_as_they_are() {
    let (_dir, ws, wt) = worktree().await;
    let theirs = commit_as(&wt, "Ann", "a", "Theirs").await;
    commit_as(&wt, "Bot", "b", "Ours").await;
    let known = [theirs.clone(), "refs/remotes/origin/gone".to_owned()];
    let people = [who("Bob")];
    assert!(ws.add_co_authors(&wt, BASE, &known, &people).await.unwrap());
    let expected = ["Ann: Theirs, ", "Bot: Ours, Bob <bob@example.com>"];
    assert_eq!(log(&wt).await, expected);
    assert!(ws.contains(&wt, &theirs).await.unwrap());

    let pushed = run(&wt, &["rev-parse", "HEAD"]).await.trim().to_owned();
    rebase_as(&wt, "X").await;
    assert!(
        !ws.contains(&wt, &theirs).await.unwrap(),
        "a rewritten copy"
    );
    let known = [pushed];
    let changed = ws.add_co_authors(&wt, BASE, &known, &people).await.unwrap();
    assert!(!changed);
    assert_eq!(log(&wt).await, expected);
}

/// The agent amends a commit that went out and drops the line.
#[tokio::test]
async fn a_dropped_line_comes_back() {
    let (_dir, ws, wt) = worktree().await;
    let people = [who("Bob")];
    commit_as(&wt, "Bot", "b", "Ours").await;
    ws.add_co_authors(&wt, BASE, &[], &people).await.unwrap();
    let known = [run(&wt, &["rev-parse", "HEAD"]).await.trim().to_owned()];
    run(&wt, &["commit", "--quiet", "--amend", "-m", "Better"]).await;
    assert!(ws.add_co_authors(&wt, BASE, &known, &people).await.unwrap());
    assert_eq!(log(&wt).await, ["Bot: Better, Bob <bob@example.com>"]);
}

/// A merge keeps both its parents, and what it brought in stays.
#[tokio::test]
async fn a_merge_keeps_what_it_brought_in() {
    let (_dir, ws, wt) = worktree().await;
    commit_as(&wt, "Bot", "b", "Ours").await;
    run(&wt, &["checkout", "--quiet", "-b", "side", BASE]).await;
    let side = commit_as(&wt, "Ann", "a", "Side").await;
    run(&wt, &["checkout", "--quiet", "amaru/1-fix"]).await;
    run(&wt, &["merge", "--quiet", "--no-edit", "side"]).await;
    let people = [who("Bob")];
    assert!(ws.add_co_authors(&wt, BASE, &[], &people).await.unwrap());
    assert!(ws.contains(&wt, &side).await.unwrap());
    let log = log(&wt).await;
    assert!(
        log.contains(&"Bot: Ours, Bob <bob@example.com>".to_owned()),
        "{log:?}"
    );
    assert_eq!(ws.merges(&wt, BASE).await.unwrap(), 1);
}

/// Git signs with `gpg.program`, which here signs everything the same way.
#[tokio::test]
async fn a_commit_made_again_is_signed_when_git_signs() {
    let (dir, ws, wt) = worktree().await;
    let gpg = dir.path().join("gpg");
    let script = "#!/bin/sh\ncat >/dev/null\necho 'gpg: Signature made now' >&2\necho '[GNUPG:] SIG_CREATED ' >&2\necho '-----BEGIN PGP SIGNATURE-----'\necho '-----END PGP SIGNATURE-----'\n";
    write_script(&gpg, script);
    let gpg = gpg.to_str().unwrap();
    let people = [who("Bob")];
    let signed = async || {
        let raw = run(&wt, &["cat-file", "commit", "HEAD"]).await;
        raw.contains("\ngpgsig ")
    };

    // Whatever this machine's own settings say.
    run(&wt, &["config", "gpg.format", "openpgp"]).await;
    run(&wt, &["config", "gpg.program", gpg]).await;
    run(&wt, &["config", "commit.gpgSign", "false"]).await;
    commit_as(&wt, "Bot", "a", "Plain").await;
    ws.add_co_authors(&wt, BASE, &[], &people).await.unwrap();
    assert!(!signed().await);

    run(&wt, &["config", "commit.gpgSign", "yes"]).await;
    // Prints the check of a signature before each commit, unless told not to.
    run(&wt, &["config", "log.showSignature", "true"]).await;
    commit_as(&wt, "Bot", "b", "Signed").await;
    assert!(signed().await);
    assert!(ws.add_co_authors(&wt, BASE, &[], &people).await.unwrap());
    assert!(signed().await);
    let raw = run(&wt, &["cat-file", "commit", "HEAD"]).await;
    let message = "\n\nSigned\n\nCo-authored-by: Bob <bob@example.com>\n";
    assert!(raw.ends_with(message), "{raw}");
}
