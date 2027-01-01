//! GitHub's Git database API: commits and refs made without a push, as
//! Amaru's claims are (`refs/amaru/claims/...`).

use super::{Answer, Req, fail, invalid, not_found};
use crate::{Hub, git};
use anyhow::Result;
use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

/// A sha that stands for no ref: `update-ref` with it as the old value
/// creates the ref only when there is none.
const NONE: &str = "0000000000000000000000000000000000000000";

/// Routes under `/repos/{owner}/{name}/git` and `/commits`.
pub(super) async fn routes(
    hub: &Hub,
    req: &Req,
    repo: &str,
    rest: &[&str],
) -> Result<Option<Answer>> {
    let (get, post) = (req.method == Method::GET, req.method == Method::POST);
    let answer = match rest {
        ["commits", rev @ ..] if get && !rev.is_empty() => {
            commit_of(hub, repo, &rev.join("/")).await?
        }
        ["git", "commits"] if post => create_commit(hub, req, repo).await?,
        ["git", "commits", sha] if get => commit(hub, repo, sha).await?,
        ["git", "refs"] if post => create_ref(hub, req, repo).await?,
        ["git", "matching-refs", prefix @ ..] if get => {
            matching(hub, req, repo, &prefix.join("/")).await?
        }
        ["git", "ref", name @ ..] if get && name.len() > 1 => {
            one_ref(hub, repo, &name.join("/")).await?
        }
        ["git", "refs", "heads", branch @ ..]
            if req.method == Method::DELETE && !branch.is_empty() =>
        {
            super::delete_branch(hub, req, repo, &branch.join("/")).await?
        }
        ["git", "refs", name @ ..] if req.method == Method::DELETE && name.len() > 1 => {
            delete_ref(hub, req, repo, &name.join("/")).await?
        }
        _ => return Ok(None),
    };
    Ok(Some(answer))
}

/// Whether `req` may write to `repo`; GitHub answers 403 to anyone else.
fn refused(hub: &Hub, req: &Req, repo: &str) -> Option<Answer> {
    let allowed = hub
        .lock()
        .repo(repo)
        .is_some_and(|r| r.can_push(&req.login));
    (!allowed).then(|| {
        fail(
            StatusCode::FORBIDDEN,
            "Resource not accessible by integration",
        )
    })
}

/// What `rev` is in `repo`, or an empty string when it is nothing.
async fn resolve(hub: &Hub, repo: &str, rev: &str) -> Result<String> {
    let out = git::run(&hub.path(repo), &["rev-parse", "--verify", "-q", rev]).await?;
    Ok(if out.code == Some(0) {
        out.stdout
    } else {
        String::new()
    })
}

/// `GET /repos/{repo}/commits/{rev}`: the commit a branch or sha names.
pub(super) async fn commit_of(hub: &Hub, repo: &str, rev: &str) -> Result<Answer> {
    let sha = resolve(hub, repo, &format!("{rev}^{{commit}}")).await?;
    if sha.is_empty() {
        return Ok(invalid(&format!("No commit found for SHA: {rev}")));
    }
    let tree = resolve(hub, repo, &format!("{sha}^{{tree}}")).await?;
    let message = git::git(&hub.path(repo), &["log", "-1", "--format=%B", &sha]).await?;
    let commit = json!({ "message": message, "tree": { "sha": tree } });
    Ok((StatusCode::OK, json!({ "sha": sha, "commit": commit })))
}

/// `GET /repos/{repo}/git/commits/{sha}`.
pub(super) async fn commit(hub: &Hub, repo: &str, sha: &str) -> Result<Answer> {
    let found = resolve(hub, repo, &format!("{sha}^{{commit}}")).await?;
    if found.is_empty() {
        return Ok(not_found());
    }
    let tree = resolve(hub, repo, &format!("{found}^{{tree}}")).await?;
    let message = git::git(&hub.path(repo), &["log", "-1", "--format=%B", &found]).await?;
    let message = format!("{}\n", message.trim_end());
    Ok((
        StatusCode::OK,
        json!({ "sha": found, "message": message, "tree": { "sha": tree } }),
    ))
}

