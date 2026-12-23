//! What simhub knows besides the Git repositories, and its JSON as GitHub
//! writes it.

use serde_json::{Value, json};
use std::collections::BTreeMap;

/// A comment on an issue or pull request, a review, or a line comment.
#[derive(Clone, Debug, Default)]
pub struct Comment {
    pub id: u64,
    pub user: String,
    pub body: String,
    /// For a review: `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED` or `DISMISSED`.
    pub state: Option<String>,
    /// For a review: the commit it is about, when the request named one.
    pub commit: Option<String>,
    /// For a line comment: the file and line.
    pub path: Option<String>,
    pub line: Option<u64>,
    /// For a line comment: a later push changed its file. GitHub then says only
    /// where it was.
    pub outdated: bool,
    /// For a line comment: the review it came with. Without one it reads as part
    /// of a review that only comments.
    pub review: Option<u64>,
    /// For a reply to a line comment: the comment it answers.
    pub in_reply_to: Option<u64>,
    /// When it was written, RFC 3339; simhub sets it when it is added.
    pub created_at: String,
}

/// What makes an issue a pull request.
#[derive(Clone, Debug, Default)]
pub struct Pr {
    /// `owner/name` of the repository that holds the head branch.
    pub head_repo: String,
    pub head_ref: String,
    pub base: String,
    pub merged: bool,
    /// The merge commit, and when it was made.
    pub merge_commit: String,
    pub merged_at: String,
    pub reviews: Vec<Comment>,
    pub line_comments: Vec<Comment>,
    /// Logins currently requested to review, as GitHub's `requested_reviewers`.
    pub requested_reviewers: Vec<String>,
    /// Every request for a review: who was asked, and when.
    pub review_requests: Vec<(String, String)>,
    pub draft: bool,
}

impl Pr {
    /// Ask `login` for a review, unless the pull request waits for it already.
    pub fn request_review(&mut self, login: &str) {
        let asked = &mut self.requested_reviewers;
        if !asked.iter().any(|l| l.eq_ignore_ascii_case(login)) {
            asked.push(login.to_owned());
            self.review_requests.push((login.to_owned(), now()));
        }
    }
}

/// An issue or a pull request: they share one number sequence, as on GitHub.
#[derive(Clone, Debug, Default)]
pub struct Item {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub user: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub open: bool,
    pub comments: Vec<Comment>,
    pub pr: Option<Pr>,
    /// When a person opened the pull request, RFC 3339. Empty reads as a fixed
    /// base time.
    pub created_at: String,
    /// When the item last changed, RFC 3339; simhub bumps it on every review,
    /// comment and label change, as GitHub moves `updated_at`. Empty until the
    /// first change, when it reads as a fixed base time.
    pub updated_at: String,
}

impl Item {
    /// Mark the item as changed now, so its `updated_at` moves.
    pub fn touch(&mut self) {
        self.updated_at = now();
    }
}

/// A check run on a commit.
#[derive(Clone, Debug)]
pub struct CheckRun {
    pub id: u64,
    pub name: String,
    pub conclusion: String,
    pub summary: String,
    /// The GitHub Actions run it is a job of, if any.
    pub run: Option<u64>,
}

/// A GitHub Actions run.
#[derive(Clone, Debug)]
pub struct ActionsRun {
    /// The commit it runs on.
    pub sha: String,
    /// False while its jobs run.
    pub completed: bool,
    /// 1, and one more for each re-run.
    pub attempt: u64,
    /// For a run that builds a branch and not a pull request.
    pub build: Option<BranchBuild>,
}

/// What a run that builds a branch says besides its jobs.
#[derive(Clone, Debug)]
pub struct BranchBuild {
    /// The workflow, which names its only job too.
    pub workflow: String,
    pub branch: String,
    /// `push`, `schedule`, ...
    pub event: String,
    /// `success`, `failure`, ... of the last attempt that ended.
    pub conclusion: String,
    /// What the job printed.
    pub log: String,
    pub created_at: String,
}

/// A request simhub answers with an error instead of its route, to see how
/// the daemon copes with GitHub failing.
#[derive(Clone, Debug)]
pub struct Fault {
    /// `GET`, `POST`, ...
    pub method: String,
    /// The path, without the query: `/repos/me/app/pulls`.
    pub path: String,
    /// The status to answer with, such as 502.
    pub status: u16,
    /// Do what the request asks first, then answer with the error, as when
    /// GitHub's answer is lost on the way back.
    pub after: bool,
    /// How many matching requests fail; the next ones get their route.
    pub times: u32,
}

