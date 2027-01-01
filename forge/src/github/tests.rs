use super::*;
use std::path::Path;

/// A fake `gh` that logs its arguments and answers from canned JSON. GET
/// calls run through `--include`, so the body is wrapped in a status line and
/// an `ETag` header, as `gh api --include` prints it; the ETag is constant, so
/// the fake always answers 200 (the ETag round trip itself is covered by the
/// dedicated `get` tests).
///
/// Each `case` arm inside the `$(...)` opens with `(`: macOS `/bin/sh` is
/// bash 3.2, which cannot parse a bare `pattern)` arm inside a command
/// substitution, while every POSIX shell accepts the `(pattern)` form.
const FAKE: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
body=$(case "$*" in
  (*"labels=amaru"*) echo '[{"number":1,"title":"One","body":"Depends on #5","state":"open","labels":[{"name":"amaru"}],"assignees":[],"created_at":"2026-01-01T00:00:00Z"},{"number":9,"title":"A PR","state":"open","pull_request":{}}]' ;;
  (*"assignee=bot"*) echo '[{"number":1,"title":"One","body":"Depends on #5","state":"open","labels":[],"assignees":[{"login":"bot"}],"created_at":"2026-01-01T00:00:00Z"},{"number":2,"title":"Two","body":"","state":"open","labels":[],"assignees":[{"login":"bot"}],"milestone":{"title":"M1","due_on":"2026-02-01T00:00:00Z"},"created_at":"2026-01-02T00:00:00Z"}]' ;;
  (*"dependencies/blocked_by"*) echo '[]' ;;
  (*"issues/5") echo '{"number":5,"title":"Five","state":"open"}' ;;
  (*"pulls -f head="*) echo '[{"number":30,"html_url":"u","state":"open","head":{"sha":"abc"}}]' ;;
  (*"pulls/30/reviews"*) echo '[{"id":1,"state":"APPROVED","body":"","user":{"login":"me"}},{"id":2,"node_id":"PRR_2","state":"CHANGES_REQUESTED","body":"redo","user":{"login":"me"}}]' ;;
  (*"reviewThreads"*) echo '{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[{"id":"PRRT_3","isResolved":false,"comments":{"nodes":[{"databaseId":3,"id":"PRRC_3","url":"https://pr/3","pullRequestReview":{"state":"APPROVED"},"body":"rename","path":"a.rs","line":4,"state":"SUBMITTED","author":{"__typename":"Bot","login":"coderabbitai"}}]}},{"id":"PRRT_5","isResolved":false,"comments":{"nodes":[{"databaseId":5,"id":"PRRC_5","body":"draft","path":"c.rs","line":1,"state":"PENDING","author":{"__typename":"User","login":"me"}}]}},{"id":"PRRT_9","isResolved":true,"comments":{"nodes":[{"databaseId":9,"id":"PRRC_9","body":"done already","path":"b.rs","line":2,"state":"SUBMITTED","author":{"__typename":"User","login":"me"}}]}}]}}}}}' ;;
  (*"pulls/30/comments"*) echo '[{"id":3,"body":"rename","path":"a.rs","line":4,"user":{"login":"me"}}]' ;;
  (*"/issues "*"title="*) echo '{"number":77,"html_url":"https://issue/77"}' ;;
  (*"issues/30/comments"*) echo '[]' ;;
  (*"check-runs"*) echo '{"check_runs":[{"id":7,"name":"ci","conclusion":"failure","output":{"title":"tests","summary":"2 failed"}},{"id":8,"name":"lint","conclusion":"success"}]}' ;;
  (*"search/issues"*"5 in:body"*) echo '{"items":[{"number":30,"body":"Fixes #5","state":"open"},{"number":31,"body":"Fixes me/app#5","state":"open"},{"number":32,"body":"Fixes fork/app#5","state":"open"}]}' ;;
  (*"search/issues"*"99 in:body"*) echo '{"items":[]}' ;;
  (*"pulls/40/reviews"*) echo '{"id":4}' ;;
  (*"pulls/40") echo '{"number":40,"title":"Add it","body":null,"state":"closed","draft":false,"user":null,"labels":[],"base":{"ref":"main"},"head":{"sha":"fee"},"created_at":"2026-01-03T00:00:00Z"}' ;;
  (*"pulls -f state=closed -f sort=updated -f direction=desc"*) echo '[{"number":42,"title":"Fix","state":"closed","labels":[{"name":"backport/3.x"}],"base":{"ref":"main"},"head":{"sha":"dad"},"merged_at":"2026-01-04T00:00:00Z","merge_commit_sha":"beef"},{"number":43,"title":"No","state":"closed","labels":[],"base":{"ref":"main"},"head":{"sha":"bad"},"merged_at":null,"merge_commit_sha":"f00"}]' ;;
  (*"pulls/42/commits"*) echo '[{"sha":"dad","commit":{"author":{"name":"Ann","email":"ann@example.com","date":"2026-01-03T00:00:00Z"}}}]' ;;
  (*"pulls -f state=open"*) echo '[{"number":41,"title":"Parse","body":"It parses","state":"open","draft":true,"user":{"login":"ann"},"labels":[{"name":"needs-review"}],"base":{"ref":"dev"},"head":{"sha":"cab"},"created_at":"2026-01-02T00:00:00Z","requested_reviewers":[{"login":"bob"}],"requested_teams":[{"slug":"core"}]}]' ;;
  (*"pulls/30") echo '{"number":30,"html_url":"u","state":"open","review_comments":2,"head":{"sha":"abc"}}' ;;
  (*"pulls/31") echo '{"number":31,"html_url":"u31","state":"open","head":{"sha":"def"}}' ;;
  (*) echo '{}' ;;
esac)
case "$*" in
  *--include*) printf 'HTTP/2.0 200 OK\r\nETag: "etag"\r\n\r\n%s\n' "$body" ;;
  *) printf '%s\n' "$body" ;;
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
    let found = gh.feedback("org/app", &pr).await.unwrap().feedback;
    // The viewer's unsubmitted comment (PRRT_5, state PENDING) is left out.
    // The resolved thread (PRRT_9) is kept: a follow-up can land in an
    // answered thread, so `handled_feedback` drops duplicates instead.
    let ids: Vec<&str> = found.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, ["review-2", "line-3", "line-9", "check-7-abc"]);
    assert_eq!(found[0].node_id.as_deref(), Some("PRR_2"));
    assert_eq!(found[1].path.as_deref(), Some("a.rs"));
    assert_eq!(found[1].node_id.as_deref(), Some("PRRC_3"));
    assert_eq!(found[1].thread_node_id.as_deref(), Some("PRRT_3"));
    assert_eq!(found[1].thread_root, Some(3));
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

/// A review and its line comments say what it decided; one without a text is a
/// review too, but no feedback.
#[tokio::test]
async fn tells_what_the_reviews_decided() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let received = gh.feedback("org/app", &gated_pr("u1", "abc")).await;
    let Received { feedback, reviews } = received.unwrap();
    let verdicts: Vec<Verdict> = reviews.iter().map(|r| r.verdict).collect();
    assert_eq!(verdicts, [Verdict::Approve, Verdict::RequestChanges]);
    let states: Vec<Option<ReviewState>> = feedback.iter().map(|f| f.review).collect();
    let expected = [
        Some(ReviewState::ChangesRequested),
        Some(ReviewState::Approved),
        Some(ReviewState::Commented),
        None,
    ];
    assert_eq!(states, expected);
    assert_eq!(feedback[1].url.as_deref(), Some("https://pr/3"));
}

/// A dismissed review is not a remark: it asks for nothing.
#[test]
fn tells_a_dismissed_review_from_a_remark() {
    let read = |state: &str| {
        let raw = json!({ "id": 1, "state": state, "body": "a nit", "user": { "login": "me" } });
        let comment = json!({ "databaseId": 2, "pullRequestReview": { "state": state } });
        let mut read = review_feedback(&[raw]);
        read.push(line_feedback(None, false, &comment));
        [read[0].asks_nothing(), read[1].asks_nothing()]
    };
    assert_eq!(read("DISMISSED"), [true, true]);
    assert_eq!(read("APPROVED"), [true, true]);
    assert_eq!(read("COMMENTED"), [false, false]);
    assert_eq!(read("CHANGES_REQUESTED"), [false, false]);
}

