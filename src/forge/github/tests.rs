use super::*;
use std::path::Path;

/// A fake `gh` that logs its arguments and answers from canned JSON.
const FAKE: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
case "$*" in
  *"labels=amaru"*) echo '[{"number":1,"title":"One","body":"Depends on #5","state":"open","labels":[{"name":"amaru"}],"assignees":[],"created_at":"2026-01-01T00:00:00Z"},{"number":9,"title":"A PR","state":"open","pull_request":{}}]' ;;
  *"assignee=bot"*) echo '[{"number":1,"title":"One","body":"Depends on #5","state":"open","labels":[],"assignees":[{"login":"bot"}],"created_at":"2026-01-01T00:00:00Z"},{"number":2,"title":"Two","body":"","state":"open","labels":[],"assignees":[{"login":"bot"}],"milestone":{"title":"M1","due_on":"2026-02-01T00:00:00Z"},"created_at":"2026-01-02T00:00:00Z"}]' ;;
  *"dependencies/blocked_by"*) echo '[]' ;;
  *"issues/5") echo '{"number":5,"title":"Five","state":"open"}' ;;
  *"pulls -f head="*) echo '[{"number":30,"html_url":"u","state":"open","head":{"sha":"abc"}}]' ;;
  *"pulls/30/reviews"*) echo '[{"id":1,"state":"APPROVED","body":"","user":{"login":"me"}},{"id":2,"node_id":"PRR_2","state":"CHANGES_REQUESTED","body":"redo","user":{"login":"me"}}]' ;;
  *"reviewThreads"*) echo '{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[{"id":"PRRT_3","isResolved":false,"comments":{"nodes":[{"databaseId":3,"id":"PRRC_3","body":"rename","path":"a.rs","line":4,"state":"SUBMITTED","author":{"__typename":"Bot","login":"coderabbitai"}}]}},{"id":"PRRT_5","isResolved":false,"comments":{"nodes":[{"databaseId":5,"id":"PRRC_5","body":"draft","path":"c.rs","line":1,"state":"PENDING","author":{"__typename":"User","login":"me"}}]}},{"id":"PRRT_9","isResolved":true,"comments":{"nodes":[{"databaseId":9,"id":"PRRC_9","body":"done already","path":"b.rs","line":2,"state":"SUBMITTED","author":{"__typename":"User","login":"me"}}]}}]}}}}}' ;;
  *"pulls/30/comments"*) echo '[{"id":3,"body":"rename","path":"a.rs","line":4,"user":{"login":"me"}}]' ;;
  *"issues/30/comments"*) echo '[]' ;;
  *"check-runs"*) echo '{"check_runs":[{"id":7,"name":"ci","conclusion":"failure","output":{"title":"tests","summary":"2 failed"}},{"id":8,"name":"lint","conclusion":"success"}]}' ;;
  *"search/issues"*"5 in:body"*) echo '{"items":[{"number":30,"body":"Fixes #5","state":"open"},{"number":31,"body":"Fixes fork/app#5","state":"open"}]}' ;;
  *"search/issues"*"99 in:body"*) echo '{"items":[]}' ;;
  *"pulls/30") echo '{"number":30,"html_url":"u","state":"open","head":{"sha":"abc"}}' ;;
  *"pulls/31") echo '{"number":31,"html_url":"u31","state":"open","head":{"sha":"def"}}' ;;
  *) echo '{}' ;;
esac
"#;

fn fake(dir: &Path) -> GitHub {
    let script = dir.join("gh");
    std::fs::write(&script, FAKE).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&script, mode).unwrap();
    GitHub::new(script.to_string_lossy().into_owned())
}

fn calls(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("calls.log")).unwrap_or_default()
}

#[tokio::test]
async fn merges_label_and_assignee_selectors_without_prs() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let selector = Selector {
        labels: vec!["amaru".into()],
        assignee: Some("bot".into()),
    };
    let issues = gh.eligible("me/app", &selector).await.unwrap();
    let numbers: Vec<u64> = issues.iter().map(|i| i.number).collect();
    assert_eq!(numbers, [1, 2]);
    assert_eq!(issues[0].blocked_by, [5]);
    assert_eq!(
        issues[1].milestone_due.as_deref(),
        Some("2026-02-01T00:00:00Z")
    );
}

#[tokio::test]
async fn takes_pull_requests_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path()).with_pull_requests();
    let selector = Selector {
        labels: vec!["amaru".into()],
        assignee: None,
    };
    let issues = gh.eligible("me/app", &selector).await.unwrap();
    let numbers: Vec<u64> = issues.iter().map(|i| i.number).collect();
    assert_eq!(numbers, [1, 9]);
}

