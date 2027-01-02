use super::*;
use crate::{
    forge::{FeedbackKind, ReviewState},
    testing::Fake,
    ticket::{Promotion, State},
};

fn note(body: &str) -> Feedback {
    Feedback {
        id: "line-7".into(),
        kind: FeedbackKind::LineComment,
        author: "ana".into(),
        author_is_bot: false,
        body: body.into(),
        path: Some("src/lib.rs".into()),
        line: Some(3),
        node_id: None,
        thread_node_id: None,
        outdated: None,
        thread_root: None,
        thread_resolved: false,
        on_pr: None,
        ci_run: None,
        review: Some(ReviewState::Approved),
        url: Some("https://github.com/me/app/pull/9#discussion_r7".into()),
        written_at: None,
    }
}

/// A ticket whose pull request is open, with a note, and the note's id.
async fn with_note(fake: &Fake) -> (Ticket, i64) {
    let mut ticket = fake.claim(1).await;
    ticket.work_on_pull(9);
    ticket.state = State::AwaitingReview;
    let store = &fake.svc.store;
    store.save(&mut ticket).unwrap();
    let notes = [note("Rename it\n\nIt is odd")];
    store.add_follow_ups(ticket.id, 9, &notes).unwrap();
    let id = store.follow_ups(ticket.id).unwrap()[0].id;
    (ticket, id)
}

fn status(fake: &Fake, ticket: &Ticket) -> FollowUpStatus {
    fake.svc.store.follow_ups(ticket.id).unwrap()[0].status
}

#[tokio::test]
async fn opens_one_issue_that_says_where_the_note_is_from() {
    let fake = Fake::new("").await;
    let (ticket, id) = with_note(&fake).await;
    let asked = (" Rename\n it ", "web");
    let issue = open_follow_up_issue(&fake.svc, ticket.id, id, asked).await;
    assert_eq!(issue.unwrap().name, "me/app#501");
    let again = open_follow_up_issue(&fake.svc, ticket.id, id, asked).await;
    assert!(again.unwrap_err().to_string().contains("decided about"));
    let opened = fake.forge.state().opened_issues.clone();
    assert_eq!(opened.len(), 1);
    let (title, body) = &opened[0];
    assert_eq!(title, "Rename it");
    for part in [
        "> Rename it\n>\n> It is odd\n",
        "ana wrote this on `src/lib.rs:3`",
        "https://github.com/me/app/pull/9\n",
        "#discussion_r7",
    ] {
        assert!(body.contains(part), "{part}: {body}");
    }
    let kept = fake.svc.store.follow_ups(ticket.id).unwrap().remove(0);
    assert_eq!(kept.status, FollowUpStatus::Issue);
    assert_eq!(kept.issue.as_deref(), Some("me/app#501"));
    let last = fake.svc.store.events(ticket.id, 0).unwrap().pop().unwrap();
    assert_eq!(
        (last.kind.as_str(), &last.payload["by"]),
        ("FOLLOW_UP", &json!("web"))
    );
}

/// The pull request that the issue for the note names, once the ticket works on
/// #12 instead of #9. An `older` build kept the note without its pull request.
async fn named_after_a_second_pull_request(older: bool) -> String {
    let fake = Fake::new("").await;
    let (mut ticket, id) = with_note(&fake).await;
    if older {
        let path = fake.svc.settings.state_dir().join("amaru.db");
        let db = rusqlite::Connection::open(path).unwrap();
        let forget = "UPDATE follow_ups SET pr_number = NULL";
        assert_eq!(db.execute(forget, []).unwrap(), 1);
    }
    ticket.work_on_pull(12);
    fake.svc.store.save(&mut ticket).unwrap();
    let issue = open_follow_up_issue(&fake.svc, ticket.id, id, ("Rename", "web")).await;
    assert_eq!(issue.unwrap().name, "me/app#501");
    let body = fake.forge.state().opened_issues[0].1.clone();
    let line = body.lines().find_map(|l| l.strip_prefix("Pull request: "));
    line.expect(&body).to_owned()
}

#[tokio::test]
async fn an_issue_names_the_pull_request_its_note_was_left_on() {
    let pull = |n: u64| format!("https://github.com/me/app/pull/{n}");
    assert_eq!(named_after_a_second_pull_request(false).await, pull(9));
    assert_eq!(named_after_a_second_pull_request(true).await, pull(12));
}

