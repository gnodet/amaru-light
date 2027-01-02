//! What the page reads of reviews: the Reviews tab, the Tickets list without
//! them, and the rounds of one.

use super::*;

const ON_A_LINE: &str = r#"{"contract":2,"outcome":"completed","summary":"It breaks","outputs":{"verdict":"comment","comments":[
    {"path":"parser.txt","line":1,"body":"This never ends"}]}}"#;

/// A review of pull request 300 that posted a round, and a ticket for issue 4.
/// The review's id.
async fn reviewed_and_worked_on(fake: &Fake, app: &Router) -> i64 {
    fake.verdicts(&[ON_A_LINE]);
    fake.push_pull(300, "parser.txt", "new").await;
    let body = r#"{"issue":"me/app#300","review":true}"#;
    let (status, claimed) = call(app, post("/api/tickets", body)).await;
    assert_eq!(status, StatusCode::CREATED, "{claimed}");
    let review = claimed["ticket"]["id"].as_i64().unwrap();
    let ticket = fake.svc.store.get(review).unwrap().unwrap();
    fake.drive(ticket).await;
    call(app, post("/api/tickets", r#"{"issue":"me/app#4"}"#)).await;
    review
}

#[tokio::test]
async fn lists_reviews_apart_with_their_rounds() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    let review = reviewed_and_worked_on(&fake, &app).await;

    let (_, reviews) = call(&app, get("/api/tickets?page=1&goal=review")).await;
    assert_eq!(reviews["total"], 1);
    let (_, others) = call(&app, get("/api/tickets?page=1&not_goal=review")).await;
    assert_eq!(others["total"], 1);
    assert_eq!(others["tickets"][0]["goal"], "implement");
    let (_, all) = call(&app, get("/api/tickets?page=1")).await;
    assert_eq!(all["total"], 2, "the default does not change");
    let (_, counts) = call(&app, get("/api/tickets/counts?not_goal=review")).await;
    assert_eq!(counts["total"], 1, "{counts}");
    let (status, _) = call(&app, get("/api/tickets?page=1&not_goal=nothing")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (_, one) = call(&app, get(&format!("/api/tickets/{review}"))).await;
    assert_eq!(one["pr_review"]["author"], "contributor");
    let round = &one["pr_review"]["rounds"][0];
    assert_eq!(
        (round["round"].as_u64(), round["lines"].as_u64()),
        (Some(1), Some(1))
    );
    assert_eq!(round["verdict"], "comment");
    let url = round["url"].as_str().unwrap();
    assert!(url.contains("pullrequestreview"), "{url}");
    assert_eq!(one["pull_owners"], json!([]));
    assert!(others["tickets"][0].get("pr_review").is_none());
}

#[tokio::test]
async fn counts_the_reviews_or_the_other_tickets() {
    let fake = Fake::new("").await;
    let app = router(Arc::clone(&fake.svc), None);
    reviewed_and_worked_on(&fake, &app).await;

    let (_, reviews) = call(&app, get("/api/tickets/counts?goal=review")).await;
    assert_eq!(reviews["total"], 1, "{reviews}");
    let (_, others) = call(&app, get("/api/tickets/counts?not_goal=review")).await;
    assert_eq!(others["total"], 1, "{others}");
    let (_, all) = call(&app, get("/api/tickets/counts")).await;
    assert_eq!(all["total"], 2, "{all}");
    let (status, _) = call(&app, get("/api/tickets/counts?goal=nothing")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}