#[derive(Clone, Debug)]
pub struct Repo {
    pub full_name: String,
    /// The repository this one is a fork of.
    pub parent: Option<String>,
    /// Logins with write access besides the owner.
    pub writers: Vec<String>,
    pub items: Vec<Item>,
    /// Check runs by commit sha.
    pub checks: BTreeMap<String, Vec<CheckRun>>,
    /// GitHub Actions runs by id.
    pub runs: BTreeMap<u64, ActionsRun>,
    /// Branch protection dismisses approvals of older commits at each push.
    pub dismisses_stale: bool,
    /// Whether the repository takes issues: on for a new repository, off
    /// for a fork, as GitHub makes them.
    pub has_issues: bool,
}

impl Default for Repo {
    fn default() -> Self {
        Self {
            full_name: String::new(),
            parent: None,
            writers: Vec::new(),
            items: Vec::new(),
            checks: BTreeMap::new(),
            runs: BTreeMap::new(),
            dismisses_stale: false,
            has_issues: true,
        }
    }
}

impl Repo {
    pub fn owner(&self) -> &str {
        self.full_name.split('/').next().unwrap_or_default()
    }

    pub fn can_push(&self, login: &str) -> bool {
        self.owner().eq_ignore_ascii_case(login)
            || self.writers.iter().any(|w| w.eq_ignore_ascii_case(login))
    }

    pub fn item(&self, number: u64) -> Option<&Item> {
        self.items.iter().find(|i| i.number == number)
    }

    pub fn item_mut(&mut self, number: u64) -> Option<&mut Item> {
        self.items.iter_mut().find(|i| i.number == number)
    }

    pub const fn next_number(&self) -> u64 {
        self.items.len() as u64 + 1
    }
}

/// Everything simhub knows, behind one lock.
#[derive(Debug, Default)]
pub struct State {
    /// Repositories by lowercase `owner/name`.
    pub repos: BTreeMap<String, Repo>,
    /// Files on default branches, by lowercase `owner/name` and path.
    pub files: BTreeMap<(String, String), Vec<u8>>,
    /// Logins by token.
    pub tokens: BTreeMap<String, String>,
    /// The last id given to a comment, review or check run.
    pub last_id: u64,
    /// Every request, as `METHOD /path?query`, in order.
    pub requests: Vec<String>,
    /// Requests answered with `304 Not Modified` (a matching `If-None-Match`),
    /// as `METHOD /path?query`. A test counts these to see an idle poll cost
    /// nothing.
    pub not_modified: Vec<String>,
    /// Requests answered with anything else, as `METHOD /path?query`: the ones
    /// that cost.
    pub full_cost: Vec<String>,
    /// Requests simhub has no route for: a test should fail on any.
    pub unknown: Vec<String>,
    /// Reactions by the node id they were added to.
    pub reactions: Vec<(String, String)>,
    /// Review-thread node ids resolved through `resolveReviewThread`.
    pub resolved_threads: Vec<String>,
    /// Requests to fail, in the order they were added.
    pub faults: Vec<Fault>,
    /// Jira issues, served under `/jira`.
    pub jira: Vec<crate::jira::JiraIssue>,
    /// Wanaku forwards by name, served under `/wanaku`.
    pub forwards: BTreeMap<String, Value>,
    /// What the MCP server at an address offers, as (`tools`, `resources` or
    /// `prompts`, entry).
    pub wanaku_offers: BTreeMap<String, Vec<(String, Value)>>,
    /// The entries Wanaku found behind its forwards.
    pub wanaku_entries: Vec<(String, Value)>,
    /// Addresses whose server does not answer a discovery.
    pub wanaku_down: std::collections::BTreeSet<String>,
}

impl State {
    /// A push to `branch` of `repo` changed `files`.
    pub fn outdate(&mut self, repo: &str, branch: &str, files: &[(&str, &str)]) {
        let changed = |c: &Comment| files.iter().any(|(f, _)| c.path.as_deref() == Some(*f));
        let items = self.repos.values_mut().flat_map(|r| &mut r.items);
        let pulls = items.filter_map(|i| i.pr.as_mut());
        for pr in pulls.filter(|p| p.head_repo == repo && p.head_ref == branch) {
            for c in &mut pr.line_comments {
                c.outdated |= c.commit.is_some() && changed(c);
            }
        }
    }

