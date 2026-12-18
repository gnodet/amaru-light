//! A stand-in for the part of Jira's REST API (version 2) that Amaru Light
//! uses, under `/jira`: server info, the signed-in user, JQL search, one
//! issue, and comments.
//!
//! Reading needs no token, as on a public Jira; commenting needs one. Basic
//! auth signs in as the user named, whatever the password, except a token
//! simhub knows: a personal access token sent as a password is refused with
//! 403 `AUTHENTICATION_DENIED`, as the ASF's Jira does. A JQL
//! query of a shape simhub does not know is recorded as an unknown call, so
//! that a test fails instead of matching the wrong issues.

use crate::{
    Hub,
    api::{Answer, Req, fail, not_found},
    model::Comment,
};
use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

/// A Jira issue.
#[derive(Clone, Debug, Default)]
pub struct JiraIssue {
    /// `APP-1`.
    pub key: String,
    pub summary: String,
    pub description: String,
    pub labels: Vec<String>,
    /// In a status of the "done" category.
    pub done: bool,
    pub comments: Vec<Comment>,
}

const CREATED: &str = "2026-01-01T00:00:00.000+0000";

fn issue_json(issue: &JiraIssue) -> Value {
    let category = if issue.done { "done" } else { "new" };
    let comments: Vec<Value> = issue
        .comments
        .iter()
        .map(|c| {
            json!({ "id": c.id.to_string(), "author": { "name": c.user, "displayName": c.user },
                    "body": c.body, "created": CREATED })
        })
        .collect();
    json!({
        "key": issue.key,
        "fields": {
            "summary": issue.summary,
            "description": issue.description,
            "labels": issue.labels,
            "assignee": null,
            "fixVersions": [],
            "created": CREATED,
            "status": { "name": if issue.done { "Done" } else { "Open" }, "statusCategory": { "key": category } },
            "issuelinks": [],
            "comment": { "comments": comments, "total": issue.comments.len() },
        },
    })
}

/// The answer for a Jira route, or `None` for a call simhub does not know.
pub fn dispatch(hub: &Hub, req: &Req) -> Option<Answer> {
    let segs: Vec<&str> = req.segs.iter().map(String::as_str).collect();
    let get = req.method == Method::GET;
    let post = req.method == Method::POST;
    match segs.as_slice() {
        ["jira", "rest", "api", "2", rest @ ..] => match rest {
            ["serverInfo"] if get => Some((StatusCode::OK, json!({ "version": "9.12.0" }))),
            ["myself"] if get => Some(myself(req)),
            ["search"] if get => search(hub, req),
            ["issue", key] if get => Some(issue(hub, key)),
            ["issue", key, "comment"] if post => Some(comment(hub, req, key)),
            _ => None,
        },
        _ => None,
    }
}

fn signed_out() -> Answer {
    fail(StatusCode::UNAUTHORIZED, "You are not authenticated")
}

fn myself(req: &Req) -> Answer {
    if req.login.is_empty() {
        return signed_out();
    }
    (StatusCode::OK, json!({ "name": req.login }))
}

fn issue(hub: &Hub, key: &str) -> Answer {
    let state = hub.lock();
    state
        .jira
        .iter()
        .find(|i| i.key.eq_ignore_ascii_case(key))
        .map_or_else(not_found, |i| (StatusCode::OK, issue_json(i)))
}

fn comment(hub: &Hub, req: &Req, key: &str) -> Answer {
    if req.login.is_empty() {
        return signed_out();
    }
    let mut state = hub.lock();
    let id = state.next_id();
    let Some(issue) = state
        .jira
        .iter_mut()
        .find(|i| i.key.eq_ignore_ascii_case(key))
    else {
        return not_found();
    };
    let comment = Comment {
        id,
        user: req.login.clone(),
        body: req.body["body"].as_str().unwrap_or_default().to_owned(),
        ..Comment::default()
    };
    issue.comments.push(comment);
    (StatusCode::CREATED, json!({ "id": id.to_string() }))
}

/// What a search asks for, in the one shape Amaru writes:
/// `project = "P" AND statusCategory != Done AND (labels in ("a", "b"))
/// ORDER BY created ASC`.
struct Query {
    project: String,
    labels: Vec<String>,
}

fn parse(jql: &str) -> Option<Query> {
    let rest = jql.strip_prefix("project = \"")?;
    let (project, rest) = rest.split_once('"')?;
    let rest = rest.strip_prefix(" AND statusCategory != Done AND (labels in (")?;
    let list = rest.strip_suffix(")) ORDER BY created ASC")?;
    let labels = list
        .split(", ")
        .map(|l| l.strip_prefix('"')?.strip_suffix('"').map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    Some(Query {
        project: project.to_owned(),
        labels,
    })
}

fn search(hub: &Hub, req: &Req) -> Option<Answer> {
    let query = parse(req.query.get("jql")?)?;
    let prefix = format!("{}-", query.project).to_lowercase();
    let state = hub.lock();
    let issues: Vec<Value> = state
        .jira
        .iter()
        .filter(|i| i.key.to_lowercase().starts_with(&prefix) && !i.done)
        .filter(|i| i.labels.iter().any(|l| query.labels.contains(l)))
        .map(issue_json)
        .collect();
    let total = issues.len();
    Some((
        StatusCode::OK,
        json!({ "issues": issues, "total": total, "startAt": 0, "maxResults": 100 }),
    ))
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn reads_the_search_amaru_writes() {
        let jql = r#"project = "APP" AND statusCategory != Done AND (labels in ("amaru", "x")) ORDER BY created ASC"#;
        let labels = vec!["amaru".to_owned(), "x".to_owned()];
        let parsed = parse(jql).map(|q| (q.project, q.labels));
        assert_eq!(parsed, Some(("APP".to_owned(), labels)));
        assert!(parse(r#"project = "APP" AND statusCategory != Done AND (assignee = "me") ORDER BY created ASC"#).is_none());
    }
}