#[tokio::test]
async fn pr_reads_the_review_comment_count() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    // `to_pr` reads `review_comments` from the single-PR endpoint, which the
    // thread gate keys on; a broken parse or a renamed field would read 0.
    let pr = gh.pr("org/app", 30).await.unwrap();
    assert_eq!(pr.review_comments, 2);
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

fn line_comment(id: &str) -> Feedback {
    Feedback {
        id: id.into(),
        kind: FeedbackKind::LineComment,
        author: "me".into(),
        author_is_bot: false,
        body: String::new(),
        path: None,
        line: None,
        node_id: Some("PRRC_3".into()),
        thread_node_id: None,
        outdated: None,
        thread_root: None,
        thread_resolved: false,
        on_pr: None,
        ci_run: None,
        review: None,
        url: None,
    }
}

/// GitHub refuses a reply to a reply: it goes to the thread's first comment.
#[tokio::test]
async fn answers_a_follow_up_at_the_root_of_its_thread() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let follow_up = Feedback {
        thread_root: Some(3),
        ..line_comment("line-8")
    };
    gh.reply("org/app", 30, &follow_up, "again").await.unwrap();
    let log = calls(dir.path());
    assert!(log.contains("pulls/30/comments/3/replies -f body=again"));
}

#[tokio::test]
async fn replies_in_line_threads_and_encodes_labels() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let line = line_comment("line-3");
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
  "api repos/org/readable") echo '{"full_name":"org/readable","permissions":{"admin":false,"maintain":false,"push":false,"triage":false,"pull":true}}' ;;
  "api repos/org/triaged") echo '{"full_name":"org/triaged","permissions":{"admin":false,"maintain":false,"push":false,"triage":true,"pull":true}}' ;;
  "api repos/org/writable") echo '{"full_name":"org/writable","permissions":{"push":true}}' ;;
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

#[tokio::test]
async fn tells_what_the_token_may_do_with_a_repository_and_who_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let gh = forks(dir.path());
    assert_eq!(gh.repo_access("bot/taken").await.unwrap(), None);
    // No permissions listed: only a call tells.
    let unknown = gh.repo_access("bot/plain").await.unwrap();
    assert_eq!(unknown, Some(Rights::Unknown));
    assert!(!Rights::Unknown.push() && !Rights::Unknown.below_triage());
    let read = gh.repo_access("org/readable").await.unwrap();
    assert_eq!(read, Some(Rights::Read));
    let triage = gh.repo_access("org/triaged").await.unwrap();
    assert_eq!(triage, Some(Rights::Triage));
    assert_eq!(
        gh.repo_access("org/writable").await.unwrap(),
        Some(Rights::Write)
    );
    assert!(gh.can_push("org/writable").await.unwrap());
    let error = gh.repo_access("bot/down").await.unwrap_err();
    assert!(format!("{error:#}").contains("HTTP 502"), "{error:#}");
    assert_eq!(gh.login().await.unwrap(), "bot");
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
        ("bot/taken", "works with `fork: bot/app`"),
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

/// A fake `gh` for the ETag cache: every GET answers 200 with the body
/// `{"n":1}` and the ETag `"v1"`, but a request that carries any
/// `If-None-Match` gets a 304, as `gh api` reports it (exit 1, stderr
/// `gh: HTTP 304`, the status line on stdout).
const ETAG: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
case "$*" in
  *If-None-Match*)
    printf 'HTTP/2.0 304 Not Modified\r\nETag: "v1"\r\n\r\n'
    echo 'gh: HTTP 304' >&2
    exit 1 ;;
  *)
    printf 'HTTP/2.0 200 OK\r\nETag: "v1"\r\n\r\n{"n":1}\n' ;;
esac
"#;

/// A fake `gh` that always answers 304, to reach the "304 with nothing
/// cached" error.
const ALWAYS_304: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
printf 'HTTP/2.0 304 Not Modified\r\n\r\n'
echo 'gh: HTTP 304' >&2
exit 1
"#;

/// A fake `gh` whose GET prints a 200 status line and the ETag header but no
/// body, then exits 1, as `gh` does when the connection drops after the
/// headers (or the timeout fires mid-body). The response must not be cached.
const CUT_OFF: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
printf 'HTTP/2.0 200 OK\r\nETag: "v1"\r\n\r\n'
echo 'gh: unexpected EOF' >&2
exit 1
"#;

fn scripted(dir: &Path, script: &str) -> GitHub {
    let path = dir.join("gh");
    std::fs::write(&path, script).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&path, mode).unwrap();
    GitHub::new(path.to_string_lossy().into_owned())
}

#[tokio::test]
async fn get_stores_the_etag_then_revalidates_and_reuses_the_body() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), ETAG);
    // A 200 stores the ETag and returns the body.
    let first = gh.get(Request::get("repos/me/app/pulls/1")).await.unwrap();
    assert_eq!(first["n"], 1);
    let log = calls(dir.path());
    let lines: Vec<&str> = log.lines().collect();
    assert!(lines[0].contains("--include"), "{log}");
    assert!(
        !lines[0].contains("If-None-Match"),
        "first is unconditional: {log}"
    );
    // The next call sends If-None-Match and, on a 304, returns the cached body.
    let second = gh.get(Request::get("repos/me/app/pulls/1")).await.unwrap();
    assert_eq!(second["n"], 1);
    let log = calls(dir.path());
    assert!(
        log.lines()
            .nth(1)
            .unwrap()
            .contains("If-None-Match: \"v1\""),
        "{log}"
    );
}

#[tokio::test]
async fn get_fails_on_a_304_with_nothing_cached() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), ALWAYS_304);
    let error = gh
        .get(Request::get("repos/me/app/pulls/1"))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("304 Not Modified but the cache has no body"),
        "{error:#}"
    );
}

#[tokio::test]
async fn get_does_not_cache_a_response_cut_off_after_its_headers() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), CUT_OFF);
    // A 200 status line with no body and a non-zero exit is an error, not a
    // cached `null` that every later 304 would serve.
    let error = gh
        .get(Request::get("repos/me/app/pulls/1"))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("unexpected EOF"), "{error:#}");
    // Nothing was cached, so the next call is still unconditional.
    assert!(gh.get(Request::get("repos/me/app/pulls/1")).await.is_err());
    let log = calls(dir.path());
    assert!(
        !log.contains("If-None-Match"),
        "a cut-off response must not be cached: {log}"
    );
}

#[test]
fn the_etag_cache_evicts_the_least_recently_used_entry() {
    let mut cache = EtagCache::default();
    for i in 0..CACHE_CAP {
        cache.store(format!("k{i}"), format!("e{i}"), format!("{i}"));
    }
    assert_eq!(cache.entries.len(), CACHE_CAP);
    // Use k0 so it is the most recent; k1 is now the least recently used.
    assert!(cache.peek("k0").is_some());
    cache.store("k-new".into(), "e".into(), "new".into());
    assert_eq!(cache.entries.len(), CACHE_CAP, "stays under the cap");
    assert!(
        cache.peek("k1").is_none(),
        "the least recently used was evicted"
    );
    assert!(cache.peek("k0").is_some(), "a recently used entry stays");
    assert!(cache.peek("k-new").is_some(), "the fresh entry stays");
}

#[test]
fn the_etag_cache_evicts_to_stay_under_the_byte_budget() {
    let mut cache = EtagCache::default();
    // Four bodies a quarter of the budget each: the fourth fills it exactly,
    // the fifth tips it over and evicts the least recently used.
    let big = "x".repeat(CACHE_BYTES / 4);
    for i in 0..4 {
        cache.store(format!("k{i}"), String::new(), big.clone());
    }
    assert_eq!(cache.entries.len(), 4, "well under the entry cap");
    assert!(cache.bytes <= CACHE_BYTES, "filled to the budget, not over");
    // Touch k0 so k1 becomes the least recently used before the next store.
    assert!(cache.peek("k0").is_some());
    cache.store("k4".into(), String::new(), big.clone());
    assert!(cache.bytes <= CACHE_BYTES, "stays within the byte budget");
    assert!(
        cache.peek("k1").is_none(),
        "the least recently used was evicted to make room"
    );
    assert!(cache.peek("k0").is_some(), "a recently used entry stays");
    assert!(cache.peek("k4").is_some(), "the fresh entry stays");
}

