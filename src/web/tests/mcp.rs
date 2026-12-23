//! MCP servers on the page: the list, the form, the test, role links and
//! the catalog.

use super::{call, delete, get, post, put};
use crate::{testing::Fake, web::router};
use axum::http::StatusCode;
use serde_json::json;
use std::sync::Arc;

/// A stdio server that answers `initialize` and `tools/list`, then stays
/// up as a real server does.
fn answering_server() -> serde_json::Value {
    let script = r#"read a; echo '{"jsonrpc":"2.0","id":1,"result":{}}'; read b; read c; echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"fetch"},{"name":"search"}]}}'; sleep 30"#;
    json!({ "name": "Fetch", "transport": "stdio", "command": "sh", "args": ["-c", script] })
}

#[tokio::test]
async fn creates_links_and_deletes_a_server() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let mut spec = answering_server();
    spec["roles"] = json!(["qa-engineer"]);
    let (status, body) = call(&app, post("/api/mcp-servers", &spec.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], "fetch");
    assert_eq!(body["roles"], json!(["qa-engineer"]));
    assert_eq!(body["used_by"], json!(["role QA Engineer"]));
    relink_and_delete(&app).await;
}

/// Unlink `fetch` from the role's side, link it from the server's, and
/// delete it once no role uses it.
async fn relink_and_delete(app: &axum::Router) {
    let app = app.clone();
    let link = json!({ "servers": [] });
    let (status, role) = call(
        &app,
        put("/api/roles/qa-engineer/mcp-servers", &link.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{role}");
    assert_eq!(role["mcp_servers"], json!([]));
    let roles = json!({ "roles": ["code-reviewer"] });
    let (status, _) = call(
        &app,
        put("/api/mcp-servers/fetch/roles", &roles.to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, delete("/api/mcp-servers/fetch")).await;
    assert_eq!(status, StatusCode::CONFLICT, "a role uses it");
    let none = json!({ "roles": [] });
    call(&app, put("/api/mcp-servers/fetch/roles", &none.to_string())).await;
    let (status, _) = call(&app, delete("/api/mcp-servers/fetch")).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, get("/api/mcp-servers/fetch")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn refuses_an_invalid_server() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let bad = json!({ "name": "X", "transport": "http", "url": "http://mcp.example.test" });
    let (status, body) = call(&app, post("/api/mcp-servers", &bad.to_string())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"].as_str().unwrap().contains("https://"));
    let mut unknown_role = answering_server();
    unknown_role["roles"] = json!(["nope"]);
    let (status, _) = call(&app, post("/api/mcp-servers", &unknown_role.to_string())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, list) = call(&app, get("/api/mcp-servers")).await;
    assert_eq!(list, json!([]));
}

#[tokio::test]
async fn a_server_named_test_can_be_opened_changed_and_deleted() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let mut spec = answering_server();
    spec["name"] = json!("Test");
    let (status, body) = call(&app, post("/api/mcp-servers", &spec.to_string())).await;
    assert_eq!((status, &body["id"]), (StatusCode::OK, &json!("test")));
    let (status, body) = call(&app, get("/api/mcp-servers/test")).await;
    assert_eq!((status, &body["name"]), (StatusCode::OK, &json!("Test")));
    spec["args"] = json!(["-c", "true"]);
    let (status, body) = call(&app, put("/api/mcp-servers/test", &spec.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = call(&app, delete("/api/mcp-servers/test")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn tests_a_server_and_remembers_the_result() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let spec = answering_server().to_string();
    let (status, test) = call(&app, post("/api/mcp-test", &spec)).await;
    assert_eq!(status, StatusCode::OK, "{test}");
    assert_eq!(test["ok"], true, "{test}");
    assert_eq!(test["tools"], json!(["fetch", "search"]));
    assert!(
        test["millis"].as_u64().unwrap() < 10_000,
        "stopped once it answered"
    );

    call(&app, post("/api/mcp-servers", &spec)).await;
    let (_, test) = call(&app, post("/api/mcp-servers/fetch/test", "")).await;
    assert_eq!(test["ok"], true, "{test}");
    let (_, saved) = call(&app, get("/api/mcp-servers/fetch")).await;
    assert_eq!(saved["last_test"]["tools"], json!(["fetch", "search"]));
}

#[tokio::test]
async fn a_test_names_a_missing_secret_without_starting_anything() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let mut spec = answering_server();
    spec["env"] = json!({ "TOKEN": "${AMARU_NEVER_SET_TOKEN}" });
    let (_, test) = call(&app, post("/api/mcp-test", &spec.to_string())).await;
    assert_eq!(test["ok"], false);
    assert!(
        test["error"]
            .as_str()
            .unwrap()
            .contains("AMARU_NEVER_SET_TOKEN")
    );
    let (_, saved) = call(&app, post("/api/mcp-servers", &spec.to_string())).await;
    assert_eq!(saved["missing_secrets"], json!(["AMARU_NEVER_SET_TOKEN"]));
}

#[tokio::test]
async fn adds_a_catalog_entry_with_its_secret_and_roles() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, catalog) = call(&app, get("/api/mcp-catalog")).await;
    let keys: Vec<&str> = catalog
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["key"].as_str().unwrap())
        .collect();
    assert!(keys.contains(&"context7") && keys.contains(&"github"));

    let setup = json!({ "secrets": { "CONTEXT7_API_KEY": "ctx7sk-made-up" }, "roles": ["software-architect"] });
    let (status, body) = call(&app, post("/api/mcp-catalog/context7", &setup.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["catalog"], "context7");
    assert_eq!(body["headers"]["CONTEXT7_API_KEY"], "${CONTEXT7_API_KEY}");
    assert!(
        !body.to_string().contains("ctx7sk-made-up"),
        "no secret value"
    );
    assert_eq!(body["roles"], json!(["software-architect"]));
    let (_, secrets) = call(&app, get("/api/secrets")).await;
    assert!(secrets.to_string().contains("CONTEXT7_API_KEY"));

    // A catalog server keeps its address.
    let mut moved = body.clone();
    moved["url"] = json!("https://elsewhere.example.test/mcp");
    let (status, _) = call(
        &app,
        put("/api/mcp-servers/context7", &spec_of(&moved).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

/// The spec fields of a server view, as the page sends them back.
fn spec_of(view: &serde_json::Value) -> serde_json::Value {
    let fields = [
        "name",
        "description",
        "transport",
        "command",
        "args",
        "url",
        "env",
        "headers",
        "docs_url",
        "enabled",
    ];
    let spec: serde_json::Map<_, _> = fields
        .iter()
        .map(|f| ((*f).to_owned(), view[*f].clone()))
        .collect();
    json!(spec)
}

#[tokio::test]
async fn a_catalog_entry_needs_its_required_secret() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    // GH_TOKEN may be set where the tests run; an unknown secret is refused
    // either way.
    let setup = json!({ "secrets": { "OTHER": "x" } });
    let (status, _) = call(&app, post("/api/mcp-catalog/github", &setup.to_string())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = call(&app, post("/api/mcp-catalog/nope", "{}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, list) = call(&app, get("/api/mcp-servers")).await;
    assert_eq!(list, json!([]));
}

#[tokio::test]
async fn with_wanaku_each_change_reaches_its_forward_and_the_page_says_how() {
    let dir = tempfile::tempdir().unwrap();
    let hub = simhub::Simhub::start(dir.path()).await.unwrap();
    let fake = Fake::with_wanaku_at(&hub.wanaku_url()).await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, info) = call(&app, get("/api/info")).await;
    assert_eq!(info["wanaku"], json!({ "ui_port": 8080, "ui_url": null }));

    let docs = json!({ "name": "Docs", "transport": "http", "url": "https://docs.example.test/mcp",
                       "headers": { "X-Team": "a" } });
    let (status, body) = call(&app, post("/api/mcp-servers", &docs.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["gateway"]["state"], "available");
    let forward = &hub.forwards()["docs"];
    assert_eq!(forward["labels"]["wanaku.forward_headers"], "X-Team");

    let mut off = docs.clone();
    off["enabled"] = json!(false);
    let (status, body) = call(&app, put("/api/mcp-servers/docs", &off.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["gateway"]["state"], "disabled");
    assert!(!hub.forwards().contains_key("docs"));
    let (status, _) = call(&app, put("/api/mcp-servers/docs", &docs.to_string())).await;
    assert_eq!(status, StatusCode::OK);
    assert!(hub.forwards().contains_key("docs"));
    let (status, _) = call(&app, delete("/api/mcp-servers/docs")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(hub.forwards().is_empty());
    hub.check_no_unknown().unwrap();
}

#[tokio::test]
async fn with_wanaku_a_stdio_server_is_saved_and_the_page_says_it_reaches_no_agent() {
    let dir = tempfile::tempdir().unwrap();
    let hub = simhub::Simhub::start(dir.path()).await.unwrap();
    let fake = Fake::with_wanaku_at(&hub.wanaku_url()).await;
    let app = router(Arc::clone(&fake.svc), None);
    let (status, body) = call(
        &app,
        post("/api/mcp-servers", &answering_server().to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["gateway"]["state"], "unsupported");
    assert!(hub.forwards().is_empty());
    hub.check_no_unknown().unwrap();
}

#[tokio::test]
async fn without_wanaku_the_page_has_no_link_and_no_gateway() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let (_, info) = call(&app, get("/api/info")).await;
    assert_eq!(info["wanaku"], json!(null));
    let (_, body) = call(
        &app,
        post("/api/mcp-servers", &answering_server().to_string()),
    )
    .await;
    assert!(body.get("gateway").is_none(), "{body}");
}
