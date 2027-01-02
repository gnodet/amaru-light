use super::*;
use crate::testing::Fake;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

fn get(path: &str) -> Request<Body> {
    Request::get(path).body(Body::empty()).unwrap()
}

fn patch(path: &str, body: &str) -> Request<Body> {
    Request::patch(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(ACTION_HEADER, "1")
        .body(Body::from(body.to_owned()))
        .unwrap()
}

fn delete(path: &str) -> Request<Body> {
    Request::delete(path)
        .header(ACTION_HEADER, "1")
        .body(Body::empty())
        .unwrap()
}

fn post(path: &str, body: &str) -> Request<Body> {
    Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(ACTION_HEADER, "1")
        .body(Body::from(body.to_owned()))
        .unwrap()
}

#[tokio::test]
async fn claims_lists_and_acts_on_tickets() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (status, body) = call(&app, post("/api/tickets", r#"{"issue":"me/app#4"}"#)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["outcome"], "queued");
    assert_eq!(
        body["ticket"]["issue_url"],
        "https://github.com/me/app/issues/4"
    );
    let id = body["ticket"]["id"].as_i64().unwrap();
    let (_, body) = call(&app, post("/api/tickets", r#"{"issue":"me/app#4"}"#)).await;
    assert_eq!(body["outcome"], "exists");
    let (status, list) = call(&app, get("/api/tickets")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["state"], "QUEUED");
    let (_, events) = call(&app, get(&format!("/api/tickets/{id}/events"))).await;
    assert_eq!(events["events"][0]["kind"], "CLAIMED");
    assert_eq!(events["has_more"], false);
    let (status, body) = call(&app, post(&format!("/api/tickets/{id}/unblock"), "")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"].as_str().unwrap().contains("not blocked"));
    let (status, body) = call(&app, post(&format!("/api/tickets/{id}/cancel"), "")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "CANCELLED");
    let (status, _) = call(&app, get("/api/tickets/99")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// The ticket page links the branch where the daemon pushes: a babysit pushes
/// to the adopted pull request's own branch, on its own repository, not to
/// `amaru/adopt-N` on the project's fork, which does not exist.
#[tokio::test]
async fn links_the_branch_where_the_ticket_pushes() {
    let fake = Fake::with_project("", "fork: bot/app\n").await;
    fake.forge.add_pr(crate::forge::NewPullRequest {
        branch: "pr-100".into(),
        base: "main".into(),
        title: "Fix a bug".into(),
        body: "Details".into(),
    });
    let app = router(Arc::clone(&fake.svc), None);
    let babysit = r#"{"issue":"https://github.com/me/app/pull/100","adopt_mode":"babysit"}"#;
    let (status, body) = call(&app, post("/api/tickets", babysit)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["ticket"]["branch_url"],
        "https://github.com/me/app/tree/pr-100"
    );
    // An issue ticket's branch is still on the fork, under its own name.
    let ticket = fake.drive(fake.claim(4).await).await;
    let branch = ticket.branch.clone().unwrap();
    assert!(fake.repo_has("bot/app", &branch).await);
    let (_, body) = call(&app, get(&format!("/api/tickets/{}", ticket.id))).await;
    let link = format!("https://github.com/bot/app/tree/{branch}");
    assert_eq!(body["branch_url"], link.as_str());
}

#[tokio::test]
async fn keeps_guidance_for_the_agent() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let id = fake.claim(4).await.id;
    let guide = format!("/api/tickets/{id}/guide");
    let (status, _) = call(&app, post(&guide, r#"{"text":"  "}"#)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, body) = call(&app, post(&guide, r#"{"text":"use ring"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "QUEUED");
    let pending = fake.svc.store.pending_guidance(id).unwrap();
    assert_eq!(
        (pending[0].by.as_str(), pending[0].text.as_str()),
        ("web", "use ring")
    );
    let (status, _) = call(&app, post("/api/tickets/99/guide", r#"{"text":"x"}"#)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn starts_and_resolves_a_discussion() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let body = r#"{"repo":"me/app","title":"Explore caching","topic":"mind the TTLs"}"#;
    let (status, body) = call(&app, post("/api/discussions", body)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["outcome"], "queued");
    let ticket = &body["ticket"];
    assert_eq!(ticket["kind"], "discussion");
    assert_eq!(ticket["state"], "IMPLEMENTING");
    assert_eq!(ticket["reference"], "me/app ~ 1");
    // A discussion has no forge issue or pushed branch.
    assert_eq!(ticket["issue_url"], "");
    assert_eq!(ticket["pr_url"], Value::Null);
    assert_eq!(ticket["branch_url"], Value::Null);
    // It never waits for a workflow request on the page, and keeps the
    // default goal: its kind is its only marker.
    assert_eq!(ticket["answer_on_page"], false);
    assert_eq!(ticket["goal"], "implement");
    let id = ticket["id"].as_i64().unwrap();

    // A title is required.
    let (status, _) = call(
        &app,
        post("/api/discussions", r#"{"repo":"me/app","title":"  "}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Resolving marks it done.
    let (status, body) = call(&app, post(&format!("/api/tickets/{id}/resolve"), "")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "DONE");

    // An implementation ticket cannot be resolved this way.
    let issue = fake.claim(4).await.id;
    let (status, body) = call(&app, post(&format!("/api/tickets/{issue}/resolve"), "")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"].as_str().unwrap().contains("not a discussion"));
}

/// The Discussions page lists tickets filtered by kind=discussion; the query
/// must accept that kind and return the discussion (whose goal is the default
/// `implement`), so the page is not empty.
#[tokio::test]
async fn lists_discussions_by_kind() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let body = r#"{"repo":"me/app","title":"Explore caching","topic":"mind the TTLs"}"#;
    let (status, _) = call(&app, post("/api/discussions", body)).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, list) = call(&app, get("/api/tickets?kind=discussion")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["kind"], "discussion");
}

#[tokio::test]
async fn chooses_agents_for_tickets_and_projects() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, info) = call(&app, get("/api/info")).await;
    assert_eq!(info["agent_names"], json!(["claude", "other"]));
    assert_eq!(info["projects"][0]["agent"], "profile:claude");
    let claim = r#"{"issue":"me/app#4","agent":"other"}"#;
    let (status, body) = call(&app, post("/api/tickets", claim)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["ticket"]["agent"], "other");
    let id = body["ticket"]["id"].as_i64().unwrap();
    let path = format!("/api/tickets/{id}/agent");
    let (status, body) = call(&app, post(&path, r#"{"agent":"claude"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["agent"], "claude");
    let (status, body) = call(&app, post(&path, r#"{"agent":"nope"}"#)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"].as_str().unwrap().contains("claude, other"));
    let (status, _) = call(&app, post("/api/tickets/99/agent", r#"{"agent":"claude"}"#)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let default = r#"{"repo":"me/app","agent":"other"}"#;
    let (status, body) = call(&app, post("/api/projects/agent", default)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["agent"], "other");
    assert_eq!(body["project"]["agent"], "other");
    assert_eq!(body["project"]["configured_agent"], "profile:claude");
    let (_, body) = call(&app, post("/api/projects/agent", r#"{"repo":"me/app"}"#)).await;
    assert_eq!(body["agent"], "profile:claude");
}

/// The payload of the most recent EFFORT_ASSESSED event for a ticket.
fn last_effort(fake: &Fake, id: i64) -> Value {
    fake.svc
        .store
        .events(id, 0)
        .unwrap()
        .into_iter()
        .rev()
        .find(|e| e.kind == "EFFORT_ASSESSED")
        .unwrap()
        .payload
}

#[tokio::test]
async fn sets_the_effort_from_claim_and_endpoint() {
    use crate::{settings::Level, ticket::EffortSource};
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let effort = |id| fake.svc.store.get(id).unwrap().unwrap().effort.unwrap();
    // Claiming with an effort level stores it as the person's choice.
    let claim = r#"{"issue":"me/app#4","effort":"max"}"#;
    let (status, body) = call(&app, post("/api/tickets", claim)).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = body["ticket"]["id"].as_i64().unwrap();
    assert_eq!(effort(id).source, EffortSource::User);
    // The endpoint changes it while queued, tagged "endpoint", not "claim".
    let (status, _) = call(
        &app,
        post(&format!("/api/tickets/{id}/effort"), r#"{"level":"lite"}"#),
    )
    .await;
    assert_eq!((status, effort(id).level), (StatusCode::OK, Level::Lite));
    assert_eq!(last_effort(&fake, id)["phase"], "endpoint");
}

#[tokio::test]
async fn refuses_the_effort_endpoint_after_implementation() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let mut ticket = fake.claim(4).await;
    ticket.state = crate::ticket::State::Implementing;
    fake.svc.store.save(&mut ticket).unwrap();
    let path = format!("/api/tickets/{}/effort", ticket.id);
    let (status, body) = call(&app, post(&path, r#"{"level":"max"}"#)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("can no longer change")
    );
    // An unknown ticket is a 404.
    let (status, _) = call(&app, post("/api/tickets/99/effort", r#"{"level":"max"}"#)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_plan_choice_is_set_kept_or_cleared() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let plan = |id| {
        fake.svc
            .store
            .get(id)
            .unwrap()
            .unwrap()
            .effort
            .unwrap()
            .plan_needed
    };
    let (_, body) = call(&app, post("/api/tickets", r#"{"issue":"me/app#4"}"#)).await;
    let id = body["ticket"]["id"].as_i64().unwrap();
    let path = format!("/api/tickets/{id}/effort");
    // An explicit choice is stored; a later call without one keeps it.
    call(&app, post(&path, r#"{"plan":true}"#)).await;
    assert_eq!(plan(id), Some(true));
    call(&app, post(&path, r#"{"level":"balanced"}"#)).await;
    assert_eq!(plan(id), Some(true));
    // An explicit null clears it back to automatic.
    call(&app, post(&path, r#"{"plan":null}"#)).await;
    assert_eq!(plan(id), None);
}

fn git_in(cwd: &std::path::Path, args: &[&str]) {
    std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
}

/// A git worktree (what a real worktree is) holding an untracked plan, as the
/// plan phase would have written it.
fn plan_worktree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git_in(dir.path(), &["init", "-q"]);
    std::fs::create_dir_all(dir.path().join(".amaru")).unwrap();
    std::fs::write(
        dir.path().join(crate::lifecycle::PLAN_FILE),
        "## Scope\nDo the thing\n",
    )
    .unwrap();
    dir
}

fn set_worktree(fake: &Fake, id: i64, worktree: &std::path::Path) {
    let mut ticket = fake.svc.store.get(id).unwrap().unwrap();
    ticket.worktree = Some(worktree.to_path_buf());
    fake.svc.store.save(&mut ticket).unwrap();
}

#[tokio::test]
async fn reads_the_plan_from_the_worktree() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, body) = call(&app, post("/api/tickets", r#"{"issue":"me/app#4"}"#)).await;
    let id = body["ticket"]["id"].as_i64().unwrap();
    let path = format!("/api/tickets/{id}/plan");
    // With no worktree the plan is null, not an error.
    let (status, body) = call(&app, get(&path)).await;
    assert_eq!(
        (status, body["plan"].clone()),
        (StatusCode::OK, Value::Null)
    );
    // A worktree that holds an untracked plan reads it back.
    let dir = plan_worktree();
    set_worktree(&fake, id, dir.path());
    let (status, body) = call(&app, get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["plan"].as_str().unwrap().contains("Scope"));
    // An unknown ticket is a 404.
    let (status, _) = call(&app, get("/api/tickets/99/plan")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn hides_a_plan_the_branch_tracks() {
    // A plan the branch tracks is someone else's file (an adopted or reviewed
    // pull request), not the plan Amaru wrote: the endpoint hides it.
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, body) = call(&app, post("/api/tickets", r#"{"issue":"me/app#4"}"#)).await;
    let id = body["ticket"]["id"].as_i64().unwrap();
    let dir = plan_worktree();
    git_in(dir.path(), &["add", ".amaru/plan.md"]);
    set_worktree(&fake, id, dir.path());
    let (status, body) = call(&app, get(&format!("/api/tickets/{id}/plan"))).await;
    assert_eq!(
        (status, body["plan"].clone()),
        (StatusCode::OK, Value::Null)
    );
}

#[tokio::test]
async fn a_swept_worktree_reads_as_no_plan() {
    // A cancelled ticket keeps its worktree field after the sweep deleted the
    // directory: the endpoint answers null, not an error.
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, body) = call(&app, post("/api/tickets", r#"{"issue":"me/app#4"}"#)).await;
    let id = body["ticket"]["id"].as_i64().unwrap();
    let dir = plan_worktree();
    set_worktree(&fake, id, dir.path());
    // The directory is gone, but the ticket still names it.
    dir.close().unwrap();
    let (status, body) = call(&app, get(&format!("/api/tickets/{id}/plan"))).await;
    assert_eq!(
        (status, body["plan"].clone()),
        (StatusCode::OK, Value::Null)
    );
}

/// The plan of a ticket on a host is in the host's worktree, read through
/// the ticket's site, never at the same path on the daemon's machine. A host
/// that is not there has no plan to show: null, not an error.
#[tokio::test]
async fn a_plan_on_an_absent_host_reads_as_no_plan() {
    let fake = Fake::new("").await;
    let mut svc = (*fake.svc).clone();
    svc.hub = Some(crate::host::Hub::new());
    let app = router(Arc::new(svc), None);
    let (_, body) = call(&app, post("/api/tickets", r#"{"issue":"me/app#4"}"#)).await;
    let id = body["ticket"]["id"].as_i64().unwrap();
    // A plan at the same path here, which the endpoint must not show.
    let dir = plan_worktree();
    let mut ticket = fake.svc.store.get(id).unwrap().unwrap();
    ticket.worktree = Some(dir.path().to_path_buf());
    ticket.set_host(Some("mac"));
    fake.svc.store.save(&mut ticket).unwrap();
    let (status, body) = call(&app, get(&format!("/api/tickets/{id}/plan"))).await;
    assert_eq!(
        (status, body["plan"].clone()),
        (StatusCode::OK, Value::Null)
    );
}

#[tokio::test]
async fn shows_the_settings_files_without_secrets() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, info) = call(&app, get("/api/info")).await;
    let project = &info["projects"][0];
    assert_eq!(project["self_review"], "off");
    assert_eq!(project["jira_token_set"], false);
    assert_eq!(project["settings"]["branch_prefix"], "amaru/");
    assert_eq!(project["settings"]["step_timeout"], "45m");
    assert_eq!(project["settings"]["workspace"]["keep_blocked"], "7d");
    assert_eq!(project["settings"]["review"]["self"], "off");
    let daemon = &info["daemon"];
    assert_eq!(daemon["poll_interval"], "1s");
    assert_eq!(
        daemon["agents"]["other"]["env_names"],
        json!(["FAKE_AGENT", "GH_TOKEN"])
    );
    assert_eq!(daemon["guard"]["on_error"], "block");
    // The value of an agent's environment variable never leaves the daemon.
    let text = info.to_string();
    assert!(text.contains("FAKE_AGENT"));
    assert!(!text.contains("\"FAKE_AGENT\":"));
    // Agent options name the runtime "other" too; the settings must not.
    assert!(!daemon.to_string().contains(":\"other\"}"));
}

#[tokio::test]
async fn reports_settings_and_serves_the_page() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (status, info) = call(&app, get("/api/info")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["projects"][0]["repo"], "me/app");
    assert_eq!(info["projects"][0]["waiting_for_sign_in"], json!([]));
    assert_eq!(info["projects"][0]["analyze_label"], json!(null));
    assert_eq!(info["projects"][0]["tickets_from"], json!(null));
    fake.svc.sign_ins.record(
        "profile:claude",
        "default:claude",
        crate::login::Readiness {
            ready: false,
            detail: "Not logged in".into(),
            checked_at: String::new(),
            cloud_fingerprint: None,
        },
    );
    let (_, info) = call(&app, get("/api/info")).await;
    assert_eq!(
        info["projects"][0]["waiting_for_sign_in"],
        json!(["profile:claude"])
    );
    assert_eq!(info["agents"]["profile:claude"]["ready"], false);
    assert_places_name_the_local_machine(&info);
    let response = app.clone().oneshot(get("/")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let policy = response.headers().get(header::CONTENT_SECURITY_POLICY);
    assert!(policy.is_some());
}

/// The places say WHERE the agent is signed out, which a single flag
/// cannot: without a hub there is one, the daemon's own machine.
fn assert_places_name_the_local_machine(info: &serde_json::Value) {
    let places = &info["projects"][0]["agent_places"]["profile:claude"];
    assert_eq!(places[0]["name"], "local");
    assert_eq!(places[0]["ready"], false);
    assert_eq!(places[0]["detail"], "Not logged in");
    assert_eq!(places.as_array().unwrap().len(), 1, "no hub, no host");
}

#[tokio::test]
async fn refuses_changes_without_the_action_header() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let request = Request::post("/api/tickets")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"issue":"me/app#4"}"#))
        .unwrap();
    let (status, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(fake.svc.store.recent(10).unwrap().is_empty());
}

#[tokio::test]
async fn requires_the_token_when_one_is_set() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), Some("s3cret".into()));
    let (status, _) = call(&app, get("/api/tickets")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(&app, get("/api/health")).await;
    assert_eq!(status, StatusCode::OK);
    let wrong = Request::get("/api/tickets")
        .header(header::AUTHORIZATION, "Bearer s3cres")
        .body(Body::empty())
        .unwrap();
    assert_eq!(call(&app, wrong).await.0, StatusCode::UNAUTHORIZED);
    let right = Request::get("/api/tickets")
        .header(header::AUTHORIZATION, "Bearer s3cret")
        .body(Body::empty())
        .unwrap();
    assert_eq!(call(&app, right).await.0, StatusCode::OK);
    assert_eq!(call(&app, get("/")).await.0, StatusCode::OK);
}

#[test]
fn compares_tokens_fully() {
    assert!(same(b"abc", b"abc"));
    assert!(!same(b"abc", b"abd"));
    assert!(!same(b"abc", b"abcd"));
}

#[tokio::test]
async fn lists_runtimes_apart_from_their_sign_in() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (status, list) = call(&app, get("/api/runtimes")).await;
    assert_eq!(status, StatusCode::OK);
    let claude = &list["configured"][0];
    assert_eq!(claude["name"], "claude");
    assert_eq!(claude["provider"], "Anthropic");
    assert_eq!(claude["installed"], true);
    assert!(claude["path"].is_string());
    assert!(claude.get("login_command").is_none());
    assert_eq!(claude["used_by"]["projects"], json!(["me/app"]));
    let command = claude["install_command"].as_str().unwrap();
    assert!(command.starts_with("npm install --global"));
    assert!(command.ends_with("@anthropic-ai/claude-code"));
    assert!(
        claude["uninstall_command"]
            .as_str()
            .unwrap()
            .starts_with("npm uninstall --global")
    );
    assert!(claude["install"].is_null());
}

#[tokio::test]
async fn discovers_known_runtimes_and_reports_missing_ones() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, list) = call(&app, get("/api/runtimes")).await;
    // Codex, Bob, OpenCode, omp, Kimi and Grok are known but have no runtime.
    let available = list["available"].as_array().unwrap();
    let names: Vec<_> = available.iter().map(|a| &a["name"]).collect();
    assert_eq!(names, ["codex", "bob", "opencode", "omp", "kimi", "grok"]);
    let (status, _) = call(&app, get("/api/runtimes/nope")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, get("/api/runtimes/claude/install")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, post("/api/runtimes/claude/install/cancel", "")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn lists_omp_as_an_available_cli_installed_with_bun() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, list) = call(&app, get("/api/runtimes")).await;
    let omp = &list["available"].as_array().unwrap()[3];
    assert_eq!(omp["name"], "omp");
    assert_eq!(omp["provider"], "oh-my-pi");
    assert_eq!(omp["package"], "@oh-my-pi/pi-coding-agent");
    assert!(
        omp["install_command"]
            .as_str()
            .unwrap()
            .ends_with("&& bun install --global @oh-my-pi/pi-coding-agent'")
    );
}

#[tokio::test]
async fn lists_kimi_as_an_available_cli_with_its_makers_package() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, list) = call(&app, get("/api/runtimes")).await;
    let kimi = &list["available"].as_array().unwrap()[4];
    assert_eq!(kimi["name"], "kimi");
    assert_eq!(kimi["provider"], "Moonshot AI");
    // `kimi-code` on npm is another program that installs a `kimi` too.
    assert_eq!(kimi["package"], "@moonshot-ai/kimi-code");
    let install = kimi["install_command"].as_str().unwrap();
    assert!(install.starts_with("npm install --global"), "{install}");
    assert!(install.ends_with("@moonshot-ai/kimi-code"), "{install}");
}

#[tokio::test]
async fn lists_grok_as_an_available_cli_with_an_install_button() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, list) = call(&app, get("/api/runtimes")).await;
    let grok = &list["available"].as_array().unwrap()[5];
    assert_eq!(grok["name"], "grok");
    assert_eq!(grok["provider"], "SpaceXSI");
    assert_eq!(grok["package"], "");
    let install = grok["install_command"].as_str().unwrap();
    assert!(install.contains("x.ai/cli/unified/install.sh"));
    assert!(grok["uninstall_command"].is_string());
}

#[tokio::test]
async fn installs_a_known_cli_the_daemon_file_does_not_define() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, list) = call(&app, get("/api/runtimes")).await;
    let available = list["available"].as_array().unwrap();
    let codex = &available[0];
    assert_eq!(codex["name"], "codex");
    assert!(
        codex["install_command"]
            .as_str()
            .unwrap()
            .ends_with("@openai/codex")
    );
    assert!(codex["uninstall_command"].is_string());
    assert!(codex["config"].get("model").is_none());
    let (status, _) = call(&app, get("/api/runtimes/codex/install")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no install started yet");
    let (status, _) = call(&app, get("/api/runtimes/codex")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "not a runtime agents run on");
    let (status, _) = call(&app, get("/api/runtimes/nope/install")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn refuses_to_uninstall_a_runtime_tickets_need() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let id = fake.claim(4).await.id;
    let (status, body) = call(&app, post("/api/runtimes/claude/uninstall", "")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains(&format!("#{id}")));
}

/// Post `body` to `path` and return the status and the answer.
async fn send(app: &Router, path: &str, body: &str) -> (StatusCode, Value) {
    call(app, post(path, body)).await
}

#[tokio::test]
async fn lists_a_default_account_per_runtime() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (status, list) = call(&app, get("/api/accounts")).await;
    assert_eq!(status, StatusCode::OK);
    let first = &list[0];
    assert_eq!(
        (first["id"].as_str(), first["builtin"].as_bool()),
        (Some("default:claude"), Some(true))
    );
    let line = |key: &str| first[key].as_str().unwrap().to_owned();
    assert!(line("login_command").ends_with(" auth login"));
    assert!(line("logout_command").ends_with(" auth logout"));
    let (status, _) = call(
        &app,
        patch("/api/accounts/default:claude", r#"{"name":"x"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let blank = r#"{"name":" ","driver":"claude"}"#;
    let (status, _) = send(&app, "/api/accounts", blank).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = call(&app, get("/api/accounts/nope")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn adds_renames_and_deletes_accounts() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (status, work) = send(
        &app,
        "/api/accounts",
        r#"{"name":"Claude Work","driver":"claude"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(work["id"], "claude-work");
    assert_eq!(work["variable"], "CLAUDE_CONFIG_DIR");
    assert_eq!(work["method"], "browser");
    let (_, second) = send(
        &app,
        "/api/accounts",
        r#"{"name":"Claude Personal","driver":"claude"}"#,
    )
    .await;
    assert_eq!(second["id"], "claude-personal");
    let rename = patch("/api/accounts/claude-work", r#"{"name":"Claude Job"}"#);
    let (status, body) = call(&app, rename).await;
    assert_eq!(
        (status, body["name"].as_str()),
        (StatusCode::OK, Some("Claude Job"))
    );
    let (status, _) = call(&app, delete("/api/accounts/claude-personal")).await;
    assert_eq!(status, StatusCode::OK);
    let (_, list) = call(&app, get("/api/accounts")).await;
    assert_eq!(list.as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn limits_an_account_to_projects() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let body = r#"{"name":"Claude Work","driver":"claude","projects":["ME/APP"]}"#;
    let (status, work) = send(&app, "/api/accounts", body).await;
    assert_eq!(
        (status, &work["projects"]),
        (StatusCode::OK, &json!(["me/app"]))
    );
    let unknown = r#"{"name":"X","driver":"claude","projects":["no/such"]}"#;
    assert_eq!(
        send(&app, "/api/accounts", unknown).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let open = put(
        "/api/accounts/default:claude/projects",
        r#"{"projects":[]}"#,
    );
    let (status, builtin) = call(&app, open).await;
    assert_eq!((status, &builtin["projects"]), (StatusCode::OK, &json!([])));
    let (_, info) = call(&app, get("/api/info")).await;
    let claude = info["agent_options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["key"] == "claude")
        .unwrap()
        .clone();
    assert_eq!(claude["projects"], json!([]));
    assert_eq!(info["projects"][0]["own_accounts_only"], false);
}

#[tokio::test]
async fn refuses_to_take_an_account_from_a_project_that_needs_it() {
    let fake = Fake::with_project("", "own_accounts_only: true\n").await;
    let app = router(Arc::clone(&fake.svc), None);
    let work = r#"{"name":"Work","driver":"claude","projects":["me/app"]}"#;
    send(&app, "/api/accounts", work).await;
    let profile = r#"{"name":"Eng","role":"code-reviewer","runtime":"claude","account":"work"}"#;
    send(&app, "/api/profiles", profile).await;
    // The runtime's own sign-in is open to any project: refused here.
    let claude = r#"{"repo":"me/app","agent":"claude"}"#;
    assert_eq!(
        send(&app, "/api/projects/agent", claude).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let eng = r#"{"repo":"me/app","agent":"profile:eng"}"#;
    assert_eq!(
        send(&app, "/api/projects/agent", eng).await.0,
        StatusCode::OK
    );
    // Opening it to any project would take it from me/app, whose fallback
    // agent signs in with it.
    let (status, body) = call(
        &app,
        put("/api/accounts/work/projects", r#"{"projects":[]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body.to_string().contains("me/app (fallback agent)"),
        "{body}"
    );
}

#[tokio::test]
async fn keeps_a_removed_project_in_an_accounts_list_until_taken_out() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    send(
        &app,
        "/api/accounts",
        r#"{"name":"Work","driver":"claude"}"#,
    )
    .await;
    // gone/app was a project once: its place in the list stays.
    fake.store_project("gone/app");
    let gone = vec!["gone/app".to_owned(), "me/app".to_owned()];
    fake.svc.store.set_account_projects("work", &gone).unwrap();
    assert!(fake.svc.store.delete_project("gone/app").unwrap());
    let both = r#"{"projects":["gone/app","me/app"]}"#;
    let (status, body) = call(&app, put("/api/accounts/work/projects", both)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["projects"], json!(["gone/app", "me/app"]));
    // A project that is neither configured nor in the list is still refused.
    let unknown = r#"{"projects":["no/such"]}"#;
    let (status, _) = call(&app, put("/api/accounts/work/projects", unknown)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let mine = r#"{"projects":["me/app"]}"#;
    let (_, body) = call(&app, put("/api/accounts/work/projects", mine)).await;
    assert_eq!(body["projects"], json!(["me/app"]));
}

#[tokio::test]
async fn refuses_to_take_an_account_from_a_projects_fallback_agent_when_another_is_chosen() {
    let fake = Fake::with_project("", "").await;
    let app = router(Arc::clone(&fake.svc), None);
    send(
        &app,
        "/api/runtimes",
        r#"{"name":"codex","driver":"codex"}"#,
    )
    .await;
    let web = r#"{"repo":"me/web","agent":"codex","intake":{"labels":["amaru"]}}"#;
    assert_eq!(send(&app, "/api/projects", web).await.0, StatusCode::OK);
    let codex = r#"{"repo":"me/app","agent":"codex"}"#;
    assert_eq!(
        send(&app, "/api/projects/agent", codex).await.0,
        StatusCode::OK
    );
    // me/app's tickets get codex, but its fallback agent is still claude,
    // which older sessions use and every save of me/app checks.
    let (status, body) = call(
        &app,
        put(
            "/api/accounts/default:claude/projects",
            r#"{"projects":["me/web"]}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.to_string().contains("me/app (fallback agent)"),
        "{body}"
    );
}

#[tokio::test]
async fn a_reviewer_that_never_reviews_does_not_need_its_account() {
    let project = "own_accounts_only: true\nreview:\n  reviewer_agent: profile:eng\n";
    let fake = Fake::with_project("", project).await;
    let app = router(Arc::clone(&fake.svc), None);
    let work = r#"{"name":"Work","driver":"claude","projects":["me/app"]}"#;
    send(&app, "/api/accounts", work).await;
    let profile = r#"{"name":"Eng","role":"code-reviewer","runtime":"claude","account":"work"}"#;
    send(&app, "/api/profiles", profile).await;
    // Self review is off: the reviewer agent never runs, so opening the
    // account takes nothing from me/app.
    let (status, body) = call(
        &app,
        put("/api/accounts/work/projects", r#"{"projects":[]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn a_profile_used_as_an_independent_reviewer_cannot_be_deleted() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let profile = r#"{"name":"Eng","role":"code-reviewer","runtime":"claude"}"#;
    send(&app, "/api/profiles", profile).await;
    let project = json!({"repo": "me/app", "agent": "claude", "intake": {"labels": ["amaru"]},
        "review": {"self": "other_agent", "reviewer_agent": "profile:eng"}});
    let (status, body) = call(&app, put("/api/projects/me/app", &project.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(&app, delete("/api/profiles/eng")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("me/app (reviewer)"), "{body}");
}

#[tokio::test]
async fn a_reviewer_stays_in_use_while_the_project_does_not_review() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let profile = r#"{"name":"Eng","role":"code-reviewer","runtime":"claude"}"#;
    send(&app, "/api/profiles", profile).await;
    let project = json!({"repo": "me/app", "agent": "claude", "intake": {"labels": ["amaru"]},
        "review": {"self": "off", "reviewer_agent": "profile:eng"}});
    let (status, body) = call(&app, put("/api/projects/me/app", &project.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(&app, delete("/api/profiles/eng")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let used = "me/app (reviewer in its settings)";
    assert!(body.to_string().contains(used), "{body}");
}

#[tokio::test]
async fn refuses_to_claim_with_an_agent_the_project_refuses() {
    let fake = Fake::with_project("", "own_accounts_only: true\n").await;
    let app = router(Arc::clone(&fake.svc), None);
    let claim = r#"{"issue":"me/app#4","agent":"claude"}"#;
    let (status, body) = call(&app, post("/api/tickets", claim)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("open to any project"),
        "{body}"
    );
    let (_, list) = call(&app, get("/api/tickets")).await;
    assert_eq!(list.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn refuses_to_delete_an_account_a_running_session_uses() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    send(
        &app,
        "/api/accounts",
        r#"{"name":"Work","driver":"claude"}"#,
    )
    .await;
    let mut ticket = fake.claim(4).await;
    ticket.session_pin = Some(Box::new(crate::ticket::SessionPin {
        runtime: "claude".into(),
        account: Some("work".into()),
        ..Default::default()
    }));
    fake.svc.store.save(&mut ticket).unwrap();
    let (status, body) = call(&app, delete("/api/accounts/work")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains(&format!("#{}", ticket.id))
    );
    ticket.state = crate::ticket::State::Cancelled;
    fake.svc.store.save(&mut ticket).unwrap();
    let (status, _) = call(&app, delete("/api/accounts/work")).await;
    assert_eq!(status, StatusCode::OK);
}

/// Start the sign-in of `claude`'s own account, and how it ended.
async fn sign_in(app: &Router) -> String {
    let path = "/api/accounts/default:claude/login";
    let (status, body) = call(app, post(path, "{}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut view = body;
    for _ in 0..200 {
        if view["running"] == false {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        view = call(app, get(path)).await.1;
    }
    view["exit"].as_str().unwrap_or("still running").to_owned()
}

/// The status command says "signed in" all along, and there is no fingerprint.
#[tokio::test]
async fn a_finished_sign_in_clears_the_rejections_of_its_login() {
    let mut fake = Fake::new("").await;
    let mut settings = (*fake.svc.settings).clone();
    // The scripted agent has no sign-in. Its status command ends well too, and
    // fails while it is signed out.
    let agent = settings.daemon.agents.get_mut("claude").unwrap();
    agent.login = Some(vec!["auth".into(), "status".into()]);
    crate::testing::off_the_cloud(agent);
    Arc::get_mut(&mut fake.svc).unwrap().settings = Arc::new(settings);
    let app = router(Arc::clone(&fake.svc), None);
    let resolved = fake.svc.resolve("claude").unwrap();
    let (login, sign_ins) = (resolved.login(), &fake.svc.sign_ins);
    let found = crate::login::readiness(&resolved.settings).await;
    assert!(found.ready && found.cloud_fingerprint.is_none());
    sign_ins.reject("claude", &login, "invalid_grant".into(), None);

    let flag = fake.dir.path().join("agent/signed-out");
    std::fs::write(&flag, "").unwrap();
    assert_eq!(sign_in(&app).await, "failed with exit code 1");
    std::fs::remove_file(flag).unwrap();
    sign_ins.record("claude", &login, found.clone());
    assert!(!sign_ins.ready("claude"), "nobody signed in");

    assert_eq!(sign_in(&app).await, "finished");
    sign_ins.record("claude", &login, found);
    assert!(sign_ins.ready("claude"));
}

#[tokio::test]
async fn signs_each_account_in_its_own_directory() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    call(
        &app,
        post("/api/accounts", r#"{"name":"Work","driver":"claude"}"#),
    )
    .await;
    let (status, body) = call(&app, get("/api/accounts/work/status")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["signed_in"], true);
    let dir = fake.svc.settings.state_dir().join("accounts/work");
    assert!(dir.is_dir());
    let (status, _) = call(&app, get("/api/accounts/work/login")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = call(&app, post("/api/accounts/work/login", r#"{"key":"sk-1"}"#)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!body.to_string().contains("sk-1"));
    let (status, _) = call(&app, post("/api/accounts/work/login/cancel", "")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = call(&app, delete("/api/accounts/work")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!dir.exists());
}

#[tokio::test]
async fn new_routes_need_the_token_and_the_action_header() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), Some("secret".into()));
    for path in [
        "/api/runtimes",
        "/api/accounts",
        "/api/roles",
        "/api/resources",
        "/api/profiles",
    ] {
        let (status, _) = call(&app, get(path)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }
    let open = router(Arc::clone(&fake.svc), None);
    let bare = Request::post("/api/accounts")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"name":"x","driver":"claude"}"#))
        .unwrap();
    let (status, _) = call(&open, bare).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// The size request for a path, its bytes percent-encoded.
fn size_of(path: &str) -> String {
    let encoded: String = path
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("/api/worktrees/size?path={encoded}")
}

#[tokio::test]
async fn measures_the_worktrees_listed_one_by_one() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let ticket = fake.drive(fake.claim(1).await).await;
    let worktree = ticket.worktree.clone().unwrap();
    std::fs::write(worktree.join("big"), vec![0u8; 4096]).unwrap();
    let (_, body) = call(&app, get("/api/worktrees")).await;
    assert!(body["worktrees"][0].get("bytes").is_none());
    // Without hosts, every worktree is the daemon's and no host is listed.
    assert_eq!(body["worktrees"][0]["host"], Value::Null);
    assert_eq!(body["hosts"], json!([]));
    let path = body["worktrees"][0]["path"].as_str().unwrap().to_owned();
    let (status, body) = call(&app, get(&size_of(&path))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["bytes"].as_u64().unwrap() >= 4096);
    // Only the worktrees listed are measured, not any directory.
    let elsewhere = worktree.parent().unwrap().to_string_lossy().into_owned();
    let (status, _) = call(&app, get(&size_of(&elsewhere))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // A part that cannot be read fails the measure: no partial size.
    use std::os::unix::fs::PermissionsExt;
    let locked = worktree.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let (status, body) = call(&app, get(&size_of(&path))).await;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(body.get("bytes").is_none());
}

#[tokio::test]
async fn lists_and_cleans_worktrees() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let mut ticket = fake.drive(fake.claim(1).await).await;
    let worktree = ticket.worktree.clone().unwrap();
    std::fs::write(worktree.join("big"), vec![0u8; 4096]).unwrap();
    let (status, body) = call(&app, get("/api/worktrees")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["worktrees"][0]["usage"], "active");
    assert_eq!(body["worktrees"][0]["ticket"], ticket.id);
    assert_eq!(body["worktrees"][0]["reference"], "me/app#1");

    ticket.state = crate::ticket::State::Blocked;
    fake.svc.store.save(&mut ticket).unwrap();
    let (_, body) = call(&app, get("/api/worktrees")).await;
    assert_eq!(body["worktrees"][0]["usage"], "blocked");
    let (status, body) = call(&app, post("/api/worktrees/clean", "{}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["deleted"].as_array().unwrap().len(), 0);
    assert!(worktree.exists());

    let (status, body) = call(&app, post("/api/worktrees/clean", r#"{"blocked":true}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["deleted"].as_array().unwrap().len(), 1);
    assert!(body["freed_bytes"].as_u64().unwrap() >= 4096);
    assert_eq!(body["unknown_sizes"], 0);
    assert!(!worktree.exists());
    let (_, body) = call(&app, get("/api/worktrees")).await;
    assert_eq!(body["worktrees"].as_array().unwrap().len(), 0);
    // Changes need the action header.
    let bare = Request::post("/api/worktrees/clean")
        .body(Body::empty())
        .unwrap();
    assert_eq!(call(&app, bare).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_dry_run_clean_deletes_nothing() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let mut ticket = fake.drive(fake.claim(1).await).await;
    let worktree = ticket.worktree.clone().unwrap();
    ticket.state = crate::ticket::State::Cancelled;
    fake.svc.store.save(&mut ticket).unwrap();
    let dry = r#"{"dry_run":true}"#;
    let (status, body) = call(&app, post("/api/worktrees/clean", dry)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["deleted"].as_array().unwrap().len(), 1);
    assert_eq!(body["dry_run"], true);
    assert!(worktree.exists());
}

#[tokio::test]
async fn frees_the_build_output_of_reviewed_worktrees() {
    let extra = "workspace:\n  clean: {run: \"rm -rf target\"}\n";
    let fake = Fake::with_project("", extra).await;
    let app = router(Arc::clone(&fake.svc), None);
    let ticket = fake.drive(fake.claim(1).await).await;
    assert_eq!(ticket.state, crate::ticket::State::AwaitingReview);
    let worktree = ticket.worktree.clone().unwrap();
    std::fs::create_dir_all(worktree.join("target")).unwrap();
    std::fs::write(worktree.join("target/big"), vec![0u8; 8192]).unwrap();
    let (_, body) = call(&app, get("/api/worktrees")).await;
    assert_eq!(body["worktrees"][0]["build"]["cleanable"], true);
    assert_eq!(body["worktrees"][0]["build"]["freed"], false);
    assert_eq!(body["worktrees"][0]["build"]["cleaned_at"], Value::Null);

    let dry = r#"{"build":true,"dry_run":true}"#;
    let (status, body) = call(&app, post("/api/worktrees/clean", dry)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["freed"].as_array().unwrap().len(), 1);
    assert!(worktree.join("target/big").exists());

    // `clean.after` is an hour, but a request does not wait for it.
    let (status, body) = call(&app, post("/api/worktrees/clean", r#"{"build":true}"#)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["freed"][0]["ticket"], ticket.id);
    assert_eq!(body["failed"].as_array().unwrap().len(), 0);
    assert!(body["freed_bytes"].as_u64().unwrap() >= 8192);
    assert!(worktree.exists() && !worktree.join("target").exists());
    let (_, body) = call(&app, get("/api/worktrees")).await;
    assert_eq!(body["worktrees"][0]["build"]["cleanable"], false);
    assert!(body["worktrees"][0]["build"]["cleaned_at"].is_string());
}

/// A freed worktree shows as freed only while nothing happened on its ticket.
#[tokio::test]
async fn shows_the_build_output_freed_only_until_the_ticket_moves() {
    let extra = "workspace:\n  clean: {run: \"rm -rf target\"}\n";
    let fake = Fake::with_project("", extra).await;
    let app = router(Arc::clone(&fake.svc), None);
    let ticket = fake.drive(fake.claim(1).await).await;
    let (status, body) = call(&app, post("/api/worktrees/clean", r#"{"build":true}"#)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = call(&app, get("/api/worktrees")).await;
    assert_eq!(body["worktrees"][0]["build"]["freed"], true);

    // Waiting for a slot builds nothing: still freed.
    let waiting = json!({ "state": "CHECKING", "position": 1 });
    let kind = crate::scheduler::WAITING_FOR_SLOT;
    fake.svc.store.event(ticket.id, kind, &waiting).unwrap();
    let (_, body) = call(&app, get("/api/worktrees")).await;
    assert_eq!(body["worktrees"][0]["build"]["freed"], true);

    // Something happens on the ticket: it may have built again.
    let guidance = json!({ "text": "rebuild" });
    fake.svc
        .store
        .event(ticket.id, "GUIDANCE", &guidance)
        .unwrap();
    let (_, body) = call(&app, get("/api/worktrees")).await;
    assert_eq!(body["worktrees"][0]["build"]["freed"], false);
    assert_eq!(body["worktrees"][0]["build"]["cleanable"], true);
    assert!(body["worktrees"][0]["build"]["cleaned_at"].is_string());
}

#[tokio::test]
async fn lists_what_the_agent_has_not_had_yet() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let id = fake.claim(4).await.id;
    let path = format!("/api/tickets/{id}/pending");
    let (status, body) = call(&app, get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "guidance": [], "check_skips": [] }));
    call(
        &app,
        post(
            &format!("/api/tickets/{id}/guide"),
            r#"{"text":"use ring"}"#,
        ),
    )
    .await;
    fake.svc.store.add_check_skip(id, "web").unwrap();
    let (_, body) = call(&app, get(&path)).await;
    assert_eq!(body["guidance"][0]["text"], "use ring");
    assert_eq!(body["guidance"][0]["by"], "web");
    assert_eq!(body["check_skips"][0]["by"], "web");
    fake.svc.store.take_check_skip(id).unwrap();
    let (_, body) = call(&app, get(&path)).await;
    assert_eq!(body["check_skips"], json!([]));
    let (status, _) = call(&app, get("/api/tickets/99/pending")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn serves_the_page_with_a_fresh_style_nonce() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let policy = |response: &Response| {
        response
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    let first = app.clone().oneshot(get("/")).await.unwrap();
    let second = app.clone().oneshot(get("/")).await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    assert!(policy(&first).contains("script-src 'self';"));
    assert!(policy(&first).contains("'nonce-"));
    assert_ne!(policy(&first), policy(&second));
    let body = to_bytes(first.into_body(), 1 << 20).await.unwrap();
    assert!(!String::from_utf8_lossy(&body).contains("__CSP_NONCE__"));
    let response = app
        .clone()
        .oneshot(get("/assets/missing.js"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let (status, body) = call(&app, get("/api/missing")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body["error"].as_str().unwrap().contains("/api/missing"));
}

/// Tickets 1..=n of `me/app`, titled `Ticket <n>`; every third is done.
fn seed(fake: &Fake, n: u64) {
    seed_from(fake, 1..=n);
}

fn seed_from(fake: &Fake, numbers: std::ops::RangeInclusive<u64>) {
    for number in numbers {
        let title = format!("Ticket {number}");
        let origin = crate::ticket::Origin::Manual;
        let mut ticket = fake
            .svc
            .store
            .claim("me/app", number, &title, origin)
            .unwrap()
            .unwrap();
        if number % 3 == 0 {
            ticket.state = crate::ticket::State::Done;
            ticket.branch = Some(format!("amaru/{number}-done"));
            fake.svc.store.save(&mut ticket).unwrap();
        }
    }
}

#[tokio::test]
async fn pages_searches_and_sorts_tickets() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    seed(&fake, 30);
    let (_, page) = call(&app, get("/api/tickets?page=2&per_page=12")).await;
    assert_eq!(
        (page["total"].as_i64(), page["page"].as_i64()),
        (Some(30), Some(2))
    );
    assert_eq!(page["tickets"].as_array().unwrap().len(), 12);
    assert_eq!(page["tickets"][0]["number"], 18);
    let (_, page) = call(&app, get("/api/tickets?page=3&per_page=12")).await;
    assert_eq!(page["tickets"].as_array().unwrap().len(), 6);
    let (_, page) = call(&app, get("/api/tickets?page=1&per_page=1000")).await;
    assert_eq!(page["per_page"], 100);
}

#[tokio::test]
async fn filters_and_searches_ticket_pages() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    seed(&fake, 30);
    let (_, page) = call(&app, get("/api/tickets?page=1&state=DONE")).await;
    assert_eq!(page["total"], 10);
    let (_, page) = call(
        &app,
        get("/api/tickets?page=1&state=QUEUED,DONE&sort=id&dir=asc"),
    )
    .await;
    assert_eq!(
        (
            page["total"].as_i64(),
            page["tickets"][0]["number"].as_i64()
        ),
        (Some(30), Some(1))
    );
    let (_, page) = call(&app, get("/api/tickets?page=1&q=ticket%2027")).await;
    assert_eq!(page["total"], 1);
    let (_, page) = call(&app, get("/api/tickets?page=1&q=27-done")).await;
    assert_eq!(page["tickets"][0]["number"], 27);
    let (_, page) = call(&app, get("/api/tickets?page=1&q=%2312")).await;
    assert_eq!(page["tickets"][0]["number"], 12);
    let (_, page) = call(&app, get("/api/tickets?page=1&q=%25")).await;
    assert_eq!(page["total"], 0);
}

#[tokio::test]
async fn sorts_ticket_pages_and_keeps_the_plain_list() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    seed(&fake, 30);
    let (_, page) = call(
        &app,
        get("/api/tickets?page=1&sort=title&dir=asc&per_page=2"),
    )
    .await;
    assert_eq!(page["tickets"][0]["title"], "Ticket 1");
    let (_, page) = call(
        &app,
        get("/api/tickets?page=1&goal=implement&origin=manual&repo=ME/app"),
    )
    .await;
    assert_eq!(page["total"], 30);
    let (_, list) = call(&app, get("/api/tickets?limit=5")).await;
    assert_eq!(list.as_array().unwrap().len(), 5);
}

/// The goal lives in the ticket's payload; the goal filter reads it there
/// and the API still names it at the top of each ticket.
#[tokio::test]
async fn filters_tickets_by_goal_and_names_it() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    seed(&fake, 3);
    let mut ticket = fake.svc.store.get(2).unwrap().unwrap();
    ticket.set_analyze();
    fake.svc.store.save(&mut ticket).unwrap();
    let mut ticket = fake.svc.store.get(3).unwrap().unwrap();
    ticket.data = crate::ticket::TicketData::Backport;
    fake.svc.store.save(&mut ticket).unwrap();
    let (_, page) = call(&app, get("/api/tickets?page=1&goal=analyze")).await;
    assert_eq!(page["total"], 1);
    assert_eq!(page["tickets"][0]["number"], 2);
    assert_eq!(page["tickets"][0]["goal"], "analyze");
    let (_, page) = call(&app, get("/api/tickets?page=1&goal=backport")).await;
    assert_eq!(page["total"], 1);
    assert_eq!(page["tickets"][0]["number"], 3);
    assert_eq!(page["tickets"][0]["goal"], "backport");
    let (_, page) = call(&app, get("/api/tickets?page=1&goal=implement")).await;
    assert_eq!(page["total"], 1);
    assert_eq!(page["tickets"][0]["goal"], "implement");
    let (_, list) = call(&app, get("/api/tickets")).await;
    let goals: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["goal"].clone())
        .collect();
    assert_eq!(goals.len(), 3);
    assert!(goals.contains(&json!("backport")), "{goals:?}");
    assert!(goals.contains(&json!("analyze")), "{goals:?}");
}

#[tokio::test]
async fn refuses_unknown_list_values() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    seed(&fake, 2);
    for query in [
        "sort=id%3BDROP%20TABLE%20tickets",
        "dir=sideways",
        "state=NOPE",
        "origin=x",
        "goal=x",
        "decision=x",
    ] {
        let (status, body) = call(&app, get(&format!("/api/tickets?page=1&{query}"))).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}");
        assert!(body["error"].is_string());
    }
    let (_, page) = call(&app, get("/api/tickets?page=1&q=%27%20OR%201%3D1%20--")).await;
    assert_eq!(page["total"], 0);
    let (_, page) = call(&app, get("/api/tickets?page=1")).await;
    assert_eq!(page["total"], 2);
}

/// Tickets awaiting review of `me/app` (#1, #2: one still in the fork),
/// of a project that is gone (#3), and one implementing (#4).
fn seed_reviews(fake: &Fake) {
    use crate::ticket::{ImplementationData, State, TicketData};
    for (repo, number) in [("me/app", 1), ("me/app", 2), ("me/gone", 3), ("me/app", 4)] {
        let mut t = fake
            .svc
            .store
            .claim(repo, number, "Review me", crate::ticket::Origin::Manual)
            .unwrap()
            .unwrap();
        t.state = if number == 4 {
            State::Implementing
        } else {
            State::AwaitingReview
        };
        if number == 2 {
            t.data = TicketData::Implement(Box::new(ImplementationData {
                fork_first: true,
                ..ImplementationData::default()
            }));
        }
        fake.svc.store.save(&mut t).unwrap();
    }
}

/// The numbers of the tickets `query` lists, and what each waits on.
async fn waiting_list(app: &Router, query: &str) -> (StatusCode, Vec<(u64, Value)>) {
    let (status, page) = call(
        app,
        get(&format!("/api/tickets?page=1&sort=id&dir=asc&{query}")),
    )
    .await;
    let tickets = page["tickets"].as_array().cloned().unwrap_or_default();
    let found = tickets
        .iter()
        .map(|t| (t["number"].as_u64().unwrap(), t["waiting_on"].clone()))
        .collect();
    (status, found)
}

/// `waiting` and `waiting_others` of the counts of `query`.
async fn waiting_counts(app: &Router, query: &str) -> (Value, Value) {
    let (_, counts) = call(app, get(&format!("/api/tickets/counts{query}"))).await;
    (counts["waiting"].clone(), counts["waiting_others"].clone())
}

#[tokio::test]
async fn lists_and_counts_whose_move_a_ticket_is() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    seed_reviews(&fake);
    let (you, others) = (json!("you"), json!("others"));
    let (status, found) = waiting_list(&app, "waiting_on=you").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(found, [(2, you)]);
    let (_, found) = waiting_list(&app, "waiting_on=others").await;
    assert_eq!(found, [(1, others.clone()), (3, others)]);
    let (_, all) = waiting_list(&app, "").await;
    assert_eq!(all[3], (4, Value::Null));
    let both = (json!(1), json!(2));
    assert_eq!(waiting_counts(&app, "").await, both);
    let one_each = (json!(1), json!(1));
    assert_eq!(waiting_counts(&app, "?repo=ME/app").await, one_each);
}

/// `waiting=true` stays the older name of `waiting_on=you`; the ticket and
/// the plain list say whose move each ticket is too.
#[tokio::test]
async fn keeps_the_waiting_alias_and_says_whose_move_on_each_ticket() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    seed_reviews(&fake);
    let (_, found) = waiting_list(&app, "waiting_on=you").await;
    assert_eq!(waiting_list(&app, "waiting=true").await.1, found);
    let both = waiting_list(&app, "waiting=true&waiting_on=you").await;
    assert_eq!(both.1, found);
    for query in ["waiting_on=me", "waiting=true&waiting_on=others"] {
        let (status, _) = waiting_list(&app, query).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}");
    }
    let kind = crate::ticket::Kind::GitHub;
    let in_fork = fake.svc.store.open_ticket("me/app", &kind, 2).unwrap();
    let (_, ticket) = call(&app, get(&format!("/api/tickets/{}", in_fork.unwrap().id))).await;
    assert_eq!(ticket["waiting_on"], "you");
    let (_, list) = call(&app, get("/api/tickets")).await;
    let sides: Vec<&Value> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["waiting_on"])
        .collect();
    assert!(sides.contains(&&json!("others")), "{sides:?}");
}

/// A project whose pull requests the user reviews: its tickets awaiting
/// review wait for them, and a gone project's still for others.
#[tokio::test]
async fn a_project_reviewed_by_me_waits_for_me() {
    let fake = Fake::with_project("", "review: {by: me}\n").await;
    let app = router(Arc::clone(&fake.svc), None);
    seed_reviews(&fake);
    let you = json!("you");
    let (_, found) = waiting_list(&app, "waiting_on=you").await;
    assert_eq!(found, [(1, you.clone()), (2, you.clone())]);
    let (_, found) = waiting_list(&app, "waiting_on=others").await;
    assert_eq!(found, [(3, json!("others"))]);
    assert_eq!(waiting_counts(&app, "").await, (json!(2), json!(1)));
}

#[tokio::test]
async fn counts_tickets_and_pages_by_agent() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    seed(&fake, 6);
    let (status, _) = call(&app, post("/api/tickets/1/agent", r#"{"agent":"other"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    let (_, counts) = call(&app, get("/api/tickets/counts")).await;
    assert_eq!(counts["total"], 6);
    assert_eq!(counts["by_state"]["DONE"], 2);
    assert_eq!(counts["by_state"]["QUEUED"], 4);
    assert_eq!(
        counts["by_agent"],
        json!({ "profile:claude": 3, "other": 1 })
    );
    let (_, counts) = call(&app, get("/api/tickets/counts?repo=someone/else")).await;
    assert_eq!(counts["total"], 0);
    let (_, page) = call(&app, get("/api/tickets?page=1&agent=other")).await;
    assert_eq!(page["total"], 1);
    assert_eq!(page["tickets"][0]["agent"], "other");
    let mine = "/api/tickets?page=2&per_page=2&agent=profile:claude";
    let (_, page) = call(&app, get(mine)).await;
    assert_eq!(page["total"], 5);
    assert_eq!(page["tickets"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn lists_a_projects_activity_newest_first() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    seed(&fake, 3);
    let (_, first) = call(&app, get("/api/projects/events?repo=me/app&limit=2")).await;
    let events = first["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert!(events[0]["id"].as_i64() > events[1]["id"].as_i64());
    assert_eq!(events[0]["reference"], "me/app#3");
    assert_eq!(events[0]["title"], "Ticket 3");
    let before = first["next_before"].as_i64().unwrap();
    let (_, rest) = call(
        &app,
        get(&format!("/api/projects/events?repo=me/app&before={before}")),
    )
    .await;
    assert!(
        rest["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["id"].as_i64() < Some(before))
    );
    assert_eq!(rest["next_before"], json!(null));
    let (status, _) = call(&app, get("/api/projects/events?repo=nobody/here")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

async fn seed_events(n: u64) -> (Router, i64) {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, body) = call(&app, post("/api/tickets", r#"{"issue":"me/app#4"}"#)).await;
    let id = body["ticket"]["id"].as_i64().unwrap();
    for i in 0..n {
        fake.svc
            .store
            .event(id, "STATE", &json!({ "i": i }))
            .unwrap();
    }
    (app, id)
}

#[tokio::test]
async fn paginates_ticket_events_backward() {
    let (app, id) = seed_events(5).await;
    let (_, page) = call(&app, get(&format!("/api/tickets/{id}/events?limit=3"))).await;
    let events = page["events"].as_array().unwrap();
    assert_eq!(events.len(), 3);
    assert!(events[0]["id"].as_i64() < events[2]["id"].as_i64());
    assert_eq!(page["has_more"], true);
    let before = events[0]["id"].as_i64().unwrap();
    let (_, page2) = call(
        &app,
        get(&format!("/api/tickets/{id}/events?before={before}&limit=3")),
    )
    .await;
    let ev2 = page2["events"].as_array().unwrap();
    assert!(ev2.iter().all(|e| e["id"].as_i64() < Some(before)));
    assert!(ev2[0]["id"].as_i64() < ev2.last().unwrap()["id"].as_i64());
}

#[tokio::test]
async fn polls_ticket_events_forward() {
    let (app, id) = seed_events(5).await;
    let (_, page) = call(&app, get(&format!("/api/tickets/{id}/events?limit=3"))).await;
    let last = page["events"].as_array().unwrap().last().unwrap()["id"]
        .as_i64()
        .unwrap();
    let (_, poll) = call(&app, get(&format!("/api/tickets/{id}/events?after={last}"))).await;
    assert_eq!(poll["has_more"], false);
    assert!(
        poll["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["id"].as_i64() > Some(last))
    );
    let (_, all) = call(&app, get(&format!("/api/tickets/{id}/events"))).await;
    assert_eq!(all["events"].as_array().unwrap().len(), 6);
    assert_eq!(all["has_more"], false);
}

#[tokio::test]
async fn ignores_after_when_before_is_also_given() {
    let (app, id) = seed_events(10).await;
    // 11 events total (1 CLAIMED + 10 STATE).
    let (_, all) = call(&app, get(&format!("/api/tickets/{id}/events"))).await;
    let ids: Vec<i64> = all["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    // Pick a midpoint: `before` the 6th event, `after` the 3rd.
    let before = ids[5];
    let after = ids[2];
    let (_, page) = call(
        &app,
        get(&format!(
            "/api/tickets/{id}/events?before={before}&after={after}"
        )),
    )
    .await;
    let page_ids: Vec<i64> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    // `before` wins: all returned ids are strictly less than `before`.
    assert!(page_ids.iter().all(|&eid| eid < before));
    // `after` is ignored: the page includes events at or below `after`.
    assert!(page_ids.iter().any(|&eid| eid <= after));
}

#[tokio::test]
async fn ignores_limit_when_after_is_given() {
    let (app, id) = seed_events(10).await;
    // 11 events total. Get the 3rd event's id.
    let (_, all) = call(&app, get(&format!("/api/tickets/{id}/events"))).await;
    let third = all["events"].as_array().unwrap()[2]["id"].as_i64().unwrap();
    // Ask for after=third with limit=2: the limit is ignored.
    let (_, page) = call(
        &app,
        get(&format!("/api/tickets/{id}/events?after={third}&limit=2")),
    )
    .await;
    let events = page["events"].as_array().unwrap();
    // All 8 events after the 3rd are returned, not just 2.
    assert_eq!(events.len(), 8);
    assert_eq!(page["has_more"], false);
    assert!(events.iter().all(|e| e["id"].as_i64() > Some(third)));
}

#[tokio::test]
async fn clamps_limit_to_valid_range() {
    let (app, id) = seed_events(5).await;
    // 6 events total (1 CLAIMED + 5 STATE).
    // limit=0 → clamped to 1
    let (_, page) = call(&app, get(&format!("/api/tickets/{id}/events?limit=0"))).await;
    assert_eq!(page["events"].as_array().unwrap().len(), 1);
    assert_eq!(page["has_more"], true);
    // limit=-5 → clamped to 1
    let (_, page) = call(&app, get(&format!("/api/tickets/{id}/events?limit=-5"))).await;
    assert_eq!(page["events"].as_array().unwrap().len(), 1);
    assert_eq!(page["has_more"], true);
    // limit=9999 → clamped to 1000, but only 6 events exist
    let (_, page) = call(&app, get(&format!("/api/tickets/{id}/events?limit=9999"))).await;
    assert_eq!(page["events"].as_array().unwrap().len(), 6);
    assert_eq!(page["has_more"], false);
}

fn put(path: &str, body: &str) -> Request<Body> {
    Request::put(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(ACTION_HEADER, "1")
        .body(Body::from(body.to_owned()))
        .unwrap()
}

#[tokio::test]
async fn creates_edits_and_deletes_roles() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, roles) = call(&app, get("/api/roles")).await;
    assert_eq!(roles.as_array().unwrap().len(), 8);
    let (status, _) = send(&app, "/api/roles", r#"{"name":"  "}"#).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, role) = send(&app, "/api/roles", r#"{"name":"Release Manager"}"#).await;
    assert_eq!(
        (status, role["id"].as_str()),
        (StatusCode::OK, Some("release-manager"))
    );
    let body = r#"{"name":"Release Manager","responsibilities":["Tag", " "],"files":"read_only"}"#;
    let (status, role) = call(&app, put("/api/roles/release-manager", body)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(role["responsibilities"], json!(["Tag"]));
    let (status, _) = call(&app, get("/api/roles/nope")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, delete("/api/roles/code-reviewer")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(&app, delete("/api/roles/release-manager")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn refuses_bad_resources() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    for bad in [
        r#"{"kind":"knowledge","name":"ADRs","source":"/etc/passwd"}"#,
        r#"{"name":"X"}"#,
        r#"{"kind":"skill","name":"X","source":"docs"}"#,
        r#"{"kind":"skill","name":""}"#,
    ] {
        let status = send(&app, "/api/resources", bad).await.0;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    let status = call(&app, get("/api/resources?kind=x")).await.0;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        call(&app, get("/api/resources/nope")).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn versions_resources_and_links_them_to_roles() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let skill = r#"{"kind":"skill","name":"Review","content":"a"}"#;
    assert_eq!(send(&app, "/api/resources", skill).await.1["version"], 1);
    let edit = r#"{"name":"Review","content":"b","note":"tighter"}"#;
    assert_eq!(
        call(&app, put("/api/resources/review", edit)).await.1["version"],
        2
    );
    let (_, versions) = call(&app, get("/api/resources/review/versions")).await;
    assert_eq!(versions[0]["note"], "tighter");
    let (_, list) = call(&app, get("/api/resources?kind=skill")).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let link = r#"{"resources":["review"]}"#;
    let (_, role) = call(&app, put("/api/roles/qa-engineer/resources", link)).await;
    assert_eq!(role["resources"], json!(["review"]));
    assert_eq!(
        call(&app, delete("/api/resources/review")).await.0,
        StatusCode::CONFLICT
    );
    let missing = r#"{"resources":["nope"]}"#;
    let status = call(&app, put("/api/roles/qa-engineer/resources", missing))
        .await
        .0;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn saves_a_role_and_its_resources_together() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    send(
        &app,
        "/api/resources",
        r#"{"kind":"skill","name":"Review","content":"a"}"#,
    )
    .await;
    // An unknown resource refuses the whole save: the name is not changed.
    let bad = r#"{"spec":{"name":"QA Lead"},"resources":["nope"]}"#;
    let (status, _) = call(&app, put("/api/roles/qa-engineer", bad)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, role) = call(&app, get("/api/roles/qa-engineer")).await;
    assert_eq!(role["name"], "QA Engineer");
    let good = r#"{"spec":{"name":"QA Lead"},"resources":["review"]}"#;
    let (status, role) = call(&app, put("/api/roles/qa-engineer", good)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(role["name"], "QA Lead");
    assert_eq!(role["resources"], json!(["review"]));
    // A spec alone leaves the links as they are.
    let (status, role) = call(&app, put("/api/roles/qa-engineer", r#"{"name":"QA"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(role["resources"], json!(["review"]));
    // A blank name refuses the save, links included.
    let blank = r#"{"spec":{"name":" "},"resources":[]}"#;
    let (status, _) = call(&app, put("/api/roles/qa-engineer", blank)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (_, role) = call(&app, get("/api/roles/qa-engineer")).await;
    assert_eq!(role["resources"], json!(["review"]));
}

#[tokio::test]
async fn profiles_need_a_runtime_and_a_matching_account() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let codex = r#"{"name":"Codex","driver":"codex","method":"api_key"}"#;
    send(&app, "/api/accounts", codex).await;
    let spec = |extra: &str| {
        format!(r#"{{"name":"Rev","role":"code-reviewer","runtime":"claude"{extra}}}"#)
    };
    for (extra, status) in [
        (r#","account":"codex""#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#","runtime":"nope""#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#","role":"nope""#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#","model":"--yolo""#, StatusCode::UNPROCESSABLE_ENTITY),
        (r#","model":"opus""#, StatusCode::OK),
    ] {
        let got = send(&app, "/api/profiles", &spec(extra)).await.0;
        assert_eq!(got, status, "{extra}");
    }
    assert_eq!(
        call(&app, get("/api/profiles/nope")).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn profiles_are_offered_as_agents_and_kept_while_used() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let spec = r#"{"name":"Rev","role":"code-reviewer","runtime":"claude"}"#;
    send(&app, "/api/profiles", spec).await;
    let (_, info) = call(&app, get("/api/info")).await;
    let first = &info["agent_options"][0];
    assert_eq!(
        (first["key"].as_str(), first["kind"].as_str()),
        (Some("profile:rev"), Some("profile"))
    );
    assert_eq!(first["role"], "Code Reviewer");
    let choose = r#"{"repo":"me/app","agent":"profile:rev"}"#;
    assert_eq!(
        send(&app, "/api/projects/agent", choose).await.0,
        StatusCode::OK
    );
    let (_, info) = call(&app, get("/api/info")).await;
    assert_eq!(info["projects"][0]["agent_detail"]["label"], "Rev");
    assert_eq!(
        call(&app, delete("/api/profiles/rev")).await.0,
        StatusCode::CONFLICT
    );
    send(&app, "/api/projects/agent", r#"{"repo":"me/app"}"#).await;
    assert_eq!(
        call(&app, delete("/api/profiles/rev")).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_profile_named_only_in_a_projects_effort_is_in_use() {
    let fake = Fake::with_project(
        "",
        "effort: { triage: profile:judge, agents: { plan: { lite: profile:lite } } }\n",
    )
    .await;
    let app = router(Arc::clone(&fake.svc), None);
    for name in ["Judge", "Lite", "Spare"] {
        let spec = format!(r#"{{"name":"{name}","role":"triage","runtime":"claude"}}"#);
        send(&app, "/api/profiles", &spec).await;
    }
    let (_, list) = call(&app, get("/api/profiles")).await;
    let used = |id: &str| {
        let list = list.as_array().unwrap();
        let found = list.iter().find(|p| p["id"] == id).unwrap();
        found["used_by"].clone()
    };
    assert_eq!(used("judge"), json!(["me/app (effort)"]));
    assert_eq!(used("lite"), json!(["me/app (effort)"]));
    assert_eq!(used("spare"), json!([]));
    let refused = call(&app, delete("/api/profiles/lite")).await.0;
    assert_eq!(refused, StatusCode::CONFLICT);
}

/// A project goes back to the agent in its settings when the one chosen on the
/// page is reset, so that one stays in use.
#[tokio::test]
async fn the_agent_in_a_projects_settings_is_in_use_behind_a_chosen_one() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let mut project = fake.svc.settings.projects[0].clone();
    project.agent = "profile:rev".into();
    let uses = || profiles::project_uses(&fake.svc, &project, "profile:rev").unwrap();
    assert_eq!(uses(), ["me/app"]);
    let spec = r#"{"name":"Other","role":"triage","runtime":"claude"}"#;
    send(&app, "/api/profiles", spec).await;
    let choose = r#"{"repo":"me/app","agent":"profile:other"}"#;
    let chosen = send(&app, "/api/projects/agent", choose).await.0;
    assert_eq!(chosen, StatusCode::OK);
    assert_eq!(uses(), ["me/app (agent in its settings)"]);
}

#[tokio::test]
async fn a_project_may_be_saved_with_a_profile_as_its_fallback_agent() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let spec = r#"{"name":"Rev","role":"code-reviewer","runtime":"claude"}"#;
    send(&app, "/api/profiles", spec).await;
    let web = r#"{"repo":"me/web","agent":"profile:rev","intake":{"labels":["amaru"]}}"#;
    let (status, body) = send(&app, "/api/projects", web).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, info) = call(&app, get("/api/info")).await;
    let saved = info["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["repo"] == "me/web")
        .unwrap();
    assert_eq!(saved["agent"], "profile:rev");
    // A profile that does not exist is refused, like `choose_agent` refuses it.
    let gone = r#"{"repo":"me/other","agent":"profile:nope","intake":{"labels":["amaru"]}}"#;
    let (status, body) = send(&app, "/api/projects", gone).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body.to_string().contains("no agent profile 'nope'"),
        "{body}"
    );
}

/// Rename a table behind the store's back, so that reading it fails.
fn break_table(fake: &Fake, table: &str) {
    let db = fake.svc.settings.state_dir().join("amaru.db");
    rusqlite::Connection::open(db)
        .unwrap()
        .execute_batch(&format!("ALTER TABLE {table} RENAME TO {table}_gone"))
        .unwrap();
}

#[tokio::test]
async fn a_profile_is_kept_when_its_users_cannot_be_read() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let spec = r#"{"name":"Rev","role":"code-reviewer","runtime":"claude"}"#;
    assert_eq!(send(&app, "/api/profiles", spec).await.0, StatusCode::OK);
    break_table(&fake, "workflows");
    let (status, body) = call(&app, delete("/api/profiles/rev")).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        body["error"].as_str().unwrap().contains("workflows"),
        "{body}"
    );
    assert!(fake.svc.store.profile("rev").unwrap().is_some());
}

#[tokio::test]
async fn a_chosen_profile_is_not_replaced_when_it_cannot_be_read() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let spec = r#"{"name":"Rev","role":"code-reviewer","runtime":"claude"}"#;
    send(&app, "/api/profiles", spec).await;
    let choose = r#"{"repo":"me/app","agent":"profile:rev"}"#;
    assert_eq!(
        send(&app, "/api/projects/agent", choose).await.0,
        StatusCode::OK
    );
    let project = fake.svc.settings.project("me/app").unwrap();
    assert_eq!(fake.svc.default_agent(project).unwrap(), "profile:rev");
    break_table(&fake, "profiles");
    let error = fake.svc.default_agent(project).unwrap_err();
    assert!(format!("{error:#}").contains("profiles"), "{error:#}");
}

#[tokio::test]
async fn retries_a_cancelled_ticket_via_the_api() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (status, body) = call(&app, post("/api/tickets", r#"{"issue":"me/app#4"}"#)).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = body["ticket"]["id"].as_i64().unwrap();
    let (status, _) = call(&app, post(&format!("/api/tickets/{id}/cancel"), "")).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(&app, post(&format!("/api/tickets/{id}/retry"), "")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "QUEUED");
    let (_, body) = call(&app, get(&format!("/api/tickets/{id}/events"))).await;
    assert!(
        body["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "RETRIED")
    );
}

#[tokio::test]
async fn retries_an_active_ticket_via_the_api() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, body) = call(&app, post("/api/tickets", r#"{"issue":"me/app#4"}"#)).await;
    let id = body["ticket"]["id"].as_i64().unwrap();
    let (status, body) = call(&app, post(&format!("/api/tickets/{id}/retry"), "")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "QUEUED");
}

#[tokio::test]
async fn refuses_to_retry_a_done_ticket() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let mut ticket = fake.claim(4).await;
    ticket.state = crate::ticket::State::Done;
    fake.svc.store.save(&mut ticket).unwrap();
    let (status, body) = call(&app, post(&format!("/api/tickets/{}/retry", ticket.id), "")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"].as_str().unwrap().contains("cannot retry"));
}

mod accounts;
mod changes;

mod costs;

mod cron;
mod follow_ups;
mod insights;

mod workflows;

mod config;

/// An open pull request on `head_repo` that closes an issue.
fn closing_pr(
    number: u64,
    head_repo: &str,
    maintainer_can_modify: bool,
) -> crate::forge::PullRequest {
    crate::forge::PullRequest {
        number,
        url: format!("https://example.com/pr/{number}"),
        open: true,
        merged: false,
        author: String::new(),
        head_sha: "ext".into(),
        head_ref: "fix".into(),
        head_repo: head_repo.into(),
        base_ref: String::new(),
        maintainer_can_modify,
        mergeable: None,
        updated_at: String::new(),
        review_comments: 0,
        requested_reviewers: Vec::new(),
        body: String::new(),
    }
}

async fn resolve(app: &Router, reference: &str) -> (StatusCode, Value) {
    let reference = reference.replace('#', "%23");
    call(app, get(&format!("/api/resolve?ref={reference}"))).await
}

fn add_pr(fake: &Fake) {
    fake.forge.add_pr(crate::forge::NewPullRequest {
        branch: "fix-bug".into(),
        base: "main".into(),
        title: "Fix a bug".into(),
        body: "Details".into(),
    });
}

/// A pull request the daemon's own account opened is its own work: no
/// choice of mode. One by somebody else is external.
#[tokio::test]
async fn resolves_whose_pull_request_it_is() {
    // The fake forge says every pull request is by `other-user`.
    let fake = Fake::with_bot_login("other-user").await;
    add_pr(&fake);
    let app = router(Arc::clone(&fake.svc), None);
    let (status, body) = resolve(&app, "me/app#100").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kind"], "pull_request");
    assert_eq!(body["own"], true);
    assert!(body.get("external").is_none(), "{body}");

    let fake = Fake::with_bot_login("amaru-bot").await;
    add_pr(&fake);
    let app = router(Arc::clone(&fake.svc), None);
    let (_, body) = resolve(&app, "me/app#100").await;
    assert_eq!(body["external"], true);
    assert!(body.get("own").is_none(), "{body}");
}

async fn issue_with_pull_requests() -> (Fake, Router) {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    fake.forge.state().pushable_repos = vec!["me/app".into()];
    let mut closed = closing_pr(40, "stranger/app", false);
    closed.open = false;
    fake.forge
        .add_external_pr(1, closing_pr(50, "me/app", false));
    fake.forge.add_external_pr(1, closed);
    fake.forge
        .add_external_pr(2, closing_pr(51, "stranger/app", false));
    fake.forge
        .add_external_pr(3, closing_pr(52, "stranger/app", true));
    (fake, app)
}

/// An issue whose open pull requests are all on the daemon's repository is
/// its own work; closed ones do not count, and no pull requests means no
/// adoption at all.
#[tokio::test]
async fn resolves_an_issue_with_its_own_pull_requests() {
    let (_fake, app) = issue_with_pull_requests().await;
    let (status, own) = resolve(&app, "me/app#1").await;
    assert_eq!(status, StatusCode::OK, "{own}");
    assert_eq!(own["kind"], "issue");
    assert_eq!(own["existing_prs"], json!([50]), "a closed one is left out");
    assert_eq!(own["own"], true);
    assert_eq!(own["can_adopt"], true);
    assert!(own.get("external").is_none(), "{own}");

    let (_, none) = resolve(&app, "me/app#4").await;
    for key in ["existing_prs", "own", "external", "can_adopt"] {
        assert!(none.get(key).is_none(), "{key}: {none}");
    }
}

/// A pull request on a fork makes the choice real; babysit is offered only
/// where the daemon can push, directly or as a maintainer.
#[tokio::test]
async fn resolves_an_issue_with_pull_requests_on_forks() {
    let (_fake, app) = issue_with_pull_requests().await;
    let (_, fork) = resolve(&app, "me/app#2").await;
    assert_eq!(fork["external"], true);
    assert!(fork.get("own").is_none(), "{fork}");
    assert!(
        fork.get("can_adopt").is_none(),
        "cannot push to the fork: {fork}"
    );

    let (_, editable) = resolve(&app, "me/app#3").await;
    assert_eq!(editable["external"], true);
    assert_eq!(
        editable["can_adopt"], true,
        "maintainers may push: {editable}"
    );
}

/// The dialog warns about a ticket that already covers the reference, and
/// says when that ticket waits for a choice of mode.
#[tokio::test]
async fn resolves_the_ticket_already_on_a_reference() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, body) = resolve(&app, "me/app#1").await;
    assert!(body.get("existing_ticket").is_none(), "{body}");

    fake.forge
        .add_external_pr(1, closing_pr(50, "me/app", false));
    let mut ticket = fake.claim(1).await;
    ticket.state = crate::ticket::State::Blocked;
    ticket.impl_data_mut().unwrap().awaiting_mode = Some(50);
    fake.svc.store.save(&mut ticket).unwrap();
    let (_, body) = resolve(&app, "me/app#1").await;
    let existing = &body["existing_ticket"];
    assert_eq!(existing["id"], ticket.id);
    assert_eq!(existing["state"], "BLOCKED");
    assert_eq!(existing["awaiting_mode"], 50);
}

/// A ticket that waits for a choice of mode, with the pull request it is about.
async fn awaited_pr(pr: crate::forge::PullRequest, pushable: &str) -> Value {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    fake.forge.state().pushable_repos = vec![pushable.into()];
    awaited_pr_of(&fake, &app, pr).await
}

async fn awaited_pr_of(fake: &Fake, app: &Router, pr: crate::forge::PullRequest) -> Value {
    let number = pr.number;
    // Another one Amaru could push to does not count.
    fake.forge
        .add_external_pr(1, closing_pr(49, "me/app", false));
    fake.forge.add_external_pr(1, pr);
    let mut ticket = fake.claim(1).await;
    ticket.state = crate::ticket::State::Blocked;
    ticket.impl_data_mut().unwrap().awaiting_mode = Some(number);
    fake.svc.store.save(&mut ticket).unwrap();
    let (_, body) = resolve(app, "me/app#1").await;
    body["existing_ticket"]["awaited_pr"].clone()
}

/// The page offers babysit only where the daemon can push to the branch of the
/// pull request the ticket asks about.
#[tokio::test]
async fn resolves_whether_the_awaited_pull_request_can_be_babysat() {
    let mut theirs = closing_pr(50, "stranger/app", false);
    theirs.author = "stranger".into();
    let pr = awaited_pr(theirs, "me/app").await;
    assert_eq!(pr["number"], 50);
    assert_eq!(pr["author"], "stranger");
    assert_eq!(pr["head_repo"], "stranger/app");
    assert_eq!(pr["babysit"], "no_edits", "{pr}");

    let editable = awaited_pr(closing_pr(50, "stranger/app", true), "me/app").await;
    assert_eq!(editable["babysit"], "possible", "{editable}");
    let read_only = awaited_pr(closing_pr(50, "stranger/app", true), "bot/app").await;
    assert_eq!(read_only["babysit"], "no_access", "{read_only}");

    let mut closed = closing_pr(50, "stranger/app", true);
    closed.open = false;
    assert_eq!(awaited_pr(closed, "me/app").await["babysit"], "closed");
}

/// With a fork, a branch on the upstream needs write access there, whatever
/// the pull request says of maintainer edits.
#[tokio::test]
async fn a_branch_on_the_upstream_lacks_access_not_maintainer_edits() {
    let fake = Fake::with_project("", "fork: bot/app\n").await;
    let app = router(Arc::clone(&fake.svc), None);
    fake.forge.state().pushable_repos = vec!["bot/app".into()];
    let pr = awaited_pr_of(&fake, &app, closing_pr(50, "me/app", false)).await;
    assert_eq!(pr["babysit"], "no_access", "{pr}");
}

#[tokio::test]
async fn refuses_to_resolve_bad_or_foreign_references() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (status, body) = resolve(&app, "not-a-ref").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("expected owner/name#number")
    );
    let (status, body) = resolve(&app, "other/repo#1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("not a configured project")
    );
}

/// A GitHub `/issues/N` URL whose N is actually a pull request keeps its
/// pull-request kind: only a `tickets_from` source reference is forced to an
/// issue, so the mode choice and adopt path are preserved.
#[tokio::test]
async fn resolves_an_issue_url_that_is_a_pull_request_as_a_pr() {
    let fake = Fake::new("").await;
    add_pr(&fake); // pull request #100
    let app = router(Arc::clone(&fake.svc), None);
    let (status, body) = resolve(&app, "https://github.com/me/app/issues/100").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kind"], "pull_request", "{body}");
}

/// A Jira key and its browse URL both resolve, with the project's repository
/// and the key as the reference's name.
#[tokio::test]
async fn resolves_a_jira_key() {
    let fake = Fake::jira().await;
    fake.forge.update_issue(1, |i| i.key = Some("APP-1".into()));
    let app = router(Arc::clone(&fake.svc), None);
    for reference in ["APP-1", "https://jira.example.com/browse/APP-1"] {
        let (status, body) = resolve(&app, reference).await;
        assert_eq!(status, StatusCode::OK, "{reference}: {body}");
        assert_eq!(body["kind"], "issue", "{reference}");
        assert_eq!(body["title"], "Add a feature", "{reference}");
        assert_eq!(body["repo"], "me/app", "{reference}");
        assert_eq!(body["name"], "APP-1", "{reference}");
    }
}

/// A Jira project refuses GitHub references: an `owner/name#N` issue (claim the
/// key instead) and a pull request URL (adopting is unsupported). A key of
/// another project does not resolve.
#[tokio::test]
async fn refuses_github_references_for_a_jira_project() {
    let fake = Fake::jira().await;
    let app = router(Arc::clone(&fake.svc), None);
    let (status, body) = resolve(&app, "me/app#1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("claim APP-1 instead")
    );

    let (status, body) = resolve(&app, "https://github.com/me/app/pull/100").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("adopting a pull request is not supported")
    );

    let (status, _) = resolve(&app, "OTHER-1").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// The existing-ticket warning and the existing-pull-request list both respect
/// the Jira kind: a pull request found by its key is listed, one that merely
/// closes GitHub's `#1` is not.
#[tokio::test]
async fn resolves_a_jira_key_with_its_ticket_and_pull_requests() {
    let fake = Fake::jira().await;
    fake.forge.update_issue(1, |i| i.key = Some("APP-1".into()));
    let app = router(Arc::clone(&fake.svc), None);

    // A pull request that closes GitHub's #1 is not APP-1's.
    fake.forge
        .add_external_pr(1, closing_pr(60, "me/app", false));
    let (_, body) = resolve(&app, "APP-1").await;
    assert!(body.get("existing_prs").is_none(), "{body}");

    // One whose title starts with the key is.
    fake.forge
        .add_candidate_pr("APP-1: do it", "", closing_pr(61, "me/app", false));
    let (_, body) = resolve(&app, "APP-1").await;
    assert_eq!(body["existing_prs"], json!([61]), "{body}");

    // An open Jira ticket for it surfaces as the existing ticket.
    let mut ticket = fake.claim(1).await;
    ticket.key = Some("APP-1".into());
    fake.svc.store.save(&mut ticket).unwrap();
    let (_, body) = resolve(&app, "APP-1").await;
    assert_eq!(body["existing_ticket"]["id"], ticket.id, "{body}");
}

/// A `tickets_from` project resolves a reference to its source repository,
/// naming it `owner/name#N` against the project's own repo.
#[tokio::test]
async fn resolves_a_tickets_from_source_reference() {
    let fake = Fake::with_project("", "tickets_from: org/lib\n").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (status, body) = resolve(&app, "org/lib#5").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kind"], "issue");
    assert_eq!(body["repo"], "me/app");
    assert_eq!(body["name"], "org/lib#5");

    // A pull request of the source repository is a ticket of the project, not
    // an adoption: the preview shows it as an issue-kind reference, matching the
    // claim, even though the source number is a pull request.
    add_pr(&fake);
    let (status, body) = resolve(&app, "https://github.com/org/lib/pull/100").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kind"], "issue", "{body}");
    assert_eq!(body["name"], "org/lib#100", "{body}");
}

#[tokio::test]
async fn resolves_a_fork_issue_reference() {
    let project = "fork: bot/app\nintake: {labels: [a], fork_issues: true}\n";
    let fake = Fake::with_project("", project).await;
    let app = router(Arc::clone(&fake.svc), None);
    let (status, body) = resolve(&app, "bot/app#5").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kind"], "issue");
    assert_eq!(body["repo"], "me/app");
    assert_eq!(body["name"], "bot/app#5");
    assert!(body["existing_ticket"].is_null(), "{body}");
    let claimed = fake.claim_fork(5).await;
    let (_, body) = resolve(&app, "bot/app#5").await;
    assert_eq!(body["existing_ticket"]["id"], claimed.id, "{body}");
    // Upstream #5 is another item, with no ticket yet.
    let (_, body) = resolve(&app, "me/app#5").await;
    assert!(body["existing_ticket"].is_null(), "{body}");
    let (status, _) = resolve(&app, "https://github.com/bot/app/pull/5").await;
    assert_ne!(status, StatusCode::OK);
}

/// The shorthand to a pull request inside the fork is refused as the claim
/// refuses it, instead of previewing an issue the claim cannot take.
#[tokio::test]
async fn refuses_a_fork_shorthand_to_a_pull_request() {
    let project = "fork: bot/app\nintake: {labels: [a], fork_issues: true}\n";
    let fake = Fake::with_project("", project).await;
    fake.forge
        .add_repo_issue("bot/app", 5, "Fix the fork's docs");
    fake.forge.add_repo_pr("bot/app", 6);
    let app = router(Arc::clone(&fake.svc), None);
    let (status, body) = resolve(&app, "bot/app#6").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let said = body["error"].as_str().unwrap_or_default();
    assert!(
        said.contains("claim the issue, or the upstream pull request"),
        "{body}"
    );
    let (status, body) = resolve(&app, "bot/app#5").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kind"], "issue");
}

mod marketplaces;
mod mcp;
mod notifications;
mod plugins;
mod reviews;
mod wanaku;

#[tokio::test]
async fn shows_a_usage_limit_and_what_waits_for_it_until_it_is_cleared() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let id = fake.claim(1).await.id;
    let (_, info) = call(&app, get("/api/info")).await;
    assert_eq!(info["usage_limits"], json!([]));

    fake.limit(3_600, "");
    let mut job =
        crate::lifecycle::Job::new(&fake.svc, fake.svc.store.get(id).unwrap().unwrap(), None)
            .unwrap();
    job.drive().await.unwrap_err();
    let (_, info) = call(&app, get("/api/info")).await;
    let limit = &info["usage_limits"][0];
    assert_eq!(limit["message"], "You've hit your limit");
    assert_eq!(limit["resets_at"], limit["until"]);
    assert_eq!(&info["projects"][0]["usage_limits"][0], limit);
    let (_, ticket) = call(&app, get(&format!("/api/tickets/{id}"))).await;
    assert_eq!(&ticket["waits_for_limit"], limit);

    let path = "/api/usage-limits/clear";
    let (status, _) = send(&app, path, r#"{"account":"nobody"}"#).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body = json!({ "account": limit["account"] }).to_string();
    let (status, left) = send(&app, path, &body).await;
    assert_eq!((status, left), (StatusCode::OK, json!([])));
    let (_, ticket) = call(&app, get(&format!("/api/tickets/{id}"))).await;
    assert_eq!(ticket["waits_for_limit"], json!(null));
}

/// Wait up to five seconds for `done`.
async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..100 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(done(), "{what} did not happen");
}

/// Closing the Disk page during a clean drops its request, not the pass:
/// the ticket stays claimed until the command is done, and the build output
/// is freed and recorded. Fails if the pass runs inside the request.
#[tokio::test]
async fn a_dropped_request_does_not_stop_freeing_build_output() {
    let extra = "workspace:\n  clean: {run: \"sleep 1; rm -rf target\"}\n";
    let fake = Fake::with_project("", extra).await;
    let app = router(Arc::clone(&fake.svc), None);
    let ticket = fake.drive(fake.claim(1).await).await;
    let worktree = ticket.worktree.clone().unwrap();
    std::fs::create_dir_all(worktree.join("target")).unwrap();
    let claimed = || crate::scheduler::lock(&fake.svc.cleaning).contains(&ticket.id);

    let request =
        tokio::spawn(
            async move { call(&app, post("/api/worktrees/clean", r#"{"build":true}"#)).await },
        );
    until("the claim", claimed).await;
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    assert!(claimed(), "the claim went with the request");

    until("the clean", || !worktree.join("target").exists()).await;
    until("the release", || !claimed()).await;
    let events = fake.svc.store.events(ticket.id, 0).unwrap();
    let cleaned = events
        .iter()
        .filter(|e| e.kind == crate::cleanup::BUILD_CLEANED);
    assert_eq!(cleaned.count(), 1);
}

#[tokio::test]
async fn promotes_a_fork_first_ticket_only_while_it_waits_for_review() {
    let fake = Fake::with_project("", "fork: bot/app\npromote: on_ready\n").await;
    let app = router(Arc::clone(&fake.svc), None);
    let ticket = fake.claim(1).await;
    let promote = format!("/api/tickets/{}/promote", ticket.id);
    let (status, body) = call(&app, post(&promote, "")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("while it waits for review"),
        "{body}"
    );
    let ticket = fake.drive(ticket).await;
    assert_eq!(ticket.state, crate::ticket::State::AwaitingReview);
    let (status, body) = call(&app, post(&promote, "")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "IMPLEMENTING");
    let (status, body) = call(&app, post(&promote, "")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let (status, _) = call(&app, post("/api/tickets/99/promote", "")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn refuses_to_promote_a_ticket_that_works_upstream() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let ticket = fake.drive(fake.claim(1).await).await;
    let promote = format!("/api/tickets/{}/promote", ticket.id);
    let (status, body) = call(&app, post(&promote, "")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("nothing to promote"),
        "{body}"
    );
}

/// Ask to work on the fork first (`on`) or upstream.
async fn switch(app: &Router, id: i64, on: bool) -> (StatusCode, Value) {
    let path = format!("/api/tickets/{id}/fork-first");
    call(app, post(&path, &json!({ "fork_first": on }).to_string())).await
}

/// A queued ticket switches to the fork and back, and the fork it pins is
/// the project's.
#[tokio::test]
async fn switches_a_queued_ticket_to_the_fork_first() {
    let fake = Fake::with_project(
        "",
        "fork: bot/app
",
    )
    .await;
    let app = router(Arc::clone(&fake.svc), None);
    let ticket = fake.claim(1).await;
    let (_, body) = call(&app, get(&format!("/api/tickets/{}", ticket.id))).await;
    assert_eq!(body["fork_first"], false, "{body}");
    assert!(body["fork_first_refusal"].is_null(), "{body}");
    assert!(body["promote_refusal"].is_null(), "{body}");

    let (status, body) = switch(&app, ticket.id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fork_first"], true, "{body}");
    assert_eq!(body["push_to"], "bot/app", "{body}");
    let said = body["promote_refusal"].as_str().unwrap_or_default();
    assert!(said.contains("while it waits for review"), "{body}");
    let (status, body) = switch(&app, ticket.id, false).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fork_first"], false, "{body}");
    assert!(body.get("push_to").is_none(), "{body}");
    let (status, _) = switch(&app, 99, true).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Switched on, the ticket opens its pull request inside the fork, and once
/// it started the switch is refused.
#[tokio::test]
async fn a_switched_ticket_works_on_the_fork_and_stays_there() {
    let fake = Fake::with_project(
        "",
        "fork: bot/app
",
    )
    .await;
    let app = router(Arc::clone(&fake.svc), None);
    let ticket = fake.claim(1).await;
    let (status, _) = switch(&app, ticket.id, true).await;
    assert_eq!(status, StatusCode::OK);

    let stored = fake.svc.store.get(ticket.id).unwrap().unwrap();
    let ticket = fake.drive(stored).await;
    assert_eq!(ticket.state, crate::ticket::State::AwaitingReview);
    assert_eq!(ticket.pr().unwrap().repo, "bot/app");
    let (status, body) = switch(&app, ticket.id, false).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let said = body["error"].as_str().unwrap_or_default();
    assert!(said.contains("changes only before it starts"), "{body}");
    let (_, body) = call(&app, get(&format!("/api/tickets/{}", ticket.id))).await;
    assert!(body["promote_refusal"].is_null(), "{body}");
    assert!(body["fork_first_refusal"].is_string(), "{body}");
}

/// Without a fork there is nowhere to work first, and a fork issue always
/// works there.
#[tokio::test]
async fn refuses_to_switch_where_the_fork_cannot_change() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let ticket = fake.claim(1).await;
    let (status, body) = switch(&app, ticket.id, true).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("has no fork"),
        "{body}"
    );

    let project = "fork: bot/app\nintake: {labels: [a], fork_issues: true}\n";
    let fake = Fake::with_project("", project).await;
    let app = router(Arc::clone(&fake.svc), None);
    let ticket = fake.claim_fork(5).await;
    let (status, body) = switch(&app, ticket.id, false).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let said = body["error"].as_str().unwrap_or_default();
    assert!(said.contains("always works on the fork first"), "{body}");
    let (_, body) = call(&app, get(&format!("/api/tickets/{}", ticket.id))).await;
    assert_eq!(body["fork_first"], true, "{body}");
    assert!(body["fork_first_refusal"].is_string(), "{body}");
}

/// A ticket claimed to adopt a pull request stays upstream, as
/// `claim --promote` with an adoption mode is refused.
#[tokio::test]
async fn refuses_to_switch_a_ticket_claimed_to_adopt() {
    let fake = Fake::with_project("", "fork: bot/app\n").await;
    let app = router(Arc::clone(&fake.svc), None);
    let claim = r#"{"issue":"me/app#1","adopt_mode":"takeover"}"#;
    let (status, body) = call(&app, post("/api/tickets", claim)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["ticket"]["id"].as_i64().unwrap();
    let said = body["ticket"]["fork_first_refusal"]
        .as_str()
        .unwrap_or_default();
    assert!(said.contains("adopt a pull request"), "{body}");
    let (status, body) = switch(&app, id, true).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let said = body["error"].as_str().unwrap_or_default();
    assert!(said.contains("adopt a pull request"), "{body}");
}

/// A fork-first ticket waiting for review whose run no longer waits in a
/// review step: the view says so, as Promote would refuse it.
#[tokio::test]
async fn the_view_says_when_the_workflow_cannot_take_promote() {
    let fake = Fake::with_project("", "fork: bot/app\npromote: on_ready\n").await;
    let app = router(Arc::clone(&fake.svc), None);
    let ticket = fake.drive(fake.claim(1).await).await;
    let view = format!("/api/tickets/{}", ticket.id);
    let (_, body) = call(&app, get(&view)).await;
    assert!(body["promote_refusal"].is_null(), "{body}");
    let run = fake.svc.store.active_run(ticket.id).unwrap().unwrap();
    let cancelled = crate::workflow::plan::RunStatus::Cancelled;
    fake.svc
        .store
        .set_run_status(run.id, cancelled, None)
        .unwrap();
    let (_, body) = call(&app, get(&view)).await;
    let said = body["promote_refusal"].as_str().unwrap_or_default();
    assert!(
        said.contains("not waiting in a workflow's review step"),
        "{body}"
    );
    let promote = format!("/api/tickets/{}/promote", ticket.id);
    let (status, refused) = call(&app, post(&promote, "")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(refused["error"], body["promote_refusal"], "{refused}");
}

/// With `max_parallel: 0` the daemon's machine runs no ticket, so the page
/// counts it out as the scheduler does: an agent signed in only there
/// leaves the project paused. A host that said hello but was never checked
/// takes no work yet, and is not ready either.
#[tokio::test]
async fn the_places_follow_the_scheduler_with_no_slot_here() {
    let fake = Fake::new("").await;
    let hub = crate::host::Hub::new();
    let mut svc = (*fake.svc).clone();
    let mut settings = (*svc.settings).clone();
    settings.daemon.hosts.enabled = true;
    settings.daemon.max_parallel = 0;
    svc.settings = Arc::new(settings);
    svc.hub = Some(Arc::clone(&hub));
    let app = router(Arc::new(svc), None);
    let (_, info) = call(&app, get("/api/info")).await;
    let project = &info["projects"][0];
    assert_eq!(project["agent_places"]["profile:claude"], json!([]));
    assert_eq!(project["waiting_for_sign_in"], json!(["profile:claude"]));

    say_hello(&hub, "mac");
    let (_, info) = call(&app, get("/api/info")).await;
    let places = &info["projects"][0]["agent_places"]["profile:claude"];
    assert_eq!(places[0]["name"], "mac");
    assert_eq!(places[0]["ready"], false);
    assert_eq!(places[0]["detail"], "not checked yet");
    assert_eq!(
        info["projects"][0]["waiting_for_sign_in"],
        json!(["profile:claude"])
    );
}

/// At `max_parallel: 0` the page learns how many tickets the daemon's
/// machine is still finishing (those whose worktree is there), and whether
/// the daemon is paused. A host at 0 slots takes no new ticket, so it is no
/// place for the agent either.
#[tokio::test]
async fn the_page_says_what_a_machine_at_zero_is_finishing() {
    let fake = Fake::new("").await;
    let hub = crate::host::Hub::new();
    let app = at_zero_and_paused(&fake, &hub).await;
    say_hello(&hub, "mac");
    let (_, info) = call(&app, get("/api/info")).await;
    assert_eq!(info["daemon"]["finishing"], 1, "{:#}", info["daemon"]);
    assert_eq!(info["daemon"]["paused"], true);
    let places = &info["projects"][0]["agent_places"]["profile:claude"];
    assert_eq!(places, &json!([]), "mac at 0 takes no new ticket");
    let (_, policy) = call(&app, get("/api/settings/policy")).await;
    assert_eq!(policy["finishing"], 1);
    assert_eq!(policy["effective"]["paused"], true);
}

/// The page of a daemon at `max_parallel: 0`, paused, with host `mac` at 0
/// slots: ticket 1 has its worktree here, ticket 2 is on mac, and ticket 3
/// has not started.
async fn at_zero_and_paused(fake: &Fake, hub: &Arc<crate::host::Hub>) -> axum::Router {
    for number in 1..=3 {
        fake.forge.update_issue(number, |_| {});
        let mut ticket = fake.claim(number).await;
        match number {
            1 => ticket.worktree = Some("/work/1".into()),
            2 => {
                ticket.worktree = Some("/work/2".into());
                ticket.set_host(Some("mac"));
            }
            // Not started: tied to no machine.
            _ => {}
        }
        fake.svc.store.save(&mut ticket).unwrap();
    }
    let mut svc = (*fake.svc).clone();
    let mut settings = (*svc.settings).clone();
    settings.daemon.hosts.enabled = true;
    settings.daemon.max_parallel = 0;
    settings.daemon.paused = true;
    let mac = crate::settings::HostSettings {
        slots: 0,
        ..Default::default()
    };
    settings.daemon.hosts.hosts.insert("mac".into(), mac);
    svc.settings = Arc::new(settings);
    svc.hub = Some(Arc::clone(hub));
    router(Arc::new(svc), None)
}

/// Host `name` says hello to `hub`.
fn say_hello(hub: &crate::host::Hub, name: &str) {
    let hello = crate::host::protocol::Hello {
        protocol: 1,
        name: name.into(),
        instance: "i1".into(),
        root: "/root".into(),
        platform: "test".into(),
        version: "0".into(),
    };
    hub.hello(hello).unwrap();
}