#[test]
fn a_response_over_the_byte_budget_is_not_cached_and_keeps_the_others() {
    let mut cache = EtagCache::default();
    for i in 0..10 {
        cache.store(format!("k{i}"), String::new(), format!("{i}"));
    }
    assert_eq!(cache.entries.len(), 10);
    // A body larger than the whole budget is left uncached, rather than
    // evicting every other entry (and then itself) and emptying the cache.
    cache.store("k-huge".into(), String::new(), "x".repeat(CACHE_BYTES + 1));
    assert!(
        cache.peek("k-huge").is_none(),
        "the oversize body is not cached"
    );
    assert_eq!(cache.entries.len(), 10, "the small entries stay");
    assert!(cache.bytes <= CACHE_BYTES);
    // Replacing an existing key with an oversize body drops its stale entry too,
    // so the cache never serves a value that no longer matches the key.
    cache.store("k0".into(), String::new(), "x".repeat(CACHE_BYTES + 1));
    assert!(
        cache.peek("k0").is_none(),
        "the stale entry for the key is dropped"
    );
    assert_eq!(cache.entries.len(), 9);
}

/// `get` reads the cached `(etag, body)` while it builds the request, so a 304
/// returns that body even when a concurrent `get` evicts the entry before the
/// 304 comes back.
#[tokio::test]
async fn a_304_returns_the_captured_body_even_after_its_entry_was_evicted() {
    /// Empties the cache, then answers 304.
    #[derive(Debug)]
    struct Evicts(Arc<Mutex<EtagCache>>);
    #[async_trait]
    impl GitHubApi for Evicts {
        async fn send(&self, request: &Request) -> Result<Answer> {
            assert_eq!(request.etag.as_deref(), Some("\"v1\""));
            *lock(&self.0) = EtagCache::default();
            Ok(Answer::NotModified)
        }
    }
    let cache = Arc::new(Mutex::new(EtagCache::default()));
    let mut gh = GitHub::with_api(Arc::new(Evicts(Arc::clone(&cache))));
    gh.cache = Arc::clone(&cache);
    let request = Request::get("repos/me/app/pulls/1");
    let key = request.key();
    let held = ("\"v1\"".to_owned(), "7".to_owned());
    lock(&cache).store(key.clone(), held.0.clone(), held.1.clone());
    assert_eq!(gh.get(request).await.unwrap(), Value::from(7));
    // And it was stored again, so the warm entry survives the churn.
    assert_eq!(lock(&cache).peek(&key), Some(held));
}

/// A pull request with the head and `updated_at` that drive the thread gate.
fn gated_pr(updated_at: &str, head_sha: &str) -> PullRequest {
    PullRequest {
        number: 30,
        url: String::new(),
        open: true,
        merged: false,
        author: String::new(),
        head_sha: head_sha.into(),
        updated_at: updated_at.into(),
        review_comments: 0,
        requested_reviewers: Vec::new(),
        head_ref: String::new(),
        head_repo: String::new(),
        base_ref: String::new(),
        maintainer_can_modify: false,
        mergeable: None,
        body: String::new(),
    }
}

#[tokio::test]
async fn review_threads_are_reused_until_the_pull_request_changes() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let threads = || calls(dir.path()).matches("reviewThreads").count();
    gh.feedback("org/app", &gated_pr("u1", "abc"))
        .await
        .unwrap();
    // Unchanged updated_at and head: the stored threads are reused.
    gh.feedback("org/app", &gated_pr("u1", "abc"))
        .await
        .unwrap();
    assert_eq!(threads(), 1, "an unchanged pull request is not re-queried");
    // A new updated_at re-queries.
    gh.feedback("org/app", &gated_pr("u2", "abc"))
        .await
        .unwrap();
    assert_eq!(threads(), 2, "a changed updated_at re-queries");
    // A new head sha re-queries.
    gh.feedback("org/app", &gated_pr("u2", "def"))
        .await
        .unwrap();
    assert_eq!(threads(), 3, "a changed head re-queries");
    // A new line-comment count re-queries even with the same updated_at and
    // head: GitHub does not always move updated_at for a line-comment reply.
    let more = PullRequest {
        review_comments: 1,
        requested_reviewers: Vec::new(),
        ..gated_pr("u2", "def")
    };
    gh.feedback("org/app", &more).await.unwrap();
    assert_eq!(threads(), 4, "a changed review-comment count re-queries");
}

#[tokio::test]
async fn review_threads_are_re_queried_after_the_refresh_interval() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = fake(dir.path());
    gh.thread_refresh = Duration::from_millis(20);
    gh.feedback("org/app", &gated_pr("u1", "abc"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    gh.feedback("org/app", &gated_pr("u1", "abc"))
        .await
        .unwrap();
    assert_eq!(
        calls(dir.path()).matches("reviewThreads").count(),
        2,
        "an expired entry is re-queried even when nothing changed"
    );
}

/// A fake `gh` whose GraphQL query fails, so the thread gate records nothing.
const THREADS_DOWN: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
case "$*" in
  *graphql*) echo 'gh: Something went wrong (HTTP 502)' >&2; exit 1 ;;
  *--include*) printf 'HTTP/2.0 200 OK\r\nETag: "e"\r\n\r\n[]\n' ;;
  *) echo '{}' ;;
esac
"#;

#[tokio::test]
async fn a_failed_review_threads_query_is_not_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), THREADS_DOWN);
    let pr = gated_pr("u1", "abc");
    assert!(gh.feedback("org/app", &pr).await.is_err());
    // Nothing was recorded, so the next poll queries again instead of reusing
    // a result that never arrived.
    assert!(gh.feedback("org/app", &pr).await.is_err());
    assert_eq!(
        calls(dir.path()).matches("graphql").count(),
        2,
        "a failed query leaves the gate empty"
    );
}

/// A fake `gh` whose pull request 30 reads as closed, with empty feedback, so
/// the thread gate can be filled and then pruned.
const CLOSED_PR: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
case "$*" in
  *graphql*) echo '{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[]}}}}}' ;;
  *--include*)
    body=$(case "$*" in
      (*pulls/30/reviews*) echo '[]' ;;
      (*pulls/30) echo '{"number":30,"state":"closed","head":{"sha":"abc"}}' ;;
      (*comments*) echo '[]' ;;
      (*check-runs*) echo '{"check_runs":[]}' ;;
      (*) echo '{}' ;;
    esac)
    printf 'HTTP/2.0 200 OK\r\nETag: "e"\r\n\r\n%s\n' "$body" ;;
  *) echo '{}' ;;
esac
"#;

#[tokio::test]
async fn the_thread_gate_is_pruned_when_the_pull_request_closes() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), CLOSED_PR);
    let key = ("org/app".to_owned(), 30u64);
    // Polling feedback records the pull request's threads.
    gh.feedback("org/app", &gated_pr("u1", "abc"))
        .await
        .unwrap();
    assert!(lock(&gh.threads).contains_key(&key), "the gate recorded it");
    // Once the pull request is seen closed, its entry is dropped, so a
    // long-running daemon does not keep one per pull request it ever polled.
    let pr = gh.pr("org/app", 30).await.unwrap();
    assert!(!pr.open);
    assert!(
        !lock(&gh.threads).contains_key(&key),
        "the gate was pruned on close"
    );
}

/// A fake `gh` for the `blocked_by` error paths: issue 1's dependencies answer
/// 404 (an older GitHub with no dependency API), issue 2's answer 502. Issue 999
/// does not exist, and 502 cannot be read.
const BLOCKED_BY: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
case "$*" in
  (*issues/2/dependencies/blocked_by*)
    printf 'HTTP/2.0 502 Bad Gateway\r\n\r\n'; echo 'gh: HTTP 502' >&2; exit 1 ;;
  (*issues/502)
    printf 'HTTP/2.0 502 Bad Gateway\r\n\r\n'; echo 'gh: HTTP 502' >&2; exit 1 ;;
  (*issues/999)
    printf 'HTTP/2.0 404 Not Found\r\n\r\n'; echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
  (*dependencies/blocked_by*)
    printf 'HTTP/2.0 404 Not Found\r\n\r\n'; echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
  (*issues/1) printf 'HTTP/2.0 200 OK\r\nETag: "e1"\r\n\r\n{"number":1,"title":"One","body":"","state":"open","labels":[],"assignees":[],"created_at":"2026-01-01T00:00:00Z"}\n' ;;
  (*issues/3) printf 'HTTP/2.0 200 OK\r\nETag: "e3"\r\n\r\n{"number":3,"title":"Three","body":"Depends on #999, #1","state":"open","labels":[],"assignees":[],"created_at":"2026-01-01T00:00:00Z"}\n' ;;
  (*issues/4) printf 'HTTP/2.0 200 OK\r\nETag: "e4"\r\n\r\n{"number":4,"title":"Four","body":"Depends on #502","state":"open","labels":[],"assignees":[],"created_at":"2026-01-01T00:00:00Z"}\n' ;;
  (*issues/2) printf 'HTTP/2.0 200 OK\r\nETag: "e2"\r\n\r\n{"number":2,"title":"Two","body":"","state":"open","labels":[],"assignees":[],"created_at":"2026-01-01T00:00:00Z"}\n' ;;
  (*) printf 'HTTP/2.0 200 OK\r\nETag: "e"\r\n\r\n{}\n' ;;
