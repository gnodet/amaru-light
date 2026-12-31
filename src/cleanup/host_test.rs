//! Freeing build output on a remote host: the marker, the sizes, the
//! command and the check that the worktree is still there all go through
//! the host's site, never the daemon's disk.

use super::*;
use crate::{
    host::Hub,
    process::{Cancel, Line, Output, Spec},
    site::LocalSite,
    testing::Fake,
};
use async_trait::async_trait;
use std::{
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

/// A person's request: any worktree that is due, now.
const NOW: Free = Free {
    running: Vec::new(),
    dry_run: false,
    idle: Idle::Ignore,
    only: None,
};

/// A host `mac` whose disk is the directory `disk` of the daemon's: every
/// path it is given lives under `disk`, so the same path on the daemon's
/// machine is another file.
#[derive(Debug)]
struct Elsewhere {
    disk: PathBuf,
    /// Lose the host once the clean command ran, before it says so.
    lose: AtomicBool,
    /// The files read, which on a real host are calls.
    reads: AtomicUsize,
}

impl Elsewhere {
    fn at(&self, path: &Path) -> PathBuf {
        self.disk.join(path.strip_prefix("/").unwrap_or(path))
    }

    fn back(&self, path: &Path) -> PathBuf {
        Path::new("/").join(path.strip_prefix(&self.disk).unwrap_or(path))
    }
}

#[async_trait]
impl Site for Elsewhere {
    fn run_watched<'a>(
        &'a self,
        spec: &'a Spec,
        cancel: Option<Cancel>,
        on_line: &'a mut (dyn FnMut(&str) -> Line + Send),
    ) -> Pin<Box<dyn Future<Output = Result<Output>> + Send + 'a>> {
        Box::pin(async move {
            let mut moved = spec.clone();
            moved.cwd = self.at(&spec.cwd);
            let output = LocalSite.run_watched(&moved, cancel, on_line).await?;
            // `site::shell` runs the clean command this way.
            let clean = spec.args.get(1).is_some_and(|a| a.starts_with("exec 2>&1"));
            if clean && self.lose.load(Ordering::SeqCst) {
                return Err(HostGone("mac: lost".into()).into());
            }
            Ok(output)
        })
    }

    async fn exists(&self, path: &Path) -> Result<bool> {
        LocalSite.exists(&self.at(path)).await
    }

    async fn read(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        LocalSite.read(&self.at(path)).await
    }

    async fn write(&self, path: &Path, data: &[u8], mode: u32) -> Result<()> {
        LocalSite.write(&self.at(path), data, mode).await
    }

    async fn remove(&self, path: &Path) -> Result<()> {
        LocalSite.remove(&self.at(path)).await
    }

    async fn make_dir(&self, path: &Path) -> Result<()> {
        LocalSite.make_dir(&self.at(path)).await
    }

    async fn replace_dir(&self, dir: &Path, files: Vec<(String, Vec<u8>)>) -> Result<()> {
        LocalSite.replace_dir(&self.at(dir), files).await
    }

    async fn subdirs(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let found = LocalSite.subdirs(&self.at(dir)).await?;
        Ok(found.iter().map(|p| self.back(p)).collect())
    }

    fn host(&self) -> Option<&str> {
        Some("mac")
    }
}

/// A project that frees its build output with `rm -rf target`, a ticket of
/// it waiting for a review on host `mac`, and the services of that host,
/// whose disk is `disk`. The worktree has build output on both machines:
/// the ticket's path on the daemon's disk, and the same path on the host's.
struct OnHost {
    fake: Fake,
    host: Arc<Services>,
    site: Arc<Elsewhere>,
    ticket: Ticket,
    /// The worktree's path, the same on both machines.
    path: PathBuf,
    _disk: tempfile::TempDir,
}