#[tokio::test]
async fn collects_feedback_and_failed_checks() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let target = Target {
        upstream: "org/app".into(),
        fork: Some("bot/app".into()),
    };
    let pr = gh.find_pr(&target, "amaru/1-x").await.unwrap().unwrap();
    assert!(calls(dir.path()).contains("head=bot:amaru/1-x"));
    let found = gh.feedback("org/app", &pr).await.unwrap();
    // The viewer's unsubmitted comment (PRRT_5, state PENDING) is left out.
    // The resolved thread (PRRT_9) is kept: a follow-up can land in an
    // answered thread, so `handled_feedback` drops duplicates instead.
    let ids: Vec<&str> = found.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, ["review-2", "line-3", "line-9", "check-7-abc"]);
    assert_eq!(found[0].node_id.as_deref(), Some("PRR_2"));
    assert_eq!(found[1].path.as_deref(), Some("a.rs"));
    assert_eq!(found[1].node_id.as_deref(), Some("PRRC_3"));
    assert_eq!(found[1].thread_node_id.as_deref(), Some("PRRT_3"));
    // `isResolved` rides along on the same query: PRRT_3 is open, PRRT_9 is
    // resolved, so a follow-up there can be told from a skipped comment.
    assert!(!found[1].thread_resolved);
    assert!(found[2].thread_resolved);
    // GraphQL names a bot without the `[bot]` suffix REST uses; it is
    // restored so the author matches reviewers and the REST feedback.
    assert_eq!(found[1].author, "coderabbitai[bot]");
    // The GraphQL `__typename: "Bot"` marks it a bot, so it is not re-requested.
    assert!(found[1].author_is_bot);
    assert!(!found[0].author_is_bot, "the human review is not a bot");
    assert!(found[3].body.contains("2 failed"));
    // The line comments come from GraphQL (through variables), not REST.
    let log = calls(dir.path());
    assert!(log.contains("reviewThreads"));
    assert!(log.contains("isResolved"), "{log}");
    assert!(log.contains("-F number=30"), "{log}");
}

#[tokio::test]
async fn resolves_a_review_thread() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    gh.resolve_thread("PRRT_3").await.unwrap();
    let log = calls(dir.path());
    assert!(log.contains("graphql -f query=mutation"), "{log}");
    assert!(log.contains("resolveReviewThread"), "{log}");
    assert!(log.contains("PRRT_3"), "{log}");
}

#[tokio::test]
async fn requests_reviewers_in_one_call() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    gh.request_review("org/app", 30, &["me".into(), "you".into()])
        .await
        .unwrap();
    let log = calls(dir.path());
    assert!(
        log.contains("-X POST repos/org/app/pulls/30/requested_reviewers"),
        "{log}"
    );
    assert!(
        log.contains("-f reviewers[]=me -f reviewers[]=you"),
        "{log}"
    );
    // No reviewers: no call.
    gh.request_review("org/app", 30, &[]).await.unwrap();
    assert_eq!(calls(dir.path()).matches("requested_reviewers").count(), 1);
}

#[tokio::test]
async fn replies_in_line_threads_and_encodes_labels() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let line = Feedback {
        id: "line-3".into(),
        kind: FeedbackKind::LineComment,
        author: "me".into(),
        author_is_bot: false,
        body: String::new(),
        path: None,
        line: None,
        node_id: Some("PRRC_3".into()),
        thread_node_id: None,
        thread_resolved: false,
        on_pr: None,
    };
    gh.reply("org/app", 30, &line, "done").await.unwrap();
    gh.react(&line, Reaction::Eyes).await.unwrap();
    gh.react(&line, Reaction::Off).await.unwrap();
    gh.remove_label("org/app", 1, "amaru:working")
        .await
        .unwrap();
    let log = calls(dir.path());
    assert!(log.contains("pulls/30/comments/3/replies -f body=done"));
    assert!(log.contains("labels/amaru%3Aworking"));
    assert!(log.contains("graphql -f query=mutation"));
    assert!(log.contains("content: EYES"));
    assert!(log.contains("-f id=PRRC_3"));
    assert_eq!(log.matches("graphql").count(), 1);
}

/// A fake `gh` for forks: `bot/app` and `org-bot/app` exist once created,
/// `bot/other` is a fork of something else, `bot/plain` is no fork at all.
const FORKS: &str = r#"#!/bin/sh
dir=$(dirname "$0")
echo "$*" >> "$dir/calls.log"
fork='{"full_name":"%s","fork":true,"parent":{"full_name":"org/app"},"source":{"full_name":"org/app"}}'
case "$*" in
  "api user") echo '{"login":"bot"}' ;;
  "api -X POST repos/org/app/forks"*"organization=org-bot") touch "$dir/created-org"; printf "$fork" org-bot/app ;;
  "api -X POST repos/org/app/forks -f name=app"*) touch "$dir/created-bot"; printf "$fork" bot/app ;;
  "api -X POST repos/org/app/forks -f name=taken") printf "$fork" bot/app ;;
  "api repos/bot/app") [ -f "$dir/created-bot" ] || { echo 'gh: Not Found (HTTP 404)' >&2; exit 1; }; printf "$fork" bot/app ;;
  "api repos/org-bot/app") [ -f "$dir/created-org" ] || { echo 'gh: Not Found (HTTP 404)' >&2; exit 1; }; printf "$fork" org-bot/app ;;
  "api repos/bot/other") echo '{"full_name":"bot/other","fork":true,"parent":{"full_name":"else/app"}}' ;;
  "api repos/bot/plain") echo '{"full_name":"bot/plain","fork":false}' ;;
  "api repos/bot/taken") echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
  "api repos/bot/down") echo 'gh: Bad Gateway (HTTP 502)' >&2; exit 1 ;;
  "api -X DELETE repos/org/app/issues/1/labels/gone") echo 'gh: Label does not exist (HTTP 404)' >&2; exit 1 ;;
  "api -X DELETE repos/org/app/issues/2/labels/down") echo 'gh: Bad Gateway (HTTP 502)' >&2; exit 1 ;;
  *) echo '{}' ;;