esac
"#;

#[tokio::test]
async fn blockers_treat_a_404_as_unblocked_but_surface_other_errors() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), BLOCKED_BY);
    // A 404 on the dependency API reads as no blockers, as older GitHub
    // servers answer it.
    let issue = gh.issue("me/app", 1).await.unwrap();
    assert!(issue.blocked_by.is_empty());
    // Any other error fails intake instead of silently reading as unblocked.
    let error = gh.issue("me/app", 2).await.unwrap_err();
    assert!(format!("{error:#}").contains("HTTP 502"), "{error:#}");
}

/// One wrong number in one issue must not stop the intake of the project.
#[tokio::test]
async fn a_dependency_that_does_not_exist_blocks_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), BLOCKED_BY);
    let issue = gh.issue("me/app", 3).await.unwrap();
    assert_eq!(issue.blocked_by, [1], "without #999");
    assert!(!gh.is_open("me/app", 999, 3).await.unwrap());
    let dead = [("me/app".to_owned(), 3, 999)];
    assert_eq!(*lock(&gh.dead), dead.into(), "logged once");
    // One that cannot be read now fails, instead of reading as unblocked.
    let error = gh.issue("me/app", 4).await.unwrap_err();
    assert!(format!("{error:#}").contains("HTTP 502"), "{error:#}");
}

#[tokio::test]
async fn finds_open_prs_that_close_a_github_issue() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let prs = gh
        .prs_for_issue("me/app", &IssueRef::GitHub(5))
        .await
        .unwrap();
    // `Fixes #5` (same repo) and `Fixes me/app#5` match; `Fixes fork/app#5`,
    // which names another repository's issue, does not.
    let numbers: Vec<u64> = prs.iter().map(|pr| pr.number).collect();
    assert_eq!(numbers, [30, 31]);
    assert!(prs.iter().all(|pr| pr.open));
    // No results for an issue nobody references.
    let none = gh
        .prs_for_issue("me/app", &IssueRef::GitHub(99))
        .await
        .unwrap();
    assert!(none.is_empty());
}

const REFS: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
case "$*" in
  *"ref/heads/amaru/7-fix") echo '{"ref":"refs/heads/amaru/7-fix","object":{"sha":"abc123"}}' ;;
  *"heads/amaru/1-gone") echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
  *"heads/amaru/2-gone") echo 'gh: Reference does not exist (HTTP 422)' >&2; exit 1 ;;
  *"heads/amaru/3-down") echo 'gh: Bad Gateway (HTTP 502)' >&2; exit 1 ;;
  *) ;;
esac
"#;

#[tokio::test]
async fn deletes_a_branch_and_counts_only_a_missing_reference_as_done() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), REFS);
    assert!(gh.delete_branch("bot/app", "amaru/7-fix").await.unwrap());
    // A 404 may only mean the token cannot see the repository: not done.
    let error = gh
        .delete_branch("bot/app", "amaru/1-gone")
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("HTTP 404"), "{error:#}");
    assert!(!gh.delete_branch("bot/app", "amaru/2-gone").await.unwrap());
    let error = gh
        .delete_branch("bot/app", "amaru/3-down")
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("HTTP 502"), "{error:#}");
    let log = calls(dir.path());
    assert!(
        log.contains("api -X DELETE repos/bot/app/git/refs/heads/amaru/7-fix"),
        "{log}"
    );
}

#[tokio::test]
async fn reads_the_commit_a_branch_points_at() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), REFS);
    let head = gh.branch_head("bot/app", "amaru/7-fix").await.unwrap();
    assert_eq!(head.as_deref(), Some("abc123"));
    assert_eq!(
        gh.branch_head("bot/app", "amaru/1-gone").await.unwrap(),
        None
    );
    let error = gh.branch_head("bot/app", "amaru/3-down").await.unwrap_err();
    assert!(format!("{error:#}").contains("HTTP 502"), "{error:#}");
    let log = calls(dir.path());
    assert!(
        log.contains("api repos/bot/app/git/ref/heads/amaru/7-fix"),
        "{log}"
    );
}

#[tokio::test]
async fn looks_a_repository_up_with_the_highest_permission() {
    /// Answers every request with this JSON.
    #[derive(Debug)]
    struct Says(Value);
    #[async_trait]
    impl GitHubApi for Says {
        async fn send(&self, request: &Request) -> Result<Answer> {
            assert_eq!(*request, Request::get("repos/me/app"));
            let body = self.0.to_string();
            Ok(Answer::Fresh { etag: None, body })
        }
    }
    let gh = GitHub::with_api(Arc::new(Says(serde_json::json!({
        "full_name": "Me/App",
        "default_branch": "main",
        "private": true,
        "html_url": "https://github.com/Me/App",
        "permissions": { "admin": false, "push": true, "triage": true, "pull": true },
    }))));
    let found = gh.repository("me/app").await.unwrap();
    assert_eq!(found.name, "Me/App");
    assert_eq!(found.default_branch.as_deref(), Some("main"));
    assert_eq!(found.permission.as_deref(), Some("WRITE"));
    assert!(found.private);
    assert_eq!(found.url, "https://github.com/Me/App");
    assert_eq!(permission(&Value::Null), None);
}

/// Answers every list from items numbered 1 to `total`, cut into pages as
/// GitHub cuts them, and keeps the requests.
#[derive(Debug)]
struct Pages {
    total: usize,
    asked: Mutex<Vec<Request>>,
}

#[async_trait]
impl GitHubApi for Pages {
    async fn send(&self, request: &Request) -> Result<Answer> {
        lock(&self.asked).push(request.clone());
        let field = |name: &str| {
            let found = request.fields.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| value.as_str().unwrap().parse::<usize>().unwrap())
        };
        let (size, page) = (field("per_page").unwrap(), field("page").unwrap_or(1));
        let listed: Vec<Value> = (1..=self.total)
            .skip((page - 1) * size)
            .take(size)
            .map(|id| {
                serde_json::json!({ "id": id, "body": "b", "user": { "login": "me" },
                    "state": "COMMENTED", "conclusion": "failure" })
            })
            .collect();
        let body = if request.path.ends_with("check-runs") {
            serde_json::json!({ "total_count": self.total, "check_runs": listed })
        } else {
            Value::Array(listed)
        };
        Ok(Answer::Fresh {
            etag: None,
            body: body.to_string(),
        })
    }
}

fn paged(total: usize) -> (GitHub, Arc<Pages>) {
    let pages = Arc::new(Pages {
        total,
        asked: Mutex::default(),
    });
    let api: Arc<dyn GitHubApi> = pages.clone();
    (GitHub::with_api(api), pages)
}

/// GitHub lists comments and reviews oldest first, so the ones past the first
/// page are the newest: the ones a ticket waits for.
#[tokio::test]
async fn reads_every_page_of_reviews_comments_and_checks() {
    let (gh, _) = paged(201);
    let reviews = review_feedback(&gh.review_list("me/app", 1).await.unwrap());
    assert_eq!(reviews.len(), 201);
    assert_eq!(reviews[200].id, "review-201");
    let checks = gh.failed_checks("me/app", "abc").await.unwrap();
    assert_eq!(checks.len(), 201);
    assert_eq!(checks[200].id, "check-201-abc");
    let comments = gh.all_comments("me/app", 1).await.unwrap();
    assert_eq!(comments.len(), 201);
    assert_eq!(comments[200].id, "201");
}