/// The services of `fake` on host `mac`, whose site is `site`, working in
/// the same directory as the daemon.
fn on_site(fake: &Fake, site: &Arc<Elsewhere>) -> Arc<Services> {
    let mut svc = (*fake.svc).clone();
    svc.hub = Some(Hub::new());
    let root = fake.svc.workspace.root().parent().unwrap();
    let shared: Arc<dyn Site> = Arc::clone(site) as Arc<dyn Site>;
    svc.workspace = fake.svc.workspace.on_host(shared, root);
    assert_eq!(svc.workspace.root(), fake.svc.workspace.root());
    Arc::new(svc)
}

impl OnHost {
    async fn new() -> Self {
        Self::idle_after("0s").await
    }

    /// The same, with `workspace.clean.after` set to `after`.
    async fn idle_after(after: &str) -> Self {
        let extra = format!("workspace:\n  clean: {{run: \"rm -rf target\", after: {after}}}\n");
        let fake = Fake::with_project("", &extra).await;
        let mut ticket = fake.drive(fake.claim(1).await).await;
        assert_eq!(ticket.state, State::AwaitingReview, "{:?}", ticket.reason);
        ticket.set_host(Some("mac"));
        fake.svc.store.save(&mut ticket).unwrap();
        let path = ticket.worktree.clone().unwrap();
        let disk = tempfile::tempdir().unwrap();
        let site = Arc::new(Elsewhere {
            disk: disk.path().to_path_buf(),
            lose: AtomicBool::new(false),
            reads: AtomicUsize::new(0),
        });
        for at in [path.clone(), site.at(&path)] {
            std::fs::create_dir_all(at.join("target/debug")).unwrap();
            std::fs::write(at.join("target/debug/big"), vec![0u8; 8192]).unwrap();
        }
        Self {
            host: on_site(&fake, &site),
            fake,
            site,
            ticket,
            path,
            _disk: disk,
        }
    }

    fn events(&self, kind: &str) -> Vec<serde_json::Value> {
        let events = self.fake.svc.store.events(self.ticket.id, 0).unwrap();
        (events.into_iter())
            .filter(|e| e.kind == kind)
            .map(|e| e.payload)
            .collect()
    }
}

#[tokio::test]
async fn an_idle_tickets_build_output_is_freed_on_its_host_and_not_here() {
    let on = OnHost::new().await;
    let there = on.site.at(&on.path);

    let freed = free_build(&on.host, &Free::default()).await.unwrap();
    assert_eq!(freed.len(), 1, "{freed:?}");
    assert_eq!(freed[0].error, None);
    assert_eq!(freed[0].host.as_deref(), Some("mac"));
    assert!(freed[0].bytes.is_some(), "{freed:?}");
    assert!(!there.join("target").exists());
    assert!(there.join(MARKER).exists());
    // The same path on the daemon's machine is another worktree.
    assert!(on.path.join("target/debug/big").exists());
    assert!(!on.path.join(MARKER).exists());
    let cleaned = on.events(BUILD_CLEANED);
    assert_eq!(cleaned.len(), 1);
    assert_eq!(cleaned[0]["host"], "mac");

    // The Disk page reads the host's marker.
    let all = survey(&on.host).await.unwrap();
    let build = all[0].build.clone().unwrap();
    assert!(!build.cleanable && build.cleaned_at.is_some(), "{build:?}");
    assert_eq!(all[0].host.as_deref(), Some("mac"));
    // The daemon's own pass leaves the host's ticket alone.
    let mut here = (*on.fake.svc).clone();
    here.hub = on.host.hub.clone();
    assert!(free_build(&here, &NOW).await.unwrap().is_empty());
    assert!(on.path.join("target/debug/big").exists());
}

