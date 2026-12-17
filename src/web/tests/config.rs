//! Settings changed on the page: runtimes, projects, policy, secrets and
//! the first setup.

use super::{call, delete, get, post, put};
use crate::{testing::Fake, web::router};
use axum::http::StatusCode;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn adds_a_runtime_and_a_project_that_apply_at_once() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let runtime = json!({"name": "codex", "driver": "codex", "args": ["--full-auto"]});
    let (status, body) = call(&app, post("/api/runtimes", &runtime.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["runtime"]["command"], "codex");
    let (_, list) = call(&app, get("/api/runtimes")).await;
    let sources: Vec<(&str, &str)> = list["configured"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["name"].as_str().unwrap(), r["source"].as_str().unwrap()))
        .collect();
    assert!(sources.contains(&("codex", "web")) && sources.contains(&("claude", "file")));
    add_project(&app).await;
    let (status, _) = call(&app, delete("/api/runtimes/codex")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(&app, delete("/api/projects/me/web")).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, delete("/api/runtimes/codex")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn changes_a_runtimes_arguments_and_keeps_its_environment() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let runtime =
        json!({"name": "codex", "driver": "codex", "env": {"OPENAI_BASE_URL": "https://proxy"}});
    let (status, body) = call(&app, post("/api/runtimes", &runtime.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let change = json!({"driver": "codex", "args": ["--full-auto", " ", "-c", "model_reasoning_effort=high"]});
    let (status, body) = call(&app, put("/api/runtimes/codex", &change.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["runtime"]["args"],
        json!(["--full-auto", "-c", "model_reasoning_effort=high"])
    );
    let (_, list) = call(&app, get("/api/runtimes")).await;
    let codex = list["configured"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "codex")
        .unwrap();
    assert_eq!(codex["config"]["args"].as_array().unwrap().len(), 3);
    assert_eq!(codex["config"]["env_names"], json!(["OPENAI_BASE_URL"]));
    // The file's runtime cannot be changed here.
    let (status, _) = call(&app, put("/api/runtimes/claude", &change.to_string())).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn sets_changes_and_removes_an_opencode_endpoint() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let endpoint = json!({"url": "http://llm.lab:8000/v1", "key_env": "LLM_API_KEY", "models": ["qwen3-coder"]});
    let runtime = json!({"name": "local", "driver": "opencode", "endpoint": endpoint});
    let (status, body) = call(&app, post("/api/runtimes", &runtime.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, local) = call(&app, get("/api/runtimes/local")).await;
    let shown = json!({"url": "http://llm.lab:8000/v1", "key_env": "LLM_API_KEY", "models": ["qwen3-coder"], "provider": "custom"});
    assert_eq!(local["config"]["endpoint"], shown);
    // Changing the arguments keeps the endpoint.
    let args = json!({"driver": "opencode", "args": ["--auto"]});
    let (status, body) = call(&app, put("/api/runtimes/local", &args.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["runtime"]["endpoint"], shown);
    // A bad one is refused, and the stored one stays.
    let bad = json!({"driver": "opencode", "endpoint": {"url": "llm", "models": ["m"]}});
    let (status, _) = call(&app, put("/api/runtimes/local", &bad.to_string())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (_, local) = call(&app, get("/api/runtimes/local")).await;
    assert_eq!(local["config"]["endpoint"], shown);
    let removed = json!({"driver": "opencode", "endpoint": null});
    let (status, body) = call(&app, put("/api/runtimes/local", &removed.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, local) = call(&app, get("/api/runtimes/local")).await;
    assert!(local["config"]["endpoint"].is_null());
}

/// Add `me/web` on the `codex` runtime; the file's own entries stay.
async fn add_project(app: &axum::Router) {
    let project = json!({"repo": "me/web", "agent": "codex", "intake": {"labels": ["amaru"]}});
    let (status, body) = call(app, post("/api/projects", &project.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, info) = call(app, get("/api/info")).await;
    let web = info["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["repo"] == "me/web")
        .unwrap();
    assert_eq!(web["source"], "web");
    assert_eq!(info["setup_needed"], false);
    // The daemon file's own entries are changed in the file.
    let mine = json!({"repo": "me/app", "agent": "codex", "intake": {"labels": ["x"]}});
    let (status, _) = call(app, put("/api/projects/me/app", &mine.to_string())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(app, delete("/api/runtimes/claude")).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

/// The agent new tickets of `me/web` get, as the page shows it.
async fn web_agent(app: &axum::Router) -> String {
    let (_, info) = call(app, get("/api/info")).await;
    let web = info["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["repo"] == "me/web")
        .unwrap();
    web["agent"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_new_project_agent_replaces_the_one_chosen_for_it() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let runtime = json!({"name": "codex", "driver": "codex"});
    let (status, body) = call(&app, post("/api/runtimes", &runtime.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    add_project(&app).await;
    let choose = json!({"repo": "me/web", "agent": "claude"});
    let (status, body) = call(&app, post("/api/projects/agent", &choose.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(web_agent(&app).await, "claude");
    // Saving other settings keeps the choice.
    let same = json!({"repo": "me/web", "agent": "codex", "intake": {"labels": ["amaru", "more"]}});
    let (status, body) = call(&app, put("/api/projects/me/web", &same.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(web_agent(&app).await, "claude");
    // A new agent replaces it.
    let other = json!({"repo": "me/web", "agent": "other", "intake": {"labels": ["amaru"]}});
    let (status, body) = call(&app, put("/api/projects/me/web", &other.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(web_agent(&app).await, "other");
}

/// `me/web` on `claude`, with `codex` chosen for it: what its tickets get,
/// whatever the fallback agent says. codex's default sign-in is open to any
/// project.
async fn chosen_codex_project(app: &axum::Router) {
    let project = json!({"repo": "me/web", "agent": "claude", "intake": {"labels": ["amaru"]}});
    let (status, body) = call(app, post("/api/projects", &project.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let runtime = json!({"name": "codex", "driver": "codex"});
    call(app, post("/api/runtimes", &runtime.to_string())).await;
    let choose = json!({"repo": "me/web", "agent": "codex"});
    let (status, body) = call(app, post("/api/projects/agent", &choose.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Save `me/web` on `agent`, refusing accounts open to any project.
async fn save_strict(app: &axum::Router, agent: &str) -> (StatusCode, serde_json::Value) {
    let strict = json!({
        "repo": "me/web", "agent": agent, "own_accounts_only": true,
        "intake": {"labels": ["amaru"]},
    });
    call(app, put("/api/projects/me/web", &strict.to_string())).await
}

#[tokio::test]
async fn checks_the_account_of_the_agent_chosen_for_the_project() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    chosen_codex_project(&app).await;
    // The fallback agent stays claude, so codex stays chosen and is checked.
    let (status, body) = save_strict(&app, "claude").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body["error"].as_str().unwrap().contains("codex"), "{body}");
    assert_eq!(web_agent(&app).await, "codex");
}

#[tokio::test]
async fn a_new_fallback_agent_is_checked_instead_of_the_chosen_one() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    chosen_codex_project(&app).await;
    let only_web = json!({"projects": ["me/web"]}).to_string();
    let (status, body) = call(&app, put("/api/accounts/default:other/projects", &only_web)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The save drops codex, so only other, limited to me/web, is checked.
    let (status, body) = save_strict(&app, "other").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(web_agent(&app).await, "other");
}

#[tokio::test]
async fn rejects_invalid_projects() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    for body in [
        json!({"repo": "nope", "agent": "claude", "intake": {"labels": ["a"]}}),
        json!({"repo": "me/x", "agent": "ghost", "intake": {"labels": ["a"]}}),
        json!({"repo": "me/x", "agent": "claude"}),
        json!({"repo": "me/x", "agent": "claude", "intake": {"labels": ["a"]}, "typo": 1}),
    ] {
        let (status, _) = call(&app, post("/api/projects", &body.to_string())).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
    let body = json!({"repo": "me/other", "agent": "claude", "intake": {"labels": ["a"]}});
    let (status, _) = call(&app, put("/api/projects/me/x", &body.to_string())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn saves_the_plan_and_effort_the_editor_sends() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    // A web project to edit, as the editor's PUT would send it.
    let base = json!({"repo": "me/web", "agent": "claude", "intake": {"labels": ["amaru"]}});
    let (status, body) = call(&app, post("/api/projects", &base.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // An adaptive plan with no triage agent is refused, as validate_effort does.
    let bad = json!({
        "repo": "me/web", "agent": "claude", "intake": {"labels": ["amaru"]},
        "plan": "adaptive",
    });
    let (status, body) = call(&app, put("/api/projects/me/web", &bad.to_string())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body["error"].as_str().unwrap().contains("triage"), "{body}");
    // With a triage agent it saves, and /api/info returns the plan and effort.
    let good = json!({
        "repo": "me/web", "agent": "claude", "intake": {"labels": ["amaru"]},
        "plan": "adaptive",
        "effort": {"default": "balanced", "max": "max", "escalate": true, "triage": "claude"},
    });
    let (status, body) = call(&app, put("/api/projects/me/web", &good.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, info) = call(&app, get("/api/info")).await;
    let web = info["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["repo"] == "me/web")
        .unwrap();
    assert_eq!(web["plan"], "adaptive");
    assert_eq!(web["effort"]["triage"], "claude");
    assert_eq!(web["effort"]["escalate"], true);
}

#[tokio::test]
async fn edits_the_policy_but_not_the_file_keys() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, policy) = call(&app, get("/api/settings/policy")).await;
    assert!(
        policy["file_keys"]
            .as_array()
            .unwrap()
            .contains(&json!("poll_interval"))
    );
    let (status, _) = call(
        &app,
        put("/api/settings/policy", r#"{"poll_interval":"5m"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, body) = call(&app, put("/api/settings/policy", r#"{"max_parallel":1}"#)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["effective"]["max_parallel"], 1);
    let (_, info) = call(&app, get("/api/info")).await;
    assert_eq!(info["max_parallel"], 1);
}

#[tokio::test]
async fn never_returns_secret_values() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (status, _) = call(
        &app,
        put("/api/secrets/WEB_TEST_SECRET", r#"{"value":"s3cr3t"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, put("/api/secrets/PATH", r#"{"value":"/x"}"#)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (_, list) = call(&app, get("/api/secrets")).await;
    assert_eq!(list["secrets"][0]["name"], "WEB_TEST_SECRET");
    assert!(!list.to_string().contains("s3cr3t"));
    let (status, _) = call(&app, delete("/api/secrets/WEB_TEST_SECRET")).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, delete("/api/secrets/WEB_TEST_SECRET")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn finishes_the_setup_once() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, state) = call(&app, get("/api/setup")).await;
    // The test daemon has a project, so it needs no setup.
    assert_eq!(state["needed"], false);
    assert!(state["completed_at"].is_null());
    let (status, _) = call(&app, post("/api/setup/complete", r#"{"how":"later"}"#)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (_, first) = call(&app, post("/api/setup/complete", r#"{"how":"skipped"}"#)).await;
    let (_, again) = call(&app, post("/api/setup/complete", r#"{"how":"finished"}"#)).await;
    assert_eq!(first, again);
    for bad in [
        "bad",
        "../user",
        "me//app",
        "me/app%3Fx=1",
        "%7Bowner%7D/%7Brepo%7D",
    ] {
        let (status, _) = call(&app, get(&format!("/api/setup/repo?name={bad}"))).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
}

/// The page looks a repository up before it makes a project of it.
#[tokio::test]
async fn looks_a_repository_up() {
    let fake = Fake::new("").await;
    fake.forge.state().unreadable_repos = vec!["me/hidden".into()];
    let app = router(Arc::clone(&fake.svc), None);
    let (status, found) = call(&app, get("/api/setup/repo?name=me/app")).await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["repo"], "me/app");
    assert_eq!(found["default_branch"], "main");
    assert_eq!(found["permission"], "WRITE");
    assert_eq!(found["private"], false);
    let (status, error) = call(&app, get("/api/setup/repo?name=me/hidden")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(error["error"].as_str().unwrap().contains("404"), "{error}");
}

/// The access check runs on demand, answers with its checks, and the
/// project card then shows them; before any check it shows none.
#[tokio::test]
async fn checks_a_projects_access_and_keeps_the_report() {
    let fake = Fake::new("").await;
    fake.forge.state().pushable_repos = vec!["else/app".into()];
    let app = router(Arc::clone(&fake.svc), None);
    let access = |info: &serde_json::Value| {
        info["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["repo"] == "me/app")
            .unwrap()["access"]
            .clone()
    };
    let (_, info) = call(&app, get("/api/info")).await;
    assert!(access(&info).is_null(), "{info}");
    let (status, report) = call(&app, post("/api/projects/me/app/access", "")).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let checks = report["checks"].as_array().unwrap();
    let push = checks.iter().find(|c| c["id"] == "github:push").unwrap();
    assert_eq!(push["status"], "fail", "{report}");
    assert!(report["checked_at"].as_str().is_some());
    let (_, info) = call(&app, get("/api/info")).await;
    assert_eq!(access(&info), report);
    // A repository that is not a project is not checked.
    let (status, _) = call(&app, post("/api/projects/me/else/access", "")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // It is an action: it needs the header.
    let request = axum::http::Request::post("/api/projects/me/app/access")
        .body(axum::body::Body::empty())
        .unwrap();
    let (status, _) = call(&app, request).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// The project card's access: what `/api/info` shows for `repo`.
async fn shown_access(app: &axum::Router, repo: &str) -> serde_json::Value {
    let (_, info) = call(app, get("/api/info")).await;
    info["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["repo"] == repo)
        .unwrap()["access"]
        .clone()
}

fn web_project(labels: &[&str]) -> String {
    json!({"repo": "me/web", "agent": "claude", "intake": {"labels": labels}}).to_string()
}

fn push_status(report: &serde_json::Value) -> String {
    let checks = report["checks"].as_array().unwrap();
    let push = checks.iter().find(|c| c["id"] == "github:push").unwrap();
    push["status"].as_str().unwrap().to_owned()
}

/// A check of the old settings that ends after the project was saved again
/// and checked anew does not replace the new report.
#[tokio::test]
async fn a_slow_check_of_old_settings_does_not_replace_a_newer_one() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (status, body) = call(&app, post("/api/projects", &web_project(&["a"]))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The first check waits at the gate, as a Jira that does not answer.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    fake.forge.state().access_gate = Some(Arc::clone(&gate));
    let slow = tokio::spawn({
        let app = app.clone();
        async move { call(&app, post("/api/projects/me/web/access", "")).await }
    });
    while fake.forge.state().access_waits == 0 {
        tokio::task::yield_now().await;
    }
    // The project changes and its new check passes.
    fake.forge.state().access_gate = None;
    let (status, _) = call(&app, put("/api/projects/me/web", &web_project(&["b"]))).await;
    assert_eq!(status, StatusCode::OK);
    let (_, fresh) = call(&app, post("/api/projects/me/web/access", "")).await;
    assert_eq!(push_status(&fresh), "ok", "{fresh}");
    // Then the old check ends, and fails.
    fake.forge.state().pushable_repos = vec!["else/app".into()];
    gate.add_permits(1);
    let (status, late) = slow.await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(push_status(&late), "fail", "{late}");
    assert_eq!(shown_access(&app, "me/web").await, fresh);
}

/// A report describes the settings it checked: a save, a removal or a new
/// secret drops it, so the card never shows an old result as current.
#[tokio::test]
async fn a_report_goes_once_its_project_changes() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let check = || post("/api/projects/me/web/access", "");
    call(&app, post("/api/projects", &web_project(&["a"]))).await;
    call(&app, check()).await;
    assert!(!shown_access(&app, "me/web").await.is_null());
    call(&app, put("/api/projects/me/web", &web_project(&["b"]))).await;
    assert!(shown_access(&app, "me/web").await.is_null(), "saved");
    call(&app, check()).await;
    let (status, _) = call(&app, put("/api/secrets/JIRA_TOKEN", r#"{"value":"t"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(shown_access(&app, "me/web").await.is_null(), "new secret");
    call(&app, check()).await;
    call(&app, delete("/api/projects/me/web")).await;
    call(&app, post("/api/projects", &web_project(&["b"]))).await;
    assert!(shown_access(&app, "me/web").await.is_null(), "added again");
}