/// Each later page keeps the filter of the first, and a short list costs one
/// request.
#[tokio::test]
async fn asks_for_another_page_only_after_a_full_one() {
    let since = "2026-01-01T00:00:00Z";
    for (total, requests) in [(0, 1), (99, 1), (100, 2), (101, 2)] {
        let (gh, _) = paged(total);
        assert_eq!(gh.all_comments("me/app", 1).await.unwrap().len(), total);
        let (gh, pages) = paged(total);
        let found = gh.comments_since("me/app", 1, since).await.unwrap();
        assert_eq!(found.len(), total);
        let asked = lock(&pages.asked);
        assert_eq!(asked.len(), requests, "{total} comments");
        let filtered = |r: &Request| r.fields.contains(&("since", since.into()));
        assert!(asked.iter().all(filtered), "{asked:?}");
    }
}

/// Answers the review threads of a pull request, cut into pages as GitHub cuts
/// them: `threads` threads, the last one with `comments` comments and the
/// others with one. Keeps the requests.
#[derive(Debug)]
struct Threads {
    threads: usize,
    comments: usize,
    asked: Mutex<Vec<Request>>,
}

impl Threads {
    /// The page of the items 1 to `total` that starts after `after`.
    fn page(total: usize, after: Option<&str>, node: impl Fn(usize) -> Value) -> Value {
        let start: usize = after.map_or(0, |c| c.strip_prefix("at=").unwrap().parse().unwrap());
        let end = total.min(start + 100);
        serde_json::json!({
            "pageInfo": { "hasNextPage": end < total, "endCursor": format!("at={end}") },
            "nodes": (start + 1..=end).map(node).collect::<Vec<_>>(),
        })
    }

    /// Comment `n` of thread `thread` has the id `<thread>000<n>`.
    fn comments_of(&self, thread: usize, after: Option<&str>) -> Value {
        let total = if thread == self.threads {
            self.comments
        } else {
            1
        };
        Self::page(total, after, |n| {
            serde_json::json!({ "databaseId": thread * 10_000 + n, "body": "b",
                "state": "SUBMITTED", "author": { "__typename": "User", "login": "me" } })
        })
    }
}

#[async_trait]
impl GitHubApi for Threads {
    async fn send(&self, request: &Request) -> Result<Answer> {
        lock(&self.asked).push(request.clone());
        let field = |name: &str| {
            let found = request.fields.iter().find(|(key, _)| *key == name);
            found.and_then(|(_, value)| value.as_str())
        };
        let after = field("after");
        // GitHub says where a page ends, and starts at another place than the
        // first, only when the query asks for it.
        let query = field("query").unwrap();
        let lists = if field("thread").is_some() { 1 } else { 2 };
        let cursors = query.matches("pageInfo { hasNextPage endCursor }").count();
        assert_eq!(cursors, lists, "{query}");
        assert!(query.contains("(first: 100, after: $after)"), "{query}");
        let data = if let Some(thread) = field("thread") {
            let thread = thread.strip_prefix("PRRT_").unwrap().parse().unwrap();
            serde_json::json!({ "node": { "comments": self.comments_of(thread, after) } })
        } else {
            let threads = Self::page(self.threads, after, |n| {
                serde_json::json!({ "id": format!("PRRT_{n}"), "isResolved": n == self.threads,
                    "comments": self.comments_of(n, None) })
            });
            serde_json::json!({ "repository": { "pullRequest": { "reviewThreads": threads } } })
        };
        Ok(Answer::Fresh {
            etag: None,
            body: serde_json::json!({ "data": data }).to_string(),
        })
    }
}

fn threaded(threads: usize, comments: usize) -> (GitHub, Arc<Threads>) {
    let api = Arc::new(Threads {
        threads,
        comments,
        asked: Mutex::default(),
    });
    let shared: Arc<dyn GitHubApi> = api.clone();
    (GitHub::with_api(shared), api)
}

#[tokio::test]
async fn reads_every_review_thread_and_every_comment_in_one() {
    let (gh, _) = threaded(201, 201);
    let found = gh.review_threads("me/app", 1).await.unwrap();
    assert_eq!(found.len(), 200 + 201);
    let ids: std::collections::HashSet<&str> = found.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids.len(), found.len(), "no comment is read twice");
    // A comment from a later page still belongs to its thread.
    let last = found.last().unwrap();
    assert_eq!(last.id, "line-2010201");
    assert_eq!(last.thread_node_id.as_deref(), Some("PRRT_201"));
    assert!(last.thread_resolved);
}

/// A list that ends with a full page costs no request more: GraphQL says
/// whether there is another one.
#[tokio::test]
async fn queries_review_threads_again_only_for_another_page() {
    for (threads, comments, requests) in [
        (0, 0, 1),
        (100, 100, 1),
        (101, 1, 2),
        (1, 101, 2),
        (101, 201, 4),
    ] {
        let (gh, api) = threaded(threads, comments);
        gh.review_threads("me/app", 1).await.unwrap();
        let asked = lock(&api.asked).len();
        assert_eq!(asked, requests, "{threads} threads, {comments} comments");
    }
}

/// Reading on without a cursor would give the first page again, for ever.
#[test]
fn refuses_a_next_page_without_a_cursor() {
    let page = |info: Value| next_page(&serde_json::json!({ "pageInfo": info }));
    let last = serde_json::json!({ "hasNextPage": false, "endCursor": "x" });
    assert_eq!(page(last).unwrap(), None);
    assert_eq!(page(Value::Null).unwrap(), None);
    assert!(page(serde_json::json!({ "hasNextPage": true, "endCursor": null })).is_err());
}

#[tokio::test]
async fn reads_the_pull_requests_people_open() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let open = gh.open_pulls("me/app").await.unwrap();
    let expected = Pull {
        number: 41,
        open: true,
        draft: true,
        title: "Parse".into(),
        body: "It parses".into(),
        author: "ann".into(),
        labels: vec!["needs-review".into()],
        base_ref: "dev".into(),
        head_sha: "cab".into(),
        created_at: "2026-01-02T00:00:00Z".into(),
        requested_reviewers: vec!["bob".into()],
        merged: None,
    };
    assert_eq!(open, [expected]);
    // One without a description, whose author deleted their account.
    let closed = gh.pull("me/app", 40).await.unwrap();
    assert!(!closed.open && closed.body.is_empty() && closed.author.is_empty());
}

#[tokio::test]
async fn reads_what_merged_and_the_commits_it_had() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let closed = gh.closed_pulls("me/app").await.unwrap();
    let merged = Merged {
        at: "2026-01-04T00:00:00Z".into(),
        commit: "beef".into(),
    };
    assert_eq!((closed[0].number, &closed[0].merged), (42, &Some(merged)));
    // GitHub names a commit here too, one that never landed.
    assert_eq!((closed[1].number, &closed[1].merged), (43, &None));
    let commit = PullCommit {
        sha: "dad".into(),
        author_email: "ann@example.com".into(),
        authored_at: "2026-01-03T00:00:00Z".into(),
    };
    assert_eq!(gh.pull_commits("me/app", 42).await.unwrap(), [commit]);
}

#[tokio::test]
async fn submits_a_review_with_its_verdict_and_commit() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let mut review = NewReview {
        body: "Looks right".into(),
        verdict: Verdict::RequestChanges,
        commit: "fee".into(),
        comments: Vec::new(),
    };
    gh.submit_review("me/app", 40, &review).await.unwrap();
    review.verdict = Verdict::Comment;
    review.commit = "old".into();
    gh.submit_review("me/app", 40, &review).await.unwrap();
    let calls = calls(dir.path());
    let sent: Vec<&str> = calls.lines().collect();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].contains("event=REQUEST_CHANGES") && sent[0].contains("commit_id=fee"));
    assert!(sent[1].contains("event=COMMENT") && sent[1].contains("commit_id=old"));
}

#[test]
fn reads_who_submitted_a_review_and_what_it_said() {
    let read = |state: &str| {
        submitted(&serde_json::json!({
            "user": { "login": "bot" }, "body": "Hm", "state": state, "commit_id": "fee",
        }))
    };
    let approved = read("APPROVED");
    assert_eq!(
        (approved.author.as_str(), approved.body.as_str()),
        ("bot", "Hm")
    );
    assert_eq!(
        (approved.verdict, approved.commit.as_str()),
        (Verdict::Approve, "fee")
    );
    assert_eq!(read("CHANGES_REQUESTED").verdict, Verdict::RequestChanges);
    for other in ["COMMENTED", "DISMISSED"] {
        assert_eq!(read(other).verdict, Verdict::Comment, "{other}");
    }
    assert!(read("DISMISSED").dismissed && !read("COMMENTED").dismissed);
}