#[tokio::test]
async fn a_host_lost_during_the_clean_leaves_no_marker_and_the_next_pass_frees_it() {
    let on = OnHost::new().await;
    let there = on.site.at(&on.path);
    on.site.lose.store(true, Ordering::SeqCst);

    let error = free_build(&on.host, &Free::default()).await.unwrap_err();
    assert!(error.is::<HostGone>(), "{error:#}");
    assert!(!there.join(MARKER).exists());
    assert!(on.events(BUILD_CLEANED).is_empty());
    // A failure would hold the next pass back for `RETRY_FAILED`.
    assert!(on.events(BUILD_CLEAN_FAILED).is_empty());
    assert!(lock(&on.fake.svc.cleaning).is_empty());

    // The host is back: the daemon's own pass, which waits as usual, runs
    // the command again.
    on.site.lose.store(false, Ordering::SeqCst);
    std::fs::create_dir_all(there.join("target")).unwrap();
    let freed = free_build(&on.host, &Free::default()).await.unwrap();
    assert_eq!(freed.len(), 1, "{freed:?}");
    assert_eq!(freed[0].error, None);
    assert!(!there.join("target").exists() && there.join(MARKER).exists());
    assert_eq!(on.events(BUILD_CLEANED).len(), 1);
}

#[tokio::test]
async fn a_size_the_host_cannot_measure_is_unknown_not_zero() {
    use std::os::unix::fs::PermissionsExt;
    let on = OnHost::new().await;
    let there = on.site.at(&on.path);
    let locked = there.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("f"), b"x").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

    let dry = Free {
        dry_run: true,
        ..NOW
    };
    let listed = free_build(&on.host, &dry).await;
    let freed = free_build(&on.host, &NOW).await;
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (listed, freed) = (listed.unwrap(), freed.unwrap());
    assert_eq!(listed[0].bytes, None, "{listed:?}");
    assert_eq!((freed.len(), freed[0].error.as_deref()), (1, None));
    assert_eq!(freed[0].bytes, None, "{freed:?}");
    assert!(!there.join("target").exists());
    assert_eq!(
        on.events(BUILD_CLEANED)[0]["bytes"],
        serde_json::Value::Null
    );
    assert_eq!(known_freed(&freed), (0, 1));
}

#[tokio::test]
async fn a_request_frees_only_the_worktrees_it_lists() {
    let on = OnHost::new().await;
    let there = on.site.at(&on.path);
    let other = Free {
        only: Some(HashSet::from([PathBuf::from("/elsewhere")])),
        ..NOW
    };
    assert!(free_build(&on.host, &other).await.unwrap().is_empty());
    assert!(there.join("target").exists());
    let listed = Free {
        only: Some(HashSet::from([on.path.clone()])),
        ..NOW
    };
    assert_eq!(free_build(&on.host, &listed).await.unwrap().len(), 1);
    assert!(!there.join("target").exists());
}

/// How many files the host was asked to read.
fn reads(on: &OnHost) -> usize {
    on.site.reads.load(Ordering::SeqCst)
}

/// The daemon's pass asks the store before the host: a worktree that is not
/// idle yet costs no call to read its marker, while a person's request,
/// which does not wait, reads it. Fails if every poll reads every kept
/// worktree's marker.
#[tokio::test]
async fn the_daemons_pass_reads_no_marker_of_a_worktree_not_idle_yet() {
    let busy = OnHost::idle_after("1h").await;
    assert!(
        free_build(&busy.host, &Free::default())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        reads(&busy),
        0,
        "read the marker of a worktree not idle yet"
    );
    assert_eq!(free_build(&busy.host, &NOW).await.unwrap().len(), 1);
    assert_eq!(reads(&busy), 1);
}

/// Nor for a worktree freed since its ticket last changed, until a review
/// round makes it due again.
#[tokio::test]
async fn the_daemons_pass_reads_no_marker_of_a_worktree_freed_since_its_last_change() {
    let on = OnHost::new().await;
    assert_eq!(
        free_build(&on.host, &Free::default()).await.unwrap().len(),
        1
    );
    let after_freeing = reads(&on);
    assert!(
        free_build(&on.host, &Free::default())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        reads(&on),
        after_freeing,
        "read the marker of a freed worktree"
    );
    let review = serde_json::json!({});
    (on.fake.svc.store)
        .event(on.ticket.id, "REVIEW_RECEIVED", &review)
        .unwrap();
    assert_eq!(
        free_build(&on.host, &Free::default()).await.unwrap().len(),
        1
    );
}