    pub fn repo(&self, name: &str) -> Option<&Repo> {
        self.repos.get(&name.to_lowercase())
    }

    pub fn repo_mut(&mut self, name: &str) -> Option<&mut Repo> {
        self.repos.get_mut(&name.to_lowercase())
    }

    pub const fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    /// The fault for this request, if one is armed; it is used up.
    pub fn fault(&mut self, method: &str, path: &str) -> Option<Fault> {
        let fault = self
            .faults
            .iter_mut()
            .find(|f| f.times > 0 && f.method == method && f.path == path)?;
        fault.times -= 1;
        Some(fault.clone())
    }
}

pub const BASE: &str = "http://github.localhost";

fn names(list: &[String], key: &str) -> Value {
    Value::Array(list.iter().map(|n| json!({ key: n })).collect())
}

pub fn issue_json(repo: &Repo, item: &Item) -> Value {
    let mut value = json!({
        "number": item.number,
        "node_id": format!("I_{}", item.number),
        "title": item.title,
        "body": item.body,
        "state": if item.open { "open" } else { "closed" },
        "user": { "login": item.user },
        "labels": names(&item.labels, "name"),
        "assignees": names(&item.assignees, "login"),
        "milestone": null,
        "created_at": "2026-01-01T00:00:00Z",
        "html_url": format!("{BASE}/{}/issues/{}", repo.full_name, item.number),
    });
    if item.pr.is_some() {
        value["pull_request"] = json!({
            "url": format!("{BASE}/{}/pull/{}", repo.full_name, item.number),
        });
    }
    value
}

impl Repo {
    /// Dismiss the approvals of `number` of another commit than `head`.
    pub fn dismiss_stale(&mut self, number: u64, head: &str) {
        let Some(item) = self.item_mut(number).filter(|i| i.open) else {
            return;
        };
        let mut dismissed = false;
        for review in item.pr.iter_mut().flat_map(|p| &mut p.reviews) {
            let approves = review.state.as_deref() == Some("APPROVED");
            if approves && review.commit.as_deref().is_some_and(|c| c != head) {
                review.state = Some("DISMISSED".into());
                dismissed = true;
            }
        }
        if dismissed {
            item.touch();
        }
    }
}

/// A pull request as GitHub's pulls API writes it; `head_sha` and
/// `mergeable` come from Git.
pub fn pr_json(repo: &Repo, item: &Item, head_sha: &str, mergeable: Option<bool>) -> Value {
    let pr = item.pr.clone().unwrap_or_default();
    json!({
        "number": item.number,
        "node_id": format!("PR_{}", item.number),
        "title": item.title,
        "body": item.body,
        "state": if item.open { "open" } else { "closed" },
        "user": { "login": item.user },
        "html_url": format!("{BASE}/{}/pull/{}", repo.full_name, item.number),
        "merged": pr.merged,
        "merged_at": if pr.merged { json!(pr.merged_at) } else { Value::Null },
        "merge_commit_sha": if pr.merged { json!(pr.merge_commit) } else { Value::Null },
        "updated_at": if item.updated_at.is_empty() { "2026-01-01T00:00:00Z" } else { &item.updated_at },
        // Every line comment, replies included, as GitHub counts it. The gate
        // on this count catches a reply even when `updated_at` does not move.
        "review_comments": pr.line_comments.len(),
        "mergeable": mergeable,
        "maintainer_can_modify": false,
        "labels": names(&item.labels, "name"),
        "draft": pr.draft,
        "created_at": if item.created_at.is_empty() { "2026-01-01T00:00:00Z" } else { &item.created_at },
        "requested_reviewers": names(&pr.requested_reviewers, "login"),
        "head": {
            "ref": pr.head_ref,
            "sha": head_sha,
            "label": format!("{}:{}", pr.head_repo.split('/').next().unwrap_or_default(), pr.head_ref),
            "repo": { "full_name": pr.head_repo },
        },
        "base": { "ref": pr.base, "repo": { "full_name": repo.full_name } },
    })
}