#[tokio::test]
async fn opens_an_issue() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let opened = gh.create_issue("me/app", "Rename it", "> Rename it");
    let opened = opened.await.unwrap();
    assert_eq!(
        (opened.name.as_str(), opened.url.as_str()),
        ("me/app#77", "https://issue/77")
    );
    let calls = calls(dir.path());
    assert!(calls.contains("title=Rename it"), "{calls}");
    assert!(calls.contains("body=> Rename it"), "{calls}");
}

/// The end of a pull request is read once: the gate keeps nothing for it.
#[tokio::test]
async fn forgets_the_threads_of_a_closed_pull_request() {
    let dir = tempfile::tempdir().unwrap();
    let gh = fake(dir.path());
    let mut pr = gated_pr("u1", "abc");
    pr.open = false;
    gh.feedback("org/app", &pr).await.unwrap();
    assert!(lock(&gh.threads).is_empty());
}

#[test]
fn finds_the_actions_run_behind_a_check() {
    let run = |url: &str| actions_run("https://github.com", "me/app", url);
    let job = "https://github.com/me/app/actions/runs/51917810122/job/160517722619";
    assert_eq!(run(job), Some(51_917_810_122));
    assert_eq!(run("https://github.com/Me/App/actions/runs/7"), Some(7));
    for other in [
        "",
        "https://ci.example.com/me/app/actions/runs/7",
        "https://github.com/me/other/actions/runs/7",
        "https://github.com/me/app/runs/7",
        "https://github.com/me/app/actions/runs/",
    ] {
        assert_eq!(run(other), None, "{other}");
    }
}

/// A `gh` that knows the runs 1 to 3 of `me/app`.
const RUNS: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
body=$(case "$*" in
  (*"runs/1") echo '{"id":1,"status":"completed","run_attempt":2}' ;;
  (*"runs/2") echo '{"id":2,"status":"in_progress","run_attempt":1}' ;;
  (*"runs/3") echo '{"id":3,"status":"waiting","run_attempt":1}' ;;
esac)
case "$*" in
  *--include*) printf 'HTTP/2.0 200 OK\r\nETag: "etag"\r\n\r\n%s\n' "$body" ;;
esac
"#;

#[tokio::test]
async fn reads_a_ci_run_and_starts_its_failed_jobs_again() {
    let dir = tempfile::tempdir().unwrap();
    let github = scripted(dir.path(), RUNS);
    let expected = [
        (1, CiStatus::Completed, 2),
        (2, CiStatus::Running, 1),
        (3, CiStatus::Held, 1),
    ];
    for (id, status, attempt) in expected {
        let run = github.ci_run("me/app", id).await.unwrap();
        assert_eq!(run, CiRun { status, attempt });
    }
    github.rerun_failed_jobs("me/app", 1).await.unwrap();
    let calls = calls(dir.path());
    let last = calls.lines().last().unwrap();
    assert_eq!(
        last,
        "api -X POST repos/me/app/actions/runs/1/rerun-failed-jobs"
    );
}

/// A `gh` with builds of `main`: the newest push run of workflow 1 was
/// cancelled, and its nightly is newer than its last push.
const BUILDS: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
case "$*" in *jobs/3/logs) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;; esac
body=$(case "$*" in
  (*event=push*) echo '{"workflow_runs":[
    {"id":14,"workflow_id":1,"name":"CI","status":"completed","conclusion":"cancelled","run_attempt":1},
    {"id":11,"workflow_id":1,"name":"CI","status":"completed","conclusion":"success","run_attempt":1},
    {"id":13,"workflow_id":2,"name":"Image","status":"in_progress","conclusion":null,"run_attempt":1}]}' ;;
  (*event=schedule*) echo '{"workflow_runs":[{"id":12,"workflow_id":1,"name":"CI","status":"completed",
    "conclusion":"failure","run_attempt":2,"head_sha":"abc","html_url":"u","created_at":"2026-01-01T00:00:00Z"}]}' ;;
  (*event=*) echo '{"workflow_runs":[]}' ;;
  (*runs/14) echo '{"id":14,"workflow_id":1,"status":"completed","conclusion":"cancelled"}' ;;
  (*runs/15) echo '{"id":15,"workflow_id":1,"status":"completed","conclusion":"success"}' ;;
  (*runs/12/jobs*) echo '{"jobs":[{"id":1,"name":"lint","conclusion":"success"},
    {"id":2,"name":"test","conclusion":"failure","html_url":"j2"},
    {"id":3,"name":"old","conclusion":"failure","html_url":"j3"},
    {"id":4,"name":"more","conclusion":"failure","html_url":"j4"}]}' ;;
  (*jobs/2/logs) printf '{not json\nerror: x' ;;
  (user | *" user") echo '{"login":"bot"}' ;;
  (*creator=bot*) echo '[{"number":5,"title":"It fails","state":"open","pull_request":{}},
    {"number":6,"title":"It fails","state":"open","body":"why <!-- 1 -->"}]' ;;
  (*"-X POST repos/me/app/issues"*) echo '{"number":9}' ;;
  (*) echo '{}' ;;
esac)
case "$*" in
  *--include*) printf 'HTTP/2.0 200 OK\r\nETag: "etag"\r\n\r\n%s\n' "$body" ;;
  *) printf '%s\n' "$body" ;;
esac
"#;

#[tokio::test]
async fn finds_the_newest_build_of_each_workflow() {
    let dir = tempfile::tempdir().unwrap();
    let github = scripted(dir.path(), BUILDS);
    let builds = github.builds("me/app", "main").await.unwrap();
    let found: Vec<_> = builds
        .iter()
        .map(|b| (b.id, b.workflow, b.result))
        .collect();
    let expected = [(13, 2, BuildResult::Open), (12, 1, BuildResult::Failed)];
    assert_eq!(found, expected, "a cancelled run says nothing");
    assert_eq!(builds[1].run.attempt, 2);
    let calls = calls(dir.path());
    assert_eq!(calls.lines().count(), 3);
    assert!(calls.lines().all(|c| c.contains("branch=main")), "{calls}");

    let one = github.build("me/app", 15).await.unwrap();
    assert_eq!(one.map(|b| b.result), Some(BuildResult::Passed));
    let cancelled = github.build("me/app", 14).await.unwrap();
    assert_eq!(cancelled, None);
}

#[tokio::test]
async fn reads_the_logs_of_failed_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let github = scripted(dir.path(), BUILDS);
    let jobs = github.failed_jobs("me/app", 12, 2).await.unwrap();
    let job = |name: &str, url: &str, log: &str| FailedJob {
        name: name.into(),
        url: url.into(),
        log: log.into(),
    };
    let expected = [
        job("test", "j2", "{not json\nerror: x\n"),
        job("old", "j3", ""),
    ];
    assert_eq!(jobs, expected, "a log that is gone is empty");
}

#[tokio::test]
async fn opens_an_issue_once() {
    let dir = tempfile::tempdir().unwrap();
    let github = scripted(dir.path(), BUILDS);
    let open = github.open_issue("me/app", ("It fails", "why"), "<!-- 1 -->");
    assert_eq!(open.await.unwrap(), 6, "an earlier call opened it");
    let same_title = ("It fails", "why");
    let open = github.open_issue("me/app", same_title, "<!-- 2 -->");
    assert_eq!(open.await.unwrap(), 9);
    github.close_issue("me/app", 9).await.unwrap();
    let calls = calls(dir.path());
    assert_eq!(calls.matches("-X POST").count(), 1, "{calls}");
    let last = calls.lines().last().unwrap();
    assert_eq!(last, "api -X PATCH repos/me/app/issues/9 -f state=closed");
}

/// A fake `gh` with a pull request whose review was requested several times.
const REVIEW_REQUESTS: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
case "$*" in
  *issues/30/events*) printf 'HTTP/2.0 200 OK\r\nETag: "e"\r\n\r\n%s\n' '[
    {"event":"review_requested","created_at":"2026-01-01T00:00:00Z","requested_reviewer":{"login":"bot"}},
    {"event":"review_requested","created_at":"2026-01-02T00:00:00Z","requested_reviewer":{"login":"Bot"}},
    {"event":"review_request_removed","created_at":"2026-01-03T00:00:00Z","requested_reviewer":{"login":"bot"}},
    {"event":"review_requested","created_at":"2026-01-04T00:00:00Z","requested_reviewer":{"login":"else"}},
    {"event":"review_requested","created_at":"2026-01-05T00:00:00Z","requested_team":{"slug":"bot"}}]' ;;
  *) printf 'HTTP/2.0 200 OK\r\n\r\n[]\n' ;;
