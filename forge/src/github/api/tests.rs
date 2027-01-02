use super::*;
use process::{Exit, Output};

fn argv(request: &Request) -> String {
    args(request, false).join(" ")
}

#[test]
fn writes_the_arguments_of_gh() {
    let plain = Request::get("repos/me/app");
    assert_eq!(argv(&plain), "api repos/me/app");
    let query = Request::get("search/issues").field("q", "a b");
    assert_eq!(argv(&query), "api -X GET search/issues -f q=a b");
    let list = vec!["me".to_owned(), "you".to_owned()];
    let post = Request::post("x").field("reviewers", list);
    assert_eq!(
        argv(&post),
        "api -X POST x -f reviewers[]=me -f reviewers[]=you"
    );
    assert_eq!(argv(&Request::delete("x")), "api -X DELETE x");
    let patch = Request::patch("x").field("base", "main");
    assert_eq!(argv(&patch), "api -X PATCH x -f base=main");
    let graphql = Request::graphql("query { x }").field("number", 7);
    let expected = "api -X POST graphql -f query=query { x } -F number=7";
    assert_eq!(argv(&graphql), expected);
    let mut cached = Request::get("x");
    cached.cached = true;
    assert_eq!(argv(&cached), "api --include x");
    cached.etag = Some("\"v1\"".into());
    assert_eq!(argv(&cached), "api --include x -H If-None-Match: \"v1\"");
}

#[test]
fn lets_gh_print_a_log_with_colours() {
    let log = Request::text("jobs/2/logs");
    assert_eq!(argv(&log), "api --allow-escape-sequences jobs/2/logs");
}

#[test]
fn tells_requests_apart_in_the_cache() {
    let one = Request::get("x").field("labels", "a");
    assert_ne!(one.key(), Request::get("x").field("labels", "b").key());
    assert_ne!(one.key(), Request::get("x").key());
}

fn ended(code: i32, stderr: &str) -> Output {
    Output {
        exit: Exit::Code(code),
        stderr: stderr.into(),
    }
}

fn status_of(request: &Request, output: &Output, stdout: &str) -> Option<u16> {
    let error = answer(request, output, stdout.into()).unwrap_err();
    refusal(&error).map(|r| r.status)
}

#[test]
fn reads_the_status_of_a_refused_call() {
    let plain = Request::get("x");
    for (stderr, status) in [
        ("gh: Not Found (HTTP 404)", Some(404)),
        ("gh: HTTP 502", Some(502)),
        (
            "gh: Not Found (HTTP 404)\nIt needs the \"repo\" scope.",
            Some(404),
        ),
        (
            "gh: Validation Failed\nReference does not exist (HTTP 422)",
            Some(422),
        ),
        (
            "gh: Not Found (HTTP 404)\nThis needs HTTP access.",
            Some(404),
        ),
        ("proxy: no HTTP 404 page", None),
        ("error connecting to api.github.com", None),
        ("", None),
    ] {
        assert_eq!(status_of(&plain, &ended(1, stderr), ""), status, "{stderr}");
    }
    let mut cached = Request::get("x");
    cached.cached = true;
    let head = "HTTP/2.0 403 Forbidden\r\n\r\n";
    assert_eq!(status_of(&cached, &ended(1, "gh: no"), head), Some(403));
    // Cut off after the headers: GitHub did not refuse it.
    let head = "HTTP/2.0 200 OK\r\n\r\n";
    assert_eq!(status_of(&cached, &ended(1, "gh: EOF"), head), None);
}

#[test]
fn no_connection_is_told_from_an_answer_and_a_crash() {
    let request = Request::get("x");
    let unreachable = |output: &Output| {
        let error = answer(&request, output, String::new()).unwrap_err();
        process::is_unreachable(&error)
    };
    for stderr in [
        "error connecting to api.github.com\ncheck your internet connection or https://githubstatus.com",
        "Get \"https://api.github.com/x\": proxyconnect tcp: dial tcp 127.0.0.1:1: connect: connection refused",
        "Get \"https://api.github.com/x\": dial tcp 140.82.121.6:443: i/o timeout",
        "Get \"https://api.github.com/x\": net/http: TLS handshake timeout",
    ] {
        assert!(unreachable(&ended(1, stderr)), "{stderr}");
    }
    let timed_out = Output {
        exit: Exit::TimedOut,
        stderr: String::new(),
    };
    let error = answer(&request, &timed_out, String::new()).unwrap_err();
    assert!(process::is_out_of_time(&error));
    assert!(!process::is_unreachable(&error));
    for stderr in [
        // GitHub answered, whatever words it used.
        "gh: upstream connection refused (HTTP 502)",
        "gh: Not Found (HTTP 404)",
        "gh: Could not resolve to a PullRequest with the number of 5.",
        "gh: Something went wrong\nconnection refused by a backend",
        "To get started with GitHub CLI, please run:  gh auth login",
        "",
    ] {
        assert!(!unreachable(&ended(1, stderr)), "{stderr}");
    }
}

/// The status is GitHub's, not a number in what was sent or said.
#[test]
fn only_a_404_or_410_answer_is_not_found() {
    let refused = |status, message: &str| {
        let message = message.to_owned();
        anyhow::Error::from(Refused { status, message })
    };
    assert!(is_not_found(
        &refused(404, "gone").context("cannot read it")
    ));
    assert!(is_not_found(&refused(410, "This issue was deleted")));
    assert!(!is_not_found(&refused(502, "after an HTTP 404")));
    assert!(!is_not_found(&anyhow::anyhow!("HTTP 404")));
    assert!(is_missing_ref(&refused(422, "Reference does not exist")));
    assert!(!is_missing_ref(&refused(404, "Not Found")));
}

#[test]
fn reads_the_etag_and_the_body() {
    let mut request = Request::get("x");
    request.cached = true;
    let stdout = "HTTP/2.0 200 OK\r\nEtag: \"v1\"\r\n\r\n{\"n\":1}\n";
    let expected = Answer::Fresh {
        etag: Some("\"v1\"".into()),
        body: "{\"n\":1}".into(),
    };
    let got = answer(&request, &ended(0, ""), stdout.into()).unwrap();
    assert_eq!(got, expected);
    let stdout = "HTTP/2.0 304 Not Modified\r\n\r\n";
    let got = answer(&request, &ended(1, "gh: HTTP 304"), stdout.into()).unwrap();
    assert_eq!(got, Answer::NotModified);
}

/// The reviewing account's `gh` signs in with its own token, read when it
/// calls, and says which variable is missing without a value.
#[test]
fn signs_in_with_the_reviewing_token() {
    let name = "AMARU_TEST_REVIEW_TOKEN";
    let cli = GhCli::new("gh".into()).signed_in_from(name.into());
    process::share_env(BTreeMap::new());
    let error = cli.env().unwrap_err().to_string();
    assert!(error.contains(name), "{error}");
    let token = "made-up-review-token";
    process::share_env(BTreeMap::from([(name.into(), token.into())]));
    let env = cli.env();
    process::share_env(BTreeMap::new());
    let env = env.unwrap();
    assert_eq!(
        (
            env["GH_TOKEN"].as_str(),
            env["GH_ENTERPRISE_TOKEN"].as_str()
        ),
        (token, token)
    );
    assert!(!format!("{cli:?}").contains(token));
    assert!(
        GhCli::new("gh".into()).env().unwrap().is_empty(),
        "the bot's own"
    );
}
