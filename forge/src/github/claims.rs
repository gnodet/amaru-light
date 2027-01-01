//! Claims as refs of the repository, through GitHub's Git database API.

use super::{GitHub, Request, api, text};
use crate::claim::{Claim, Claimed, PREFIX};
use anyhow::{Result, bail};

/// Three calls: the base's head, the commit, the ref.
pub(super) async fn create(gh: &GitHub, repo: &str, base: &str, claim: &Claim) -> Result<Claimed> {
    let Some(sha) = commit(gh, repo, base, claim).await? else {
        return Ok(Claimed::NoAccess);
    };
    let reference = Request::post(format!("repos/{repo}/git/refs"))
        .field("ref", format!("{PREFIX}{}", claim.name))
        .field("sha", sha);
    match gh.send(reference).await {
        Ok(_) => Ok(Claimed::Made),
        Err(e) if api::is_existing_ref(&e) => Ok(Claimed::Taken),
        Err(e) if api::is_not_allowed(&e) => Ok(Claimed::NoAccess),
        Err(e) => Err(e),
    }
}

/// The commit that carries `claim`, on the tree of `base`'s head; `None` when
/// the account may not write to `repo`.
async fn commit(gh: &GitHub, repo: &str, base: &str, claim: &Claim) -> Result<Option<String>> {
    let head = gh
        .send(Request::get(format!("repos/{repo}/commits/{base}")))
        .await?;
    let tree = text(&head["commit"]["tree"]["sha"]);
    if tree.is_empty() {
        bail!("GitHub gave no tree for {base} of {repo}");
    }
    // No parents: the commit holds the claim and nothing else.
    let commit = Request::post(format!("repos/{repo}/git/commits"))
        .field("message", claim.message())
        .field("tree", tree);
    let sha = match gh.send(commit).await {
        Ok(made) => text(&made["sha"]),
        Err(e) if api::is_not_allowed(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    if sha.is_empty() {
        bail!(
            "GitHub gave no commit for the claim {} of {repo}",
            claim.name
        );
    }
    Ok(Some(sha))
}

/// One call, conditional: an unchanged list does not count against the rate
/// limit.
pub(super) async fn list(gh: &GitHub, repo: &str) -> Result<Vec<String>> {
    let prefix = PREFIX.trim_start_matches("refs/").trim_end_matches('/');
    let path = format!("repos/{repo}/git/matching-refs/{prefix}");
    let found = gh.get(Request::get(path)).await?;
    let refs = found.as_array().map(Vec::as_slice).unwrap_or_default();
    Ok(refs
        .iter()
        .filter_map(|r| text(&r["ref"]).strip_prefix(PREFIX).map(str::to_owned))
        .filter(|name| !name.is_empty())
        .collect())
}

/// Two calls: the ref, then its commit.
pub(super) async fn read(gh: &GitHub, repo: &str, name: &str) -> Result<Option<Claim>> {
    let path = format!(
        "repos/{repo}/git/ref/{}{name}",
        PREFIX.trim_start_matches("refs/")
    );
    let sha = match gh.send(Request::get(path)).await {
        Ok(found) => text(&found["object"]["sha"]),
        Err(e) if super::is_not_found(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    let commit = gh
        .send(Request::get(format!("repos/{repo}/git/commits/{sha}")))
        .await?;
    let message = text(&commit["message"]);
    Ok(Some(Claim::parse(name, &message).unwrap_or_else(|| {
        Claim {
            name: name.to_owned(),
            installation: String::new(),
            holder: String::new(),
            since: String::new(),
        }
    })))
}

/// One call.
pub(super) async fn release(gh: &GitHub, repo: &str, name: &str) -> Result<bool> {
    let path = format!("repos/{repo}/git/{PREFIX}{name}");
    match gh.send(Request::delete(path)).await {
        Ok(_) => Ok(true),
        Err(e) if api::is_missing_ref(&e) => Ok(false),
        Err(e) => Err(e),
    }
}
