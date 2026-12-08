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
    let (status, _) = call(&app, get("/api/setup/repo?name=bad")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}