esac
"#;

fn forks(dir: &Path) -> GitHub {
    let script = dir.join("gh");
    std::fs::write(&script, FORKS).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&script, mode).unwrap();
    GitHub::new(script.to_string_lossy().into_owned())
        .with_fork_wait(Duration::from_millis(50), Duration::from_millis(10))
}

#[tokio::test]
async fn reports_api_errors_but_not_a_missing_label() {
    let dir = tempfile::tempdir().unwrap();
    let gh = forks(dir.path());
    gh.remove_label("org/app", 1, "gone").await.unwrap();
    let error = gh.remove_label("org/app", 2, "down").await.unwrap_err();
    assert!(format!("{error:#}").contains("HTTP 502"), "{error:#}");
    let error = gh.can_push("bot/down").await.unwrap_err();
    assert!(format!("{error:#}").contains("HTTP 502"), "{error:#}");
    assert!(
        !gh.can_push("bot/taken").await.unwrap(),
        "a 404 is no access"
    );
}

fn forked(fork: &str) -> Target {
    Target {
        upstream: "org/app".into(),
        fork: Some(fork.into()),
    }
}

#[tokio::test]
async fn creates_a_missing_fork_once() {
    let dir = tempfile::tempdir().unwrap();
    let gh = forks(dir.path());
    gh.ensure_fork(&forked("bot/app")).await.unwrap();
    gh.ensure_fork(&forked("bot/app")).await.unwrap();
    let log = calls(dir.path());
    assert_eq!(log.matches("/forks").count(), 1, "{log}");
    assert!(!log.contains("organization="));
    // A fork owned by an organization is made there.
    gh.ensure_fork(&forked("org-bot/app")).await.unwrap();
    assert!(calls(dir.path()).contains("-f name=app -f organization=org-bot"));
}

#[tokio::test]
async fn refuses_a_repository_that_is_not_a_fork_of_upstream() {
    let dir = tempfile::tempdir().unwrap();
    let gh = forks(dir.path());
    for (fork, says) in [
        ("bot/other", "is a fork of else/app"),
        ("bot/plain", "is not a fork"),
        ("bot/taken", "set `fork: bot/app`"),
    ] {
        let error = gh.ensure_fork(&forked(fork)).await.unwrap_err();
        assert!(error.is::<ForkError>(), "{fork}: {error:#}");
        assert!(format!("{error:#}").contains(says), "{fork}: {error:#}");
    }
    // Other failures may pass, so they are not a ForkError.
    let error = gh.ensure_fork(&forked("bot/down")).await.unwrap_err();
    assert!(!error.is::<ForkError>());
    let direct = Target {
        upstream: "org/app".into(),
        fork: None,
    };
    gh.ensure_fork(&direct).await.unwrap();
}

#[test]
fn references_issue_matches_closing_keywords() {
    assert!(references_issue("fixes #12", 12));
    assert!(references_issue("closes #12", 12));
    assert!(references_issue("resolves #12", 12));
    assert!(references_issue("fix #12", 12));
    assert!(references_issue("close #12", 12));
    assert!(references_issue("resolve #12", 12));
    assert!(references_issue("fixed #12", 12));
    assert!(references_issue("closed #12", 12));
    assert!(references_issue("resolved #12", 12));
    assert!(references_issue("fixes  #12\nand more", 12));
    assert!(!references_issue("fixes #123", 12));
    assert!(!references_issue("fixes #1", 12));
    assert!(!references_issue("see #12", 12));
    assert!(!references_issue("fixes 12", 12));
    assert!(references_issue("this fixes #12.", 12));
    assert!(references_issue("fixes #12, closes #13", 12));
    assert!(references_issue("fixes #12, closes #13", 13));
    // Cross-repo references from fork PRs.
    assert!(references_issue("fixes org/repo#12", 12));
    assert!(references_issue("closes org/repo#12.", 12));
    assert!(references_issue("fix my-org/my.repo#12\n", 12));
    assert!(!references_issue("fixes org/repo#123", 12));
    assert!(!references_issue("fixes not-a-repo#12", 12));
}

#[tokio::test]
async fn finds_open_prs_for_an_issue_including_forks() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let prs = gh.prs_for_issue("me/app", 5).await.unwrap();
    // Both #5 (same-repo) and fork/app#5 (cross-repo) match.
    let numbers: Vec<u64> = prs.iter().map(|pr| pr.number).collect();
    assert_eq!(numbers, [30, 31]);
    assert!(prs.iter().all(|pr| pr.open));
    // No results for an issue nobody references.
    let none = gh.prs_for_issue("me/app", 99).await.unwrap();
    assert!(none.is_empty());
}
