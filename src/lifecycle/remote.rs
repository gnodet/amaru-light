//! The lifecycle over a remote site: where context goes, what a host that
//! went away does, and what a host refuses.

use super::{
    Resolved, context, context_root_at, remotes_error, review::present_worktree,
    turn::names_account_on_host, worktree_present,
};
use crate::{
    agents::Profile,
    process::{Cancel, Output, Spec},
    settings::AgentSettings,
    site::{HostGone, LocalSite, Site},
    ticket::Ticket,
};
use anyhow::Result;
use async_trait::async_trait;
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
};

/// A host named `mac` whose files are a local directory, or that is gone.
#[derive(Debug, Default)]
struct RemoteSite {
    inner: LocalSite,
    gone: bool,
}

impl RemoteSite {
    fn gone() -> Self {
        Self {
            gone: true,
            ..Self::default()
        }
    }

    fn check(&self) -> Result<()> {
        if self.gone {
            return Err(HostGone("mac".into()).into());
        }
        Ok(())
    }
}

#[async_trait]
impl Site for RemoteSite {
    fn run_watched<'a>(
        &'a self,
        spec: &'a Spec,
        cancel: Option<Cancel>,
        on_line: &'a mut (dyn FnMut(&str) -> bool + Send),
    ) -> Pin<Box<dyn Future<Output = Result<Output>> + Send + 'a>> {
        if let Err(e) = self.check() {
            return Box::pin(async move { Err(e) });
        }
        self.inner.run_watched(spec, cancel, on_line)
    }

    async fn exists(&self, path: &Path) -> Result<bool> {
        self.check()?;
        self.inner.exists(path).await
    }

    async fn read(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        self.check()?;
        self.inner.read(path).await
    }

    async fn write(&self, path: &Path, data: &[u8], mode: u32) -> Result<()> {
        self.check()?;
        self.inner.write(path, data, mode).await
    }

    async fn remove(&self, path: &Path) -> Result<()> {
        self.check()?;
        self.inner.remove(path).await
    }

    async fn make_dir(&self, path: &Path) -> Result<()> {
        self.check()?;
        self.inner.make_dir(path).await
    }

    async fn replace_dir(&self, dir: &Path, files: Vec<(String, Vec<u8>)>) -> Result<()> {
        self.check()?;
        self.inner.replace_dir(dir, files).await
    }

    async fn subdirs(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        self.check()?;
        self.inner.subdirs(dir).await
    }

    fn host(&self) -> Option<&str> {
        Some("mac")
    }
}

fn resolved(account: Option<&str>) -> Resolved {
    let settings: AgentSettings = serde_yaml::from_str("driver: claude\ncommand: claude").unwrap();
    let profile = account.map(|a| Profile {
        id: "p1".into(),
        key: "profile:p1".into(),
        name: "p".into(),
        role: "r".into(),
        runtime: "claude".into(),
        model: None,
        reasoning_effort: None,
        account: Some(a.into()),
        resources: Vec::new(),
        mcp_servers: Vec::new(),
        created_at: String::new(),
        updated_at: String::new(),
    });
    Resolved {
        settings,
        runtime: "claude".into(),
        account: account.map_or_else(|| "default:claude".into(), str::to_owned),
        profile,
        role: None,
    }
}

#[test]
fn the_context_goes_to_the_server_for_a_host_and_to_the_worktree_here() {
    let (state, worktree) = (Path::new("/state"), PathBuf::from("/work/tree"));
    assert_eq!(
        context_root_at(&LocalSite, state, 7, worktree.clone()),
        worktree
    );
    assert_eq!(
        context_root_at(&RemoteSite::default(), state, 7, worktree),
        PathBuf::from("/state/host-context/7")
    );
}

#[tokio::test]
async fn a_host_gets_the_staged_context_in_place_of_what_it_had() {
    let dir = tempfile::tempdir().unwrap();
    let (root, worktree) = (dir.path().join("server"), dir.path().join("host"));
    let staged = root.join(".amaru/context");
    std::fs::create_dir_all(staged.join("skills")).unwrap();
    std::fs::write(staged.join("issue.md"), "# the issue").unwrap();
    std::fs::write(staged.join(".gitignore"), "*\n").unwrap();
    std::fs::write(staged.join("skills/lint.md"), "lint").unwrap();
    let old = worktree.join(".amaru/context");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("stale.md"), "old").unwrap();

    context::send(&RemoteSite::default(), &worktree, &root)
        .await
        .unwrap();

    let read = |name: &str| std::fs::read_to_string(old.join(name)).unwrap();
    assert_eq!(read("issue.md"), "# the issue");
    assert_eq!(read("skills/lint.md"), "lint");
    assert_eq!(read(".gitignore"), "*\n");
    assert!(!old.join("stale.md").exists());
}

#[tokio::test]
async fn the_context_stays_put_on_the_daemons_machine() {
    let dir = tempfile::tempdir().unwrap();
    let worktree = dir.path().join("wt");
    std::fs::create_dir_all(worktree.join(".amaru/context")).unwrap();
    std::fs::write(worktree.join(".amaru/context/issue.md"), "kept").unwrap();
    context::send(&LocalSite, &worktree, &worktree)
        .await
        .unwrap();
    let kept = std::fs::read_to_string(worktree.join(".amaru/context/issue.md")).unwrap();
    assert_eq!(kept, "kept");
}

#[test]
fn a_host_that_went_away_does_not_block_the_ticket() {
    let gone = remotes_error(HostGone("mac".into()).into(), "o/r");
    assert!(gone.is::<HostGone>());
    assert!(!gone.is::<super::Blocked>());
    let other = remotes_error(anyhow::anyhow!("no such remote"), "o/r");
    assert!(other.is::<super::Blocked>());
    assert!(format!("{other:#}").contains("cannot set the git remotes of o/r"));
}

#[tokio::test]
async fn a_worktree_is_looked_for_on_the_site_of_the_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let site = RemoteSite::default();
    assert!(worktree_present(&site, Some(dir.path())).await.unwrap());
    assert!(
        !worktree_present(&site, Some(&dir.path().join("nope")))
            .await
            .unwrap()
    );
    assert!(!worktree_present(&site, None).await.unwrap());
    let gone = RemoteSite::gone();
    let error = worktree_present(&gone, Some(dir.path())).await.unwrap_err();
    assert!(error.is::<HostGone>());
}

#[tokio::test]
async fn an_offline_host_does_not_hold_up_the_stacked_base_check() {
    let dir = tempfile::tempdir().unwrap();
    let mut ticket = Ticket::new(
        1,
        String::new(),
        1,
        String::new(),
        crate::ticket::Origin::Manual,
    );
    ticket.worktree = Some(dir.path().to_path_buf());
    let online = RemoteSite::default();
    assert!(present_worktree(&online, &ticket).await.unwrap().is_some());
    let gone = RemoteSite::gone();
    assert!(present_worktree(&gone, &ticket).await.unwrap().is_none());
}

#[test]
fn a_host_refuses_a_profile_that_names_an_account() {
    let host = RemoteSite::default();
    assert!(names_account_on_host(&host, &resolved(Some("acct-1"))));
    // The CLI's own sign-in is what a host has.
    assert!(!names_account_on_host(&host, &resolved(None)));
    assert!(!names_account_on_host(
        &LocalSite,
        &resolved(Some("acct-1"))
    ));
}