/// A note left on the pull request inside the fork names it there, before
/// and after the promotion that replaced it upstream.
#[tokio::test]
async fn an_issue_names_the_pull_request_inside_the_fork() {
    let fake = Fake::new("").await;
    let (mut ticket, _) = with_note(&fake).await;
    ticket.impl_data_mut_or_err().unwrap().fork_first = true;
    ticket.push_to = Some("bot/app".into());
    let note = fake.svc.store.follow_ups(ticket.id).unwrap().remove(0);
    let fork_pull = "https://github.com/bot/app/pull/9\n";
    let body = issue_body(&fake.svc, &ticket, &note);
    assert!(body.contains(fork_pull), "{body}");
    ticket.impl_data_mut_or_err().unwrap().promotion = Some(Box::new(Promotion {
        fork_pr: 9,
        upstream_pr: Some(12),
        ..Promotion::default()
    }));
    ticket.work_on_pull(12);
    let body = issue_body(&fake.svc, &ticket, &note);
    assert!(body.contains(fork_pull), "{body}");
}

#[tokio::test]
async fn an_issue_says_that_its_review_was_dismissed() {
    let fake = Fake::new("").await;
    let (ticket, _) = with_note(&fake).await;
    let mut note = fake.svc.store.follow_ups(ticket.id).unwrap().remove(0);
    note.feedback.review = Some(ReviewState::Dismissed);
    let body = issue_body(&fake.svc, &ticket, &note);
    assert!(body.contains("that was dismissed since"), "{body}");
    assert!(!body.contains("approving"), "{body}");
}

#[tokio::test]
async fn gives_the_note_back_when_the_tracker_refuses() {
    let fake = Fake::new("").await;
    let (ticket, id) = with_note(&fake).await;
    fake.forge.state().create_issue_error = Some("no token".into());
    let refused = open_follow_up_issue(&fake.svc, ticket.id, id, ("Rename", "web")).await;
    assert!(format!("{:#}", refused.unwrap_err()).contains("no token"));
    assert_eq!(status(&fake, &ticket), FollowUpStatus::Open);
    let long = "x".repeat(MAX_ISSUE_TITLE + 1);
    for title in [" \n", long.as_str()] {
        let refused = open_follow_up_issue(&fake.svc, ticket.id, id, (title, "web")).await;
        assert!(refused.unwrap_err().to_string().contains("title"));
    }
}

#[tokio::test]
async fn fixes_only_in_an_open_pull_request() {
    let fake = Fake::new("").await;
    let (mut ticket, id) = with_note(&fake).await;
    ticket.state = State::Done;
    fake.svc.store.save(&mut ticket).unwrap();
    let refused = fix_follow_up(&fake.svc, ticket.id, id, "web").unwrap_err();
    assert!(refused.to_string().contains("not open any more"));
    assert_eq!(status(&fake, &ticket), FollowUpStatus::Open);
    dismiss_follow_up(&fake.svc, ticket.id, id, "web").unwrap();
    assert_eq!(status(&fake, &ticket), FollowUpStatus::Dismissed);
    assert!(dismiss_follow_up(&fake.svc, ticket.id, id, "web").is_err());
}

/// The pull request merged before the round that was asked for: a person can
/// still make an issue of the note.
#[tokio::test]
async fn a_fix_that_comes_no_more_is_decided_again() {
    let fake = Fake::new("").await;
    let (mut ticket, id) = with_note(&fake).await;
    fix_follow_up(&fake.svc, ticket.id, id, "web").unwrap();
    assert!(dismiss_follow_up(&fake.svc, ticket.id, id, "web").is_err());
    ticket.state = State::Done;
    fake.svc.store.save(&mut ticket).unwrap();
    let note = fake.svc.store.follow_ups(ticket.id).unwrap().remove(0);
    assert_eq!(follow_up_status(&ticket, &note), FollowUpStatus::Open);
    let issue = open_follow_up_issue(&fake.svc, ticket.id, id, ("Rename", "web")).await;
    assert_eq!(issue.unwrap().name, "me/app#501");
    assert_eq!(status(&fake, &ticket), FollowUpStatus::Issue);
    // One whose round is over stays as it is.
    ticket.handled_feedback.push(note.feedback.id.clone());
    assert_eq!(follow_up_status(&ticket, &note), FollowUpStatus::Fix);
}

#[test]
fn proposes_a_title_from_the_first_line_with_words() {
    let title = |body: &str| issue_title(&note(body));
    assert_eq!(title("---\n## **Rename it**\nmore"), "Rename it");
    assert_eq!(title("<!-- bot -->\n> - use `x`"), "use `x");
    assert_eq!(title("👍"), "Follow up on a review");
    let long = title(&"word ".repeat(40));
    assert!(
        long.chars().count() <= 100 && long.ends_with("word…"),
        "{long}"
    );
}