/// `POST /repos/{repo}/git/commits`: a commit on `tree` with the `parents`
/// given, none when there are none.
pub(super) async fn create_commit(hub: &Hub, req: &Req, repo: &str) -> Result<Answer> {
    if let Some(no) = refused(hub, req, repo) {
        return Ok(no);
    }
    let text = |key: &str| req.body[key].as_str().unwrap_or_default().to_owned();
    let (message, tree) = (text("message"), text("tree"));
    let found = resolve(hub, repo, &format!("{tree}^{{tree}}")).await?;
    if found.is_empty() {
        return Ok(invalid("Tree SHA does not exist"));
    }
    let (name, email) = (
        format!("user.name={}", req.login),
        format!("user.email={}@users.noreply.simhub", req.login),
    );
    let mut args = vec!["-c", &name, "-c", &email, "commit-tree", &tree];
    args.extend(["-m", &message]);
    for parent in parents(&req.body) {
        args.extend(["-p", parent]);
    }
    let sha = git::git(&hub.path(repo), &args).await?;
    let answer = json!({ "sha": sha, "message": message, "tree": { "sha": tree } });
    Ok((StatusCode::CREATED, answer))
}

/// The `parents` of a commit to make.
fn parents(body: &Value) -> impl Iterator<Item = &str> {
    let all = body["parents"].as_array().map(Vec::as_slice);
    all.unwrap_or_default().iter().filter_map(Value::as_str)
}

/// `POST /repos/{repo}/git/refs`: like GitHub, 422 "Reference already exists"
/// when the ref is there, whoever made it.
pub(super) async fn create_ref(hub: &Hub, req: &Req, repo: &str) -> Result<Answer> {
    if let Some(no) = refused(hub, req, repo) {
        return Ok(no);
    }
    let name = req.body["ref"].as_str().unwrap_or_default();
    let sha = req.body["sha"].as_str().unwrap_or_default();
    if !name.starts_with("refs/") || name.matches('/').count() < 2 {
        return Ok(invalid("Reference name is not valid"));
    }
    if resolve(hub, repo, &format!("{sha}^{{commit}}"))
        .await?
        .is_empty()
    {
        return Ok(invalid("Object does not exist"));
    }
    let _refs = hub.refs.lock().await;
    let made = git::run(&hub.path(repo), &["update-ref", name, sha, NONE]).await?;
    if made.code != Some(0) {
        return Ok(invalid("Reference already exists"));
    }
    Ok((StatusCode::CREATED, described(name, sha)))
}

fn described(name: &str, sha: &str) -> Value {
    json!({ "ref": name, "object": { "sha": sha, "type": "commit" } })
}

/// `GET /repos/{repo}/git/ref/{name}`, where `name` follows `refs/`, or 404.
pub(super) async fn one_ref(hub: &Hub, repo: &str, name: &str) -> Result<Answer> {
    let full = format!("refs/{name}");
    let sha = resolve(hub, repo, &full).await?;
    if sha.is_empty() {
        return Ok(not_found());
    }
    Ok((StatusCode::OK, described(&full, &sha)))
}

/// `GET /repos/{repo}/git/matching-refs/{prefix}`: the refs whose name starts
/// with `refs/{prefix}`.
pub(super) async fn matching(hub: &Hub, req: &Req, repo: &str, prefix: &str) -> Result<Answer> {
    let listed = git::git(
        &hub.path(repo),
        &["for-each-ref", "--format=%(refname) %(objectname)", "refs/"],
    )
    .await?;
    let wanted = format!("refs/{prefix}");
    let found = listed.lines().filter_map(|line| {
        let (name, sha) = line.split_once(' ')?;
        name.starts_with(&wanted).then(|| described(name, sha))
    });
    Ok((StatusCode::OK, Value::Array(req.page(found.collect()))))
}

/// `DELETE /repos/{repo}/git/refs/{name}` for a ref that is not a branch:
/// 422 "Reference does not exist" when it is not there.
pub(super) async fn delete_ref(hub: &Hub, req: &Req, repo: &str, name: &str) -> Result<Answer> {
    if let Some(no) = refused(hub, req, repo) {
        return Ok(no);
    }
    let full = format!("refs/{name}");
    let _refs = hub.refs.lock().await;
    if resolve(hub, repo, &full).await?.is_empty() {
        return Ok(invalid("Reference does not exist"));
    }
    git::git(&hub.path(repo), &["update-ref", "-d", &full]).await?;
    Ok((StatusCode::NO_CONTENT, Value::Null))
}
