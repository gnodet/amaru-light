use super::*;
use crate::db::RecordCost;
use crate::testing::Fake;

/// me/app (configured): an `Engineer` turn and a bare runtime turn;
/// me/gone (not configured): one `Engineer` turn.
fn seed(fake: &Fake) {
    let store = &fake.svc.store;
    let spec = crate::agents::ProfileSpec {
        name: "Engineer".into(),
        role: "senior-software-engineer".into(),
        runtime: "claude".into(),
        model: None,
        reasoning_effort: None,
        account: None,
        resources: vec![],
        mcp_servers: vec![],
    };
    let eng = store.create_profile(&spec).unwrap();
    let rows = [
        ("me/app", Some(eng.key.clone()), Some("opus"), 0.40),
        ("me/app", None, None, 0.10),
        ("me/gone", Some(eng.key.clone()), Some("opus"), 1.00),
    ];
    for (repo, agent_profile, model, usd) in rows {
        store
            .record_cost(&RecordCost {
                repo: repo.into(),
                runtime: "claude".into(),
                agent_profile,
                model: model.map(Into::into),
                cost_usd: Some(usd),
                ..RecordCost::default()
            })
            .unwrap();
    }
}

fn total(rows: &Value) -> f64 {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|r| r["total_cost_usd"].as_f64().unwrap())
        .sum()
}

#[tokio::test]
async fn breaks_all_costs_down() {
    let fake = Fake::new("").await;
    seed(&fake);
    let app = router(Arc::clone(&fake.svc), None);
    let (status, body) = call(&app, get("/api/costs")).await;
    assert_eq!(status, StatusCode::OK);
    for key in [
        "summary",
        "by_project",
        "by_profile",
        "by_model",
        "by_runtime",
    ] {
        assert!(body.get(key).is_some(), "no {key} in {body}");
    }
    let projects: Vec<_> = body["by_project"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap())
        .collect();
    assert_eq!(projects, ["me/gone", "me/app"]);
    let profiles = body["by_profile"].as_array().unwrap();
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[0]["profile_id"], "engineer");
    assert_eq!(profiles[0]["name"], "Engineer");
    assert_eq!(profiles[0]["session_count"], 2);
    assert_eq!(profiles[1]["profile_id"], Value::Null);
    let sum = body["summary"]["total_cost_usd"].as_f64().unwrap();
    assert!((sum - 1.50).abs() < 1e-9);
    assert!((total(&body["by_profile"]) - sum).abs() < 1e-9);
}

#[tokio::test]
async fn filters_costs_by_project() {
    let fake = Fake::new("").await;
    seed(&fake);
    let app = router(Arc::clone(&fake.svc), None);
    let (status, body) = call(&app, get("/api/costs?project=me/app&period=all")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["by_project"].as_array().unwrap().len(), 1);
    assert_eq!(body["by_project"][0]["key"], "me/app");
    let sum = body["summary"]["total_cost_usd"].as_f64().unwrap();
    assert!((sum - 0.50).abs() < 1e-9);
    assert!((total(&body["by_profile"]) - sum).abs() < 1e-9);
    assert!((total(&body["by_model"]) - sum).abs() < 1e-9);
    assert!((total(&body["by_runtime"]) - sum).abs() < 1e-9);
    assert_eq!(body["by_profile"].as_array().unwrap().len(), 2);
    assert_eq!(body["by_model"].as_array().unwrap().len(), 2);

    // A project that is no longer configured keeps its costs.
    let (status, body) = call(&app, get("/api/costs?project=me%2Fgone")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["summary"]["session_count"], 1);
    assert_eq!(body["by_profile"][0]["name"], "Engineer");
}

#[tokio::test]
async fn refuses_a_bad_project_or_period() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    for query in [
        "project=nope",
        "project=me/",
        "project=/app",
        "project=a/b/c",
        "period=year",
    ] {
        let (status, body) = call(&app, get(&format!("/api/costs?{query}"))).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}");
        assert!(body["error"].as_str().is_some());
    }
}