esac
"#;

#[tokio::test]
async fn tells_when_a_review_was_last_requested() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), REVIEW_REQUESTS);
    let at = gh.review_requested_at("org/app", 30, "bot").await.unwrap();
    assert_eq!(at.as_deref(), Some("2026-01-02T00:00:00Z"));
    let nobody = gh.review_requested_at("org/app", 31, "bot").await.unwrap();
    assert_eq!(nobody, None);
}

#[test]
fn searches_for_an_issues_pull_requests_the_way_its_tracker_names_it() {
    let query = |issue| search_query("me/app", &issue);
    let own = query(IssueRef::GitHub(5));
    assert_eq!(own, "repo:me/app type:pr is:open 5 in:body");
    let external = query(IssueRef::External {
        repo: "org/lib".into(),
        number: 7,
    });
    assert_eq!(external, "repo:me/app type:pr is:open 7 in:body");
    let jira = query(IssueRef::Jira("APP-1".into()));
    assert_eq!(jira, "repo:me/app type:pr is:open APP-1 in:title,body");
}

fn note(line: u64, start_line: Option<u64>) -> LineNote {
    LineNote {
        path: "src/a.rs".into(),
        line,
        start_line,
        body: "@file: no\nway".into(),
    }
}

#[tokio::test]
async fn submits_the_comments_of_a_review_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let script = "#!/bin/sh\necho \"$*\" > \"$(dirname \"$0\")/calls.log\"\n\
        cat > \"$(dirname \"$0\")/body\"\n";
    let gh = scripted(dir.path(), script);
    let review = NewReview {
        body: "Two problems".into(),
        verdict: Verdict::Comment,
        commit: "fee".into(),
        comments: vec![note(4, None), note(9, Some(7))],
    };
    gh.submit_review("me/app", 40, &review).await.unwrap();
    let call = calls(dir.path());
    assert_eq!(
        call.trim(),
        "api -X POST repos/me/app/pulls/40/reviews --input -"
    );
    let body = std::fs::read_to_string(dir.path().join("body")).unwrap();
    let body: Value = serde_json::from_str(&body).unwrap();
    let text = "@file: no\nway";
    assert_eq!(
        body,
        json!({ "event": "COMMENT", "body": "Two problems", "commit_id": "fee", "comments": [
            { "path": "src/a.rs", "line": 4, "side": "RIGHT", "body": text },
            { "path": "src/a.rs", "line": 9, "side": "RIGHT", "start_line": 7,
              "start_side": "RIGHT", "body": text },
        ] })
    );
}

#[test]
fn an_outdated_comment_says_where_it_was() {
    let mut raw = json!({ "path": "a.rs", "line": null, "originalLine": 9,
        "originalStartLine": 7, "originalCommit": { "oid": "abcdef1234" } });
    let place = |raw: &Value| line_feedback(None, false, raw).place().unwrap();
    assert_eq!(
        place(&raw),
        "`a.rs:7-9` of commit `abcdef1`, which changed since"
    );
    raw["line"] = 12.into();
    assert_eq!(place(&raw), "`a.rs:12`");
    raw["line"] = Value::Null;
    raw["originalLine"] = Value::Null;
    assert_eq!(place(&raw), "`a.rs`");
}

/// `ann` has a public name, `app[bot]` none; nobody else exists.
const USERS: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
case "$*" in
  (*users/ann*) printf '%s\n' '{"login":"Ann","id":12,"name":"Ann <B>\nCo-authored-by: x"}' ;;
  (*users/app%5Bbot%5D*) echo '{"login":"app[bot]","id":13,"name":null}' ;;
  (*) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
esac
"#;

#[tokio::test]
async fn an_account_is_named_by_its_public_name_and_its_noreply_address() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), USERS);
    let ann = gh.identity("ann").await.unwrap().unwrap();
    // The name is one line, whatever it holds.
    assert_eq!(ann.name, "Ann BCo-authored-by: x");
    assert_eq!(ann.email, "12+Ann@users.noreply.github.com");
    assert_eq!(gh.identity("ANN").await.unwrap(), Some(ann));
    let calls = std::fs::read_to_string(dir.path().join("calls.log")).unwrap();
    assert_eq!(calls.lines().count(), 1, "asked once: {calls}");
    assert_eq!(gh.identity("nobody").await.unwrap(), None);
    let gh = gh.with_web("https://git.example.com:8443".into());
    let app = gh.identity("app[bot]").await.unwrap().unwrap();
    assert_eq!(app.name, "app[bot]");
    assert_eq!(app.email, "13+app[bot]@users.noreply.git.example.com");
}

/// `list.json` comes with its content, `big file.wasm` without it as GitHub
/// does over 1 MB, and `docs` is a folder.
const FILES: &str = r#"#!/bin/sh
case "$*" in
  (*contents/list.json) printf "%s\n" '{"type":"file","size":4,"encoding":"base64","content":"eyJh\nIg==\n","sha":"a1"}' ;;
  (*contents/dist/big%20file.wasm) printf "%s\n" '{"type":"file","size":3,"encoding":"none","content":"","sha":"b2"}' ;;
  (*git/blobs/b2) printf "%s\n" '{"size":3,"encoding":"base64","content":"AP8B\n"}' ;;
  (*contents/docs) printf "%s\n" '[{"type":"file","name":"a.md"}]' ;;
  (*) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
esac
"#;

#[tokio::test]
async fn reads_a_file_of_any_size_up_to_the_most_it_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), FILES);
    let file = async |path: &str, max| gh.file("acme/plugins", path, max).await;
    assert_eq!(
        file("list.json", 4).await.unwrap().unwrap(),
        [0x7b, 0x22, 0x61, 0x22]
    );
    let big = file("dist/big file.wasm", 3).await.unwrap().unwrap();
    assert_eq!(big, [0, 255, 1]);
    let error = file("list.json", 3).await.unwrap_err();
    assert!(error.to_string().contains("is larger than"), "{error:#}");
    assert_eq!(file("docs", 9).await.unwrap(), None);
    assert_eq!(file("nothing", 9).await.unwrap(), None);
}

/// A fake `gh` for the pull request and fork calls promotion makes.
const WRITES: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
lag() { printf '{"status":"x","ahead_by":%s,"behind_by":%s}\n' "$1" "$2"; }
case "$*" in
  ("api repos/bot/app/compare/org:main...main") lag 0 2 ;;
  ("api repos/bot/app/compare/org:same...same") lag 0 0 ;;
  ("api repos/bot/app/compare/org:mine...mine") lag 1 0 ;;
  ("api repos/bot/app/compare/org:"*) lag 0 1 ;;
  ("api -X POST repos/bot/app/merge-upstream -f branch=stale") echo 'gh: There are merge conflicts (HTTP 409)' >&2; exit 1 ;;
  ("api -X POST repos/bot/app/merge-upstream -f branch=raced") echo '{"message":"Successfully fetched and merged from upstream org:raced.","merge_type":"merge","base_branch":"org:raced"}' ;;
  ("api -X POST repos/bot/app/merge-upstream -f branch=down") echo 'gh: Bad Gateway (HTTP 502)' >&2; exit 1 ;;
  ("api -X POST repos/bot/app/merge-upstream -f branch="*) echo '{"merge_type":"fast-forward"}' ;;
  ("api repos/org/app") echo '{"full_name":"org/app","has_issues":true}' ;;
  ("api repos/bot/app") echo '{"full_name":"bot/app","has_issues":false,"parent":{"full_name":"org/app"}}' ;;
  ("api repos/bot/gone") echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
  (*) echo '{}' ;;
esac
"#;

#[tokio::test]
async fn closes_a_pull_request_and_posts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), WRITES);
    gh.close_pr("org/app", 30).await.unwrap();
    let log = calls(dir.path());
    assert_eq!(
        log.trim(),
        "api -X PATCH repos/org/app/pulls/30 -f state=closed",
        "one request, and no comment that a retry would post again"
    );
}