pub fn repo_json(state: &State, repo: &Repo, login: &str) -> Value {
    let name = repo.full_name.split('/').nth(1).unwrap_or_default();
    let mut value = json!({
        "full_name": repo.full_name,
        "name": name,
        "owner": { "login": repo.owner() },
        "fork": repo.parent.is_some(),
        "default_branch": "main",
        "has_issues": repo.has_issues,
        "permissions": { "pull": true, "triage": repo.can_push(login), "push": repo.can_push(login), "admin": repo.owner().eq_ignore_ascii_case(login) },
    });
    if let Some(parent) = repo.parent.as_deref().and_then(|p| state.repo(p)) {
        let source = parent
            .parent
            .clone()
            .unwrap_or_else(|| parent.full_name.clone());
        value["parent"] = json!({ "full_name": parent.full_name });
        value["source"] = json!({ "full_name": source });
    }
    value
}

pub fn comment_json(comment: &Comment, prefix: &str) -> Value {
    let bot = comment.user.ends_with("[bot]");
    let kind = if bot { "Bot" } else { "User" };
    json!({
        "id": comment.id,
        "node_id": format!("{prefix}_{}", comment.id),
        "user": { "login": comment.user, "type": kind },
        "body": comment.body,
        "state": comment.state,
        "commit_id": comment.commit,
        "html_url": page_of(comment),
        "path": comment.path,
        "line": comment.line.filter(|_| !comment.outdated),
        "original_line": comment.line,
        "in_reply_to_id": comment.in_reply_to,
        "created_at": written(comment),
        "updated_at": written(comment),
    })
}

/// The web page of a comment or review, on simhub.
pub fn page_of(comment: &Comment) -> String {
    format!("{BASE}/comments/{}", comment.id)
}

fn written(comment: &Comment) -> &str {
    if comment.created_at.is_empty() {
        "2026-01-01T00:00:00Z"
    } else {
        &comment.created_at
    }
}

/// The events of an issue or pull request that Amaru reads: the requests for a
/// review.
pub fn events_json(item: &Item) -> Value {
    let requests = item.pr.iter().flat_map(|pr| &pr.review_requests);
    let event = |(login, at): &(String, String)| {
        json!({
            "event": "review_requested",
            "created_at": at,
            "requested_reviewer": { "login": login },
        })
    };
    requests.map(event).collect()
}

/// The time now, as GitHub writes it: RFC 3339 in UTC, to the second.
pub fn now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rest) = (secs / 86_400, secs % 86_400);
    let (hour, minute, second) = (rest / 3600, rest % 3600 / 60, rest % 60);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// `#N` (`None`, the repository's own) or `owner/name#N`, with the
/// punctuation that may follow it.
fn issue_reference(word: &str) -> Option<(Option<String>, u64)> {
    let (repo, n) = word.split_once('#')?;
    let n = n.trim_end_matches(['.', ':', ')']).parse::<u64>().ok()?;
    if repo.is_empty() {
        return Some((None, n));
    }
    let parts = repo.split('/').filter(|s| !s.is_empty()).count();
    (parts == 2).then(|| (Some(repo.to_owned()), n))
}

/// The issues a pull request body closes:`Closes #N` in its own repository
/// (`None`), `Closes owner/name#N` in that one, with `Fixes`, `Resolves` and
/// their other forms, as GitHub does on merge.
pub fn closes(body: &str) -> Vec<(Option<String>, u64)> {
    let lower = body.to_lowercase();
    let words = lower.split(|c: char| c.is_whitespace() || c == ',');
    let mut found = Vec::new();
    let mut keyword = false;
    for word in words.filter(|w| !w.is_empty()) {
        if keyword
            && let Some(reference) = issue_reference(word)
            && !found.contains(&reference)
        {
            found.push(reference);
        }
        keyword = matches!(
            word.trim_end_matches(':'),
            "close"
                | "closes"
                | "closed"
                | "fix"
                | "fixes"
                | "fixed"
                | "resolve"
                | "resolves"
                | "resolved"
        );
    }
    found
}

#[cfg(test)]
mod tests {
    use super::closes;

    #[test]
    fn finds_closing_keywords() {
        let own = |n| (None, n);
        assert_eq!(
            closes("Closes #1\n\nFixes #4, resolves: #7."),
            [own(1), own(4), own(7)]
        );
        assert_eq!(closes("See #2; closes #x"), []);
        assert_eq!(
            closes("Closes Org/Issues#3, fixes org#4"),
            [(Some("org/issues".into()), 3)]
        );
    }
}