#[tokio::test]
async fn syncs_a_fork_only_when_it_is_behind() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), WRITES);
    gh.sync_fork("bot/app", "main").await.unwrap();
    assert!(calls(dir.path()).contains("-X POST repos/bot/app/merge-upstream -f branch=main"));
    gh.sync_fork("bot/app", "same").await.unwrap();
    assert!(
        !calls(dir.path()).contains("branch=same"),
        "nothing to merge"
    );
    // A repository that is not a fork has nothing to sync with.
    let error = gh.sync_fork("org/app", "main").await.unwrap_err();
    assert!(error.to_string().contains("not a fork"), "{error:#}");
}

#[tokio::test]
async fn a_diverged_fork_blocks_on_every_call_without_being_merged() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), WRITES);
    for _ in 0..2 {
        let error = gh.sync_fork("bot/app", "mine").await.unwrap_err();
        assert!(error.is::<crate::ForkDiverged>(), "{error:#}");
        let message = error.to_string();
        assert!(
            message.contains("bot/app") && message.contains("mine"),
            "{message}"
        );
    }
    assert!(
        !calls(dir.path()).contains("merge-upstream"),
        "no merge commit"
    );
}

#[tokio::test]
async fn a_fork_that_diverges_after_the_compare_blocks_too() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), WRITES);
    // Merging upstream conflicts (409), or merges with a merge commit.
    for branch in ["stale", "raced"] {
        let error = gh.sync_fork("bot/app", branch).await.unwrap_err();
        assert!(error.is::<crate::ForkDiverged>(), "{branch}: {error:#}");
    }
    // Any other failure may pass on a retry: it does not block.
    let error = gh.sync_fork("bot/app", "down").await.unwrap_err();
    assert!(!error.is::<crate::ForkDiverged>(), "{error:#}");
}

#[tokio::test]
async fn reads_whether_a_repository_has_issues() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), WRITES);
    assert!(gh.issues_enabled("org/app").await.unwrap());
    assert!(!gh.issues_enabled("bot/app").await.unwrap());
    let error = gh.issues_enabled("bot/gone").await.unwrap_err();
    assert!(error.to_string().contains("bot/gone"), "{error:#}");
}

const CLAIMS: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
fail() { echo "gh: $1" >&2; exit 1; }
case "$*" in
  *"commits/main") printf '%s\n' '{"sha":"h1","commit":{"tree":{"sha":"t1"}}}' ;;
  *"POST repos/ro/app/git/commits"*) fail 'Not Found (HTTP 404)' ;;
  *"ref=refs/amaru/claims/github-2"*) fail 'Reference already exists (HTTP 422)' ;;
  *"ref=refs/amaru/claims/github-3"*) fail 'Resource not accessible by integration (HTTP 403)' ;;
  *"ref=refs/amaru/claims/github-4"*) fail 'You have exceeded a secondary rate limit. Please wait a few minutes before you try again. (HTTP 403)' ;;
  *"POST repos/busy/app/git/commits"*) fail 'API rate limit exceeded for user ID 1. (HTTP 403)' ;;
  *"POST repos/me/app/git/commits"*) printf '%s\n' '{"sha":"c1"}' ;;
  *"POST repos/me/app/git/refs"*) printf '%s\n' '{"ref":"refs/amaru/claims/github-1","object":{"sha":"c1"}}' ;;
  *"matching-refs/amaru/claims"*) printf 'HTTP/2.0 200 OK\r\nETag: "e"\r\n\r\n%s\n' '[{"ref":"refs/amaru/claims/github-1","object":{"sha":"c1"}},{"ref":"refs/amaru/claims/jira-APP-1","object":{"sha":"c2"}}]' ;;
  *"DELETE repos/me/app/git/refs/amaru/claims/github-1") ;;
  *"DELETE"*"github-9") fail 'Reference does not exist (HTTP 422)' ;;
  *"git/ref/amaru/claims/github-1") printf '%s\n' '{"ref":"refs/amaru/claims/github-1","object":{"sha":"c1"}}' ;;
  *"git/ref/amaru/claims/github-8") printf '%s\n' '{"ref":"refs/amaru/claims/github-8","object":{"sha":"c8"}}' ;;
  *"git/ref/amaru/claims/github-9") fail 'Not Found (HTTP 404)' ;;
  *"git/commits/c1") printf '%s\n' '{"sha":"c1","message":"amaru claim github-1\n\ninstallation: abc\nholder: bot@h\nsince: 2027-01-01T00:00:00Z\n"}' ;;
  *"git/commits/c8") printf '%s\n' '{"sha":"c8","message":"made by hand"}' ;;
  *) fail 'Bad Gateway (HTTP 502)' ;;
esac
"#;

fn claim_of(name: &str) -> crate::claim::Claim {
    crate::claim::Claim {
        name: name.into(),
        installation: "abc".into(),
        holder: "bot@h".into(),
        since: "2027-01-01T00:00:00Z".into(),
    }
}

#[tokio::test]
async fn claims_an_issue_with_a_ref_that_only_one_can_create() {
    use crate::claim::Claimed;
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), CLAIMS);
    let claim = claim_of("github-1");
    let made = gh.create_claim("me/app", "main", &claim);
    assert_eq!(made.await.unwrap(), Claimed::Made);
    let claim = claim_of("github-2");
    let taken = gh.create_claim("me/app", "main", &claim);
    assert_eq!(taken.await.unwrap(), Claimed::Taken);
    let claim = claim_of("github-3");
    let refused = gh.create_claim("me/app", "main", &claim);
    assert_eq!(refused.await.unwrap(), Claimed::NoAccess);
    let claim = claim_of("github-1");
    let read_only = gh.create_claim("ro/app", "main", &claim);
    assert_eq!(read_only.await.unwrap(), Claimed::NoAccess);
    let claim = claim_of("github-1");
    let other = gh.create_claim("me/app", "dev", &claim);
    assert!(format!("{:#}", other.await.unwrap_err()).contains("HTTP 502"));
}

#[tokio::test]
async fn a_claim_is_a_commit_without_parent_and_a_ref() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), CLAIMS);
    let claim = claim_of("github-1");
    gh.create_claim("me/app", "main", &claim).await.unwrap();
    let log = calls(dir.path());
    assert!(log.contains("api repos/me/app/commits/main"), "{log}");
    assert!(
        log.contains("api -X POST repos/me/app/git/commits -f message=amaru claim github-1"),
        "{log}"
    );
    assert!(log.contains("-f tree=t1"), "{log}");
    // A commit with no parent: it holds the claim and nothing else.
    assert!(!log.contains("parents"), "{log}");
    assert!(
        log.contains(
            "api -X POST repos/me/app/git/refs -f ref=refs/amaru/claims/github-1 -f sha=c1"
        ),
        "{log}"
    );
}

#[tokio::test]
async fn lists_reads_and_releases_claims() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), CLAIMS);
    assert_eq!(
        gh.claims("me/app").await.unwrap(),
        ["github-1", "jira-APP-1"]
    );
    let held = gh.claim("me/app", "github-1").await.unwrap();
    assert_eq!(held, Some(claim_of("github-1")));
    assert_eq!(gh.claim("me/app", "github-9").await.unwrap(), None);
    // A ref a person made reads as a claim nobody holds.
    let by_hand = gh.claim("me/app", "github-8").await.unwrap().unwrap();
    assert!(by_hand.installation.is_empty());
    assert!(gh.release_claim("me/app", "github-1").await.unwrap());
    assert!(!gh.release_claim("me/app", "github-9").await.unwrap());
    let log = calls(dir.path());
    assert!(
        log.contains("api --include repos/me/app/git/matching-refs/amaru/claims"),
        "{log}"
    );
    assert!(
        log.contains("api -X DELETE repos/me/app/git/refs/amaru/claims/github-1"),
        "{log}"
    );
}

/// A rate limit is no missing right: the claim fails, and is tried again once
/// the limit passes, instead of blocking the ticket for the Write role.
#[tokio::test]
async fn a_rate_limit_is_an_error_and_not_a_missing_right() {
    let dir = tempfile::tempdir().unwrap();
    let gh = scripted(dir.path(), CLAIMS);
    let secondary = claim_of("github-4");
    let error = gh
        .create_claim("me/app", "main", &secondary)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("secondary rate limit"),
        "{error:#}"
    );
    let primary = claim_of("github-1");
    let error = gh
        .create_claim("busy/app", "main", &primary)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("API rate limit exceeded"),
        "{error:#}"
    );
}
